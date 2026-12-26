//! Elevated Friends & Sync tab for the Cosmetics Studio.
//!
//! Keeps 100% compatibility with existing sharing settings, server auto-sync channels,
//! `gravecord-decor:v1:` codes, and cached media (zero new network requests on member cards).
use super::decorations::{
    FIELD_FRIENDS_SEARCH, FIELD_IMPORT, button, card_box, chip, danger_button, field, row,
};
use crate::editor::Editor;
use crate::plugins::local_cosmetics::{
    SharedEntry, allow_others_to_edit, auto_import_from_chat, set_setting, sharing_enabled,
};
use crate::ui::{
    Root, color, elapsed, icon,
    local_cosmetics::{MediaHydration, catalog},
    member_avatars,
    profile_theme::ProfileTheme,
};
use dc_state::{Id, collectibles::AvatarDecoration};
use gpui::{
    AnyElement, Context, Entity, FontWeight, MouseButton, SharedString, Window, div, img,
    linear_color_stop, linear_gradient, prelude::*, px, rgba,
};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// Memoizes the filtered & stably sorted `Synced Members` slice so unchanged frames skip
/// re-sorting, `badge_chips()` recomputation, and per-friend `String` formatting.
#[derive(Default)]
pub(in crate::ui) struct FriendsListCache {
    fingerprint: u64,
    query: String,
    hidden_count: usize,
    items: Option<Arc<[FriendListItem]>>,
    #[cfg(test)]
    hits: u64,
    #[cfg(test)]
    misses: u64,
}

impl FriendsListCache {
    pub(super) fn get_or_build(
        &mut self,
        fingerprint: u64,
        query: &str,
        build: impl FnOnce() -> (Vec<FriendListItem>, usize),
    ) -> (Arc<[FriendListItem]>, usize) {
        if let Some(items) = &self.items
            && self.fingerprint == fingerprint
            && self.query == query
        {
            #[cfg(test)]
            {
                self.hits += 1;
            }
            return (items.clone(), self.hidden_count);
        }
        let (built, hidden_count) = build();
        let items: Arc<[FriendListItem]> = Arc::from(built);
        self.fingerprint = fingerprint;
        self.query.clear();
        self.query.push_str(query);
        self.hidden_count = hidden_count;
        self.items = Some(items.clone());
        #[cfg(test)]
        {
            self.misses += 1;
        }
        (items, hidden_count)
    }
}

fn hash_friend_entry(
    uid: Id,
    entry: &SharedEntry,
    name: &str,
    guild: &str,
    banner_status: Option<&MediaHydration>,
) -> u64 {
    let mut h = DefaultHasher::new();
    uid.hash(&mut h);
    entry.updated_at.hash(&mut h);
    entry.muted.hash(&mut h);
    entry.editable.hash(&mut h);
    entry.source_guild_id.hash(&mut h);
    entry.cosmetics.banner.hash(&mut h);
    entry.cosmetics.custom_avatar.hash(&mut h);
    entry
        .cosmetics
        .avatar_decoration
        .as_ref()
        .map(|d| (d.sku_id, d.asset.as_deref()))
        .hash(&mut h);
    entry.cosmetics.nameplate_picture.hash(&mut h);
    entry.cosmetics.nameplate_palette.hash(&mut h);
    entry.cosmetics.profile_effect_sku.hash(&mut h);
    entry.cosmetics.profile_frame_sku.hash(&mut h);
    entry.cosmetics.theme_colors.hash(&mut h);
    entry
        .cosmetics
        .name_style
        .as_ref()
        .map(|s| (s.font_id, s.effect_id, s.colors.as_slice()))
        .hash(&mut h);
    name.hash(&mut h);
    guild.hash(&mut h);
    match banner_status {
        None => 0u8.hash(&mut h),
        Some(MediaHydration::Loading) => 1u8.hash(&mut h),
        Some(MediaHydration::Failed { .. }) => 2u8.hash(&mut h),
        Some(MediaHydration::Ready { animated, .. }) => {
            3u8.hash(&mut h);
            animated.hash(&mut h);
        }
    }
    h.finish()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FriendStatus {
    Synced,
    Downloading,
    Failed,
    Hidden,
}

impl FriendStatus {
    fn sort_rank(self) -> u8 {
        match self {
            Self::Synced => 0,
            Self::Downloading => 1,
            Self::Failed => 2,
            Self::Hidden => 3,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Synced => "Synced",
            Self::Downloading => "Downloading…",
            Self::Failed => "Failed",
            Self::Hidden => "Hidden",
        }
    }

    fn pill_colors(self) -> (u32, u32, u32) {
        // (bg_rgba, fg_rgba, dot_rgba)
        match self {
            Self::Synced => (0x24804638, 0x77e89bff, 0x23a559ff),
            Self::Downloading => (0x5865f233, 0xb7beffff, 0x5865f2ff),
            Self::Failed => (0xda373c33, 0xff9a9dff, 0xf23f43ff),
            Self::Hidden => (0x80848e33, 0xb5bac1ff, 0x80848eff),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FriendListItem {
    pub uid: Id,
    pub name: String,
    pub guild: String,
    pub badges: Vec<&'static str>,
    pub status: FriendStatus,
    pub muted: bool,
    pub editable: bool,
    pub updated_at: u64,
}

pub(super) fn classify_friend_status(loading: bool, failed: bool, muted: bool) -> FriendStatus {
    if muted {
        FriendStatus::Hidden
    } else if loading {
        FriendStatus::Downloading
    } else if failed {
        FriendStatus::Failed
    } else {
        FriendStatus::Synced
    }
}

/// Formats `last_synced_ms` as a subtle relative timestamp when `last_synced_ms > 0`.
pub(super) fn format_relative_time(last_synced_ms: u64, now_ms: u64) -> Option<String> {
    if last_synced_ms == 0 {
        return None;
    }
    let elapsed_secs = now_ms.saturating_sub(last_synced_ms) / 1000;
    let label = if elapsed_secs < 45 {
        "just now".to_owned()
    } else if elapsed_secs < 3600 {
        format!("{}m ago", (elapsed_secs / 60).max(1))
    } else if elapsed_secs < 86_400 {
        format!("{}h ago", elapsed_secs / 3600)
    } else {
        format!("{}d ago", elapsed_secs / 86_400)
    };
    Some(label)
}

/// Case-insensitive substring match against a friend's label, source server, or cosmetic chips.
pub(super) fn matches_friend_query(name: &str, guild: &str, badges: &[&str], query: &str) -> bool {
    let needle = query.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return true;
    }
    name.to_ascii_lowercase().contains(&needle)
        || guild.to_ascii_lowercase().contains(&needle)
        || badges
            .iter()
            .any(|badge| badge.to_ascii_lowercase().contains(&needle))
}

/// Filters friends by `query` and stably sorts synced/active members first, muted/hidden last.
pub(super) fn filter_and_sort_friends<'a>(
    items: &'a [FriendListItem],
    query: &str,
) -> Vec<&'a FriendListItem> {
    let mut matched: Vec<&'a FriendListItem> = items
        .iter()
        .filter(|item| matches_friend_query(&item.name, &item.guild, &item.badges, query))
        .collect();
    matched.sort_by(|a, b| {
        a.muted
            .cmp(&b.muted)
            .then_with(|| a.status.sort_rank().cmp(&b.status.sort_rank()))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.uid.cmp(&b.uid))
    });
    matched
}

fn compact_toggle_cell(
    id: impl Into<SharedString>,
    title: &'static str,
    description: &'static str,
    on: bool,
    action: impl Fn(&mut Root, &mut Context<Root>) + 'static,
    cx: &mut Context<Root>,
) -> AnyElement {
    div()
        .id(id.into())
        .w_full()
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .px(px(12.))
        .py(px(9.))
        .hover(|s| s.bg(color("--interactive-background-hover")))
        .on_click(cx.listener(move |this, _, _, cx| action(this, cx)))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .flex()
                .flex_col()
                .gap(px(1.))
                .child(
                    div()
                        .truncate()
                        .text_size(px(13.))
                        .font_weight(FontWeight(650.))
                        .text_color(color("--text-strong"))
                        .child(title),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(11.))
                        .text_color(color("--text-muted"))
                        .child(description),
                ),
        )
        .child(
            div()
                .flex_none()
                .w(px(36.))
                .h(px(20.))
                .rounded_full()
                .p(px(2.))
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

fn status_pill(status: FriendStatus) -> gpui::Div {
    let (bg_hex, fg_hex, dot_hex) = status.pill_colors();
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(5.))
        .px(px(8.))
        .py(px(3.))
        .rounded_full()
        .bg(rgba(bg_hex))
        .text_size(px(11.))
        .font_weight(FontWeight(650.))
        .text_color(rgba(fg_hex))
        .child(div().size(px(6.)).rounded_full().bg(rgba(dot_hex)))
        .child(status.label())
}

fn cosmetic_chip(label: &'static str) -> gpui::Div {
    let (bg_hex, fg_hex) = match label {
        "GIF Banner" => (0x5865f233, 0xb7beffff),
        "Nameplate" => (0x23a55926, 0x8de0b0ff),
        "Effect" => (0x9b59b630, 0xd8b4feff),
        "Frame" => (0xf0b23228, 0xfcd34dff),
        "Theme" => (0x3498db2c, 0x93c5fdff),
        "Name Style" => (0xe91e6328, 0xf9a8d4ff),
        _ => (0xffffff14, 0xdcdddeff),
    };
    chip(label, bg_hex, fg_hex)
}

impl Root {
    /// Looks up an already-cached decoration image without starting any new network request.
    fn cached_decoration_image(&self, deco: &AvatarDecoration) -> Option<Arc<gpui::Image>> {
        let static_key = member_avatars::decoration_static_key(deco);
        if let Some(image) = self.images.get(&static_key).cloned() {
            return Some(image);
        }
        if deco.sku_id != 0 {
            let url = catalog::art(deco.sku_id, false);
            let key = format!("local-preview:{url}");
            if let Some(image) = self.images.get(&key).cloned() {
                return Some(image);
            }
        }
        if let Some(asset) = deco.asset.as_deref().filter(|s| !s.is_empty()) {
            if let Some(key) = self.local.media_by_source.get(asset)
                && let Some(image) = self.images.get(key).cloned()
            {
                return Some(image);
            }
            if asset
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            {
                let url = format!(
                    "https://cdn.discordapp.com/avatar-decoration-presets/{asset}.png?size=160&passthrough=false"
                );
                let key = format!("local-preview:{url}");
                if let Some(image) = self.images.get(&key).cloned() {
                    return Some(image);
                }
            }
        }
        None
    }

    fn render_friend_avatar(&self, uid: Id, deco: Option<&AvatarDecoration>) -> AnyElement {
        let avatar_size = 38.;
        let box_size = 46.;
        let deco_size = avatar_size * 1.2;
        let avatar_offset = (box_size - avatar_size) / 2.;
        let deco_offset = (box_size - deco_size) / 2.;
        let cached_deco = deco.and_then(|d| self.cached_decoration_image(d));

        div()
            .relative()
            .flex_none()
            .size(px(box_size))
            .child(
                div()
                    .absolute()
                    .left(px(avatar_offset))
                    .top(px(avatar_offset))
                    .size(px(avatar_size))
                    .rounded_full()
                    .border_2()
                    .border_color(color("--background-surface-higher"))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(self.render_mini_avatar(uid, avatar_size - 4.)),
            )
            .when_some(cached_deco, |d, image| {
                d.child(
                    img(image)
                        .absolute()
                        .left(px(deco_offset))
                        .top(px(deco_offset))
                        .size(px(deco_size))
                        .object_fit(gpui::ObjectFit::Contain),
                )
            })
            .into_any_element()
    }

    fn render_friend_card_banner(&self, uid: Id, entry: &SharedEntry) -> AnyElement {
        let cached_banner = self.local_media(uid, "banner").map(|(_, image)| image);
        let (start, end) = if let Some([p, s]) = entry.cosmetics.theme_colors {
            let pt = ProfileTheme::new((p, s), None, crate::ui::theme(), false);
            let (top, bot) = pt.card_gradient_stops();
            (gpui::Hsla::from(top), gpui::Hsla::from(bot))
        } else {
            (
                gpui::Hsla::from(rgba(0x5865f238)),
                gpui::Hsla::from(rgba(0x1e1f2b88)),
            )
        };

        div()
            .relative()
            .w_full()
            .h(px(40.))
            .rounded_t(px(9.))
            .overflow_hidden()
            .bg(linear_gradient(
                135.,
                linear_color_stop(start, 0.),
                linear_color_stop(end, 1.),
            ))
            .when_some(cached_banner, |d, image| {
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
                linear_color_stop(rgba(0x0b0d1414), 0.),
                linear_color_stop(rgba(0x0b0d14b8), 1.),
            )))
            .into_any_element()
    }

    fn render_friend_member_card(
        &mut self,
        item: &FriendListItem,
        entry: &SharedEntry,
        is_failed: bool,
        is_previewing: bool,
        inner_w: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let uid = item.uid;
        let card_border = if is_previewing {
            rgba(0x5865f2cc).into()
        } else if item.muted {
            rgba(0xffffff10).into()
        } else {
            color("--border-subtle")
        };

        let chips_el: Vec<AnyElement> = if item.badges.is_empty() {
            vec![chip("Default", 0xffffff10, 0xb5bac1ff).into_any_element()]
        } else {
            item.badges
                .iter()
                .map(|&badge| cosmetic_chip(badge).into_any_element())
                .collect()
        };

        let mut actions = row().child(button(
            SharedString::from(format!("sm-preview-btn-{uid}")),
            if is_previewing {
                "Hide Preview"
            } else {
                "Preview"
            },
            is_previewing,
            move |this, cx| {
                this.local.friends_preview_id = if this.local.friends_preview_id == Some(uid) {
                    None
                } else {
                    Some(uid)
                };
                cx.notify();
            },
            cx,
        ));

        if entry.cosmetics.banner.is_some() {
            actions = actions.child(button(
                SharedString::from(format!("sm-retry-{uid}")),
                if is_failed { "Retry" } else { "Refresh" },
                is_failed,
                move |this, cx| this.retry_local_media(uid, "banner", cx),
                cx,
            ));
        }
        if item.editable {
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
                if item.muted { "Show" } else { "Hide" },
                item.muted,
                move |this, cx| this.toggle_mute_shared_user(uid, cx),
                cx,
            ))
            .child(danger_button(
                SharedString::from(format!("sm-del-{uid}")),
                "Remove",
                move |this, cx| {
                    if this.local.friends_preview_id == Some(uid) {
                        this.local.friends_preview_id = None;
                    }
                    this.remove_shared_user(uid, cx);
                },
                cx,
            ));

        let banner_strip = self.render_friend_card_banner(uid, entry);
        let avatar_el = self.render_friend_avatar(uid, entry.cosmetics.avatar_decoration.as_ref());

        let header = div()
            .id(SharedString::from(format!("sm-card-header-{uid}")))
            .cursor_pointer()
            .flex()
            .flex_col()
            .hover(|s| s.opacity(0.95))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.local.friends_preview_id = if this.local.friends_preview_id == Some(uid) {
                    None
                } else {
                    Some(uid)
                };
                cx.notify();
            }))
            .child(banner_strip)
            .child(
                div()
                    .px(px(12.))
                    .pt(px(8.))
                    .pb(px(4.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .min_w_0()
                            .flex_1()
                            .child(avatar_el)
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .child(
                                        row()
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(13.))
                                                    .font_weight(FontWeight(700.))
                                                    .text_color(if item.muted {
                                                        color("--text-muted")
                                                    } else {
                                                        color("--text-strong")
                                                    })
                                                    .child(item.name.clone()),
                                            )
                                            .child(chip(
                                                item.guild.clone(),
                                                0xffffff14,
                                                0xb5bac1ff,
                                            )),
                                    )
                                    .child(div().flex().flex_wrap().gap(px(4.)).children(chips_el)),
                            ),
                    )
                    .child(status_pill(item.status)),
            );

        let mut card = div()
            .w_full()
            .rounded(px(10.))
            .bg(color("--background-surface-higher"))
            .border_1()
            .border_color(card_border)
            .flex()
            .flex_col()
            .child(header)
            .child(
                div()
                    .px(px(12.))
                    .pt(px(4.))
                    .pb(px(10.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(actions),
            );

        if is_previewing {
            self.local.pins.clear();
            if let Some(frame_id) = entry.cosmetics.profile_frame_sku {
                self.hydrate_studio_frame(frame_id);
            }
            let preview_card_w = (inner_w - 140.).clamp(240., 310.);
            let preview_el =
                self.render_vertical_profile_preview(uid, preview_card_w, false, window, cx);
            let mut preview_actions = row();
            if item.editable {
                preview_actions = preview_actions.child(button(
                    SharedString::from(format!("sm-inline-preview-edit-{uid}")),
                    "Edit Look",
                    true,
                    move |this, cx| this.select_local_target(uid, cx),
                    cx,
                ));
            }
            preview_actions = preview_actions.child(button(
                SharedString::from(format!("sm-inline-preview-close-{uid}")),
                "Close",
                false,
                |this, cx| {
                    this.local.friends_preview_id = None;
                    cx.notify();
                },
                cx,
            ));

            card = card.child(
                div()
                    .w_full()
                    .border_t_1()
                    .border_color(color("--border-subtle"))
                    .bg(color("--background-base-lower"))
                    .rounded_b(px(9.))
                    .px(px(16.))
                    .pt(px(12.))
                    .pb(px(20.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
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
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .font_weight(FontWeight(700.))
                                            .text_color(color("--text-strong"))
                                            .child(format!("Full Look Preview · {}", item.name)),
                                    )
                                    .when(!item.editable, |d| {
                                        d.child(chip("View-only", 0xffffff14, 0xb5bac1ff))
                                    }),
                            )
                            .child(preview_actions),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .justify_center()
                            .pt(px(24.))
                            .pb(px(12.))
                            .px(px(24.))
                            .child(preview_el),
                    ),
            );
        }

        card.into_any_element()
    }

    pub(super) fn render_friends_sync_tab(
        &mut self,
        inner_w: f32,
        fields: &[Entity<Editor>],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sharing = sharing_enabled();
        let allow_edit = allow_others_to_edit();
        let auto_import = auto_import_from_chat();
        let auto_sync = self.local.qol.auto_sync;
        let picker_open = self.local.channel_picker_open;
        let advanced_open = self.local.advanced_share_open;
        let now_ms = elapsed::now_ms();

        // Clear stale preview selection if the member was removed externally.
        if let Some(pid) = self.local.friends_preview_id
            && !self.local.shared.entries.contains_key(&pid)
        {
            self.local.friends_preview_id = None;
        }
        let preview_id = self.local.friends_preview_id;

        let mut col = div().w_full().flex().flex_col().gap(px(12.));

        // Compact grouped Preferences card (2x2 grid when sharing is enabled).
        let master_toggle = compact_toggle_cell(
            "friends-toggle-sharing",
            "Share & see friends' looks",
            "Show your custom look and see friends' automatically.",
            sharing,
            move |this, cx| {
                set_setting("shareDecorations", !sharing);
                this.sync_local_cosmetics(cx);
                cx.notify();
            },
            cx,
        );
        let switch_card = if !sharing {
            div()
                .w_full()
                .rounded(px(10.))
                .overflow_hidden()
                .bg(color("--background-base-lower"))
                .border_1()
                .border_color(color("--border-subtle"))
                .child(master_toggle)
        } else {
            let auto_sync_toggle = compact_toggle_cell(
                "friends-auto-sync",
                "Auto-sync my changes",
                "Update posts in synced channels automatically.",
                auto_sync,
                move |this, cx| {
                    if let Some(owner) = this.local.owner {
                        this.local.qol.auto_sync = !auto_sync;
                        this.local.qol.save(owner);
                        cx.notify();
                    }
                },
                cx,
            );
            let allow_edit_toggle = compact_toggle_cell(
                "friends-toggle-allow-edit",
                "Let friends edit my look",
                "Allow suggested edits to your shared decorations.",
                allow_edit,
                move |_, cx| {
                    set_setting("allowOthersToEdit", !allow_edit);
                    cx.notify();
                },
                cx,
            );
            let auto_import_toggle = compact_toggle_cell(
                "friends-toggle-auto-import",
                "Auto-update from chat",
                "Keep friends' looks fresh from synced channels.",
                auto_import,
                move |this, cx| {
                    set_setting("autoImportFromChat", !auto_import);
                    if !auto_import {
                        this.scan_channel_shared_cosmetics(cx);
                    }
                    cx.notify();
                },
                cx,
            );

            let two_by_two = inner_w >= 640.;
            let mut prefs = div()
                .w_full()
                .rounded(px(10.))
                .overflow_hidden()
                .bg(color("--background-base-lower"))
                .border_1()
                .border_color(color("--border-subtle"))
                .flex()
                .flex_col();

            if two_by_two {
                prefs = prefs
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .child(div().flex_1().min_w_0().child(master_toggle))
                            .child(div().flex_none().w(px(1.)).bg(color("--border-subtle")))
                            .child(div().flex_1().min_w_0().child(auto_sync_toggle)),
                    )
                    .child(div().w_full().h(px(1.)).bg(color("--border-subtle")))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .child(div().flex_1().min_w_0().child(allow_edit_toggle))
                            .child(div().flex_none().w(px(1.)).bg(color("--border-subtle")))
                            .child(div().flex_1().min_w_0().child(auto_import_toggle)),
                    );
            } else {
                prefs = prefs
                    .child(master_toggle)
                    .child(div().w_full().h(px(1.)).bg(color("--border-subtle")))
                    .child(auto_sync_toggle)
                    .child(div().w_full().h(px(1.)).bg(color("--border-subtle")))
                    .child(allow_edit_toggle)
                    .child(div().w_full().h(px(1.)).bg(color("--border-subtle")))
                    .child(auto_import_toggle);
            }
            prefs
        };
        col = col.child(switch_card);

        if !sharing {
            return col.into_any_element();
        }

        col = col.child(self.publish_feedback(cx));

        // Refined Server Auto-Sync Card.
        let active_friend_count = self.local.shared.visible_count();
        let mut sync_card = card_box().w_full();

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
                let last_synced = format_relative_time(cfg.last_synced_ms, now_ms);
                let friends_lbl = if active_friend_count == 1 {
                    "1 friend active".to_owned()
                } else {
                    format!("{active_friend_count} friends active")
                };

                sync_card = sync_card
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(div().size(px(8.)).rounded_full().bg(rgba(0x23a559ff)))
                                    .child(
                                        div()
                                            .text_size(px(14.))
                                            .font_weight(FontWeight(700.))
                                            .text_color(color("--text-strong"))
                                            .child("Server Auto-Sync"),
                                    )
                                    .child(chip(
                                        format!("#{ch_name} · {friends_lbl}"),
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
                            .when_some(last_synced, |d, rel| {
                                d.child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(color("--text-muted"))
                                        .child(format!("Last synced {rel}")),
                                )
                            }),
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
                                    this.publish_to_sync_channel(gid, cid, cx);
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
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(div().size(px(8.)).rounded_full().bg(rgba(0x80848eff)))
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight(700.))
                                    .text_color(color("--text-strong"))
                                    .child("Server Auto-Sync"),
                            )
                            .child(chip("Not configured", 0x80848e2e, 0xb5bac1ff)),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(color("--text-muted"))
                            .child(format!(
                                "Pick a channel in {guild_name} to automatically sync looks with friends."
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
                                    this.local.channel_picker_open =
                                        !this.local.channel_picker_open;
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
                                        this.publish_to_sync_channel(gid, cid, cx);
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
                let mut inner_list = div().w_full().flex().flex_col().gap(px(2.));
                if text_channels.is_empty() {
                    inner_list = inner_list.child(
                        div()
                            .p(px(6.))
                            .text_size(px(12.))
                            .text_color(color("--text-muted"))
                            .child("No text channels found in this server."),
                    );
                } else {
                    for (cid, name) in text_channels.into_iter().take(40) {
                        let is_sel = current_cid == Some(cid);
                        inner_list = inner_list.child(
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
                sync_card = sync_card.child(
                    div()
                        .id("sync-channel-picker-scroll")
                        .w_full()
                        .max_h(px(220.))
                        .overflow_y_scroll()
                        .p(px(6.))
                        .rounded(px(8.))
                        .bg(color("--background-surface-higher"))
                        .border_1()
                        .border_color(color("--border-subtle"))
                        .child(inner_list),
                );
            }
        } else {
            let synced_channels = self.local.sync.all_channels();
            sync_card = sync_card
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().size(px(8.)).rounded_full().bg(
                            if synced_channels.is_empty() {
                                rgba(0x80848eff)
                            } else {
                                rgba(0x23a559ff)
                            },
                        ))
                        .child(
                            div()
                                .text_size(px(14.))
                                .font_weight(FontWeight(700.))
                                .text_color(color("--text-strong"))
                                .child("Server Auto-Sync"),
                        ),
                )
                .child(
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
                let last_synced = format_relative_time(cfg.last_synced_ms, now_ms);
                sync_card = sync_card.child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight(600.))
                                        .text_color(color("--text-default"))
                                        .child(format!("{g_name} · {c_name}")),
                                )
                                .when_some(last_synced, |d, rel| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .text_size(px(11.))
                                            .text_color(color("--text-muted"))
                                            .child(rel),
                                    )
                                }),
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

        // Elevated Synced Members Card.
        let total_friends = self.local.shared.entries.len();
        let search_editor = fields.get(FIELD_FRIENDS_SEARCH).cloned();
        let query = if total_friends >= 3 {
            search_editor
                .as_ref()
                .map(|e| e.read(cx).text().to_owned())
                .unwrap_or_default()
        } else {
            String::new()
        };

        let trimmed_query = query.trim();
        let mut fingerprint = total_friends as u64;
        for (&uid, entry) in &self.local.shared.entries {
            let name = self.local_user_label(uid);
            let guild = entry
                .source_guild_id
                .and_then(|gid| self.stores.guild(gid).map(|g| g.name.as_str()))
                .unwrap_or("Chat");
            let banner_status = self.local.media_status.get(&(uid, "banner"));
            // Order-independent combine so HashMap iteration order never invalidates the cache.
            fingerprint ^= hash_friend_entry(uid, entry, &name, guild, banner_status);
        }

        let (filtered, hidden_count) = self.local.friends_list_cache.borrow_mut().get_or_build(
            fingerprint,
            trimmed_query,
            || {
                let items: Vec<FriendListItem> = self
                    .local
                    .shared
                    .entries
                    .iter()
                    .map(|(&uid, entry)| {
                        let name = self.local_user_label(uid);
                        let guild = entry
                            .source_guild_id
                            .and_then(|gid| self.stores.guild(gid).map(|g| g.name.clone()))
                            .unwrap_or_else(|| "Chat".to_owned());
                        let banner_status = self.local.media_status.get(&(uid, "banner"));
                        let loading = matches!(banner_status, Some(MediaHydration::Loading));
                        let failed = matches!(banner_status, Some(MediaHydration::Failed { .. }));
                        let banner_animated = matches!(
                            banner_status,
                            Some(MediaHydration::Ready { animated: true, .. })
                        ) || entry
                            .cosmetics
                            .banner
                            .as_deref()
                            .is_some_and(|u| u.to_ascii_lowercase().contains(".gif"));
                        let badges = entry.cosmetics.badge_chips(banner_animated);
                        let status = classify_friend_status(loading, failed, entry.muted);
                        FriendListItem {
                            uid,
                            name,
                            guild,
                            badges,
                            status,
                            muted: entry.muted,
                            editable: entry.editable,
                            updated_at: entry.updated_at,
                        }
                    })
                    .collect();
                let hidden_count = items.iter().filter(|i| i.muted).count();
                let sorted: Vec<FriendListItem> = filter_and_sort_friends(&items, trimmed_query)
                    .into_iter()
                    .cloned()
                    .collect();
                (sorted, hidden_count)
            },
        );
        let count_pill = if !trimmed_query.is_empty() {
            format!("{} / {}", filtered.len(), total_friends)
        } else {
            total_friends.to_string()
        };

        let mut friends_card = card_box().w_full().pb(px(16.)).child(
            div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(14.))
                                .font_weight(FontWeight(700.))
                                .text_color(color("--text-strong"))
                                .child("Synced Members"),
                        )
                        .child(chip(count_pill, 0x5865f22e, 0xb7beffff))
                        .when(hidden_count > 0, |d| {
                            d.child(chip(
                                format!("{hidden_count} hidden"),
                                0x80848e28,
                                0xb5bac1ff,
                            ))
                        }),
                )
                .when(total_friends >= 3, |d| {
                    d.children(search_editor.clone().map(|editor| {
                        let clear_editor = editor.clone();
                        let has_query = !query.trim().is_empty();
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .w(px(330.))
                            .min_w(px(220.))
                            .max_w(px(380.))
                            .h(px(32.))
                            .px(px(10.))
                            .rounded_full()
                            .bg(color("--background-surface-higher"))
                            .border_1()
                            .border_color(color("--border-subtle"))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_none()
                                    .child(icon("picker_search", 13., "--text-muted")),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .child(editor),
                            )
                            .when(has_query, |r| {
                                r.child(
                                    div()
                                        .id("friends-search-clear")
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .flex_none()
                                        .w(px(20.))
                                        .h(px(20.))
                                        .rounded_full()
                                        .cursor_pointer()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(color("--text-muted"))
                                        .hover(|s| {
                                            s.bg(color("--interactive-background-hover"))
                                                .text_color(color("--text-strong"))
                                        })
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                            clear_editor.update(cx, |e, _| e.set_text(""));
                                            cx.notify();
                                        }))
                                        .child("×"),
                                )
                            })
                    }))
                }),
        );

        if total_friends == 0 {
            friends_card = friends_card.child(
                div()
                    .text_size(px(12.))
                    .text_color(color("--text-muted"))
                    .child("No friends synced yet. Share your look in a server channel and your friends' looks will appear here automatically!"),
            );
        } else if filtered.is_empty() {
            friends_card = friends_card.child(
                div()
                    .text_size(px(12.))
                    .text_color(color("--text-muted"))
                    .child(format!("No synced members match \"{}\".", query.trim())),
            );
        } else {
            for item in filtered.iter() {
                let Some(entry) = self.local.shared.entries.get(&item.uid).cloned() else {
                    continue;
                };
                let is_failed = matches!(item.status, FriendStatus::Failed);
                let is_previewing = preview_id == Some(item.uid);
                friends_card = friends_card.child(self.render_friend_member_card(
                    item,
                    &entry,
                    is_failed,
                    is_previewing,
                    inner_w,
                    window,
                    cx,
                ));
            }
        }
        col = col.child(friends_card);

        // Collapsed "Advanced / Manual Share Code" Accordion (closed by default).
        let import_editor = fields[FIELD_IMPORT].clone();
        let paste_import_editor = fields[FIELD_IMPORT].clone();
        let has_friends = total_friends > 0;
        col = col.child(
            card_box()
                .w_full()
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

        col.pb(px(20.)).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn friend(
        uid: Id,
        name: &str,
        guild: &str,
        badges: Vec<&'static str>,
        status: FriendStatus,
        muted: bool,
        updated_at: u64,
    ) -> FriendListItem {
        FriendListItem {
            uid,
            name: name.to_owned(),
            guild: guild.to_owned(),
            badges,
            status,
            muted,
            editable: false,
            updated_at,
        }
    }

    #[test]
    fn classify_status_prioritizes_hidden_then_loading_then_failed() {
        assert_eq!(
            classify_friend_status(true, true, true),
            FriendStatus::Hidden
        );
        assert_eq!(
            classify_friend_status(true, true, false),
            FriendStatus::Downloading
        );
        assert_eq!(
            classify_friend_status(false, true, false),
            FriendStatus::Failed
        );
        assert_eq!(
            classify_friend_status(false, false, false),
            FriendStatus::Synced
        );
    }

    #[test]
    fn format_relative_time_handles_zero_and_buckets() {
        assert_eq!(format_relative_time(0, 100_000), None);
        assert_eq!(
            format_relative_time(100_000, 120_000),
            Some("just now".to_owned())
        );
        assert_eq!(
            format_relative_time(100_000, 100_000 + 5 * 60_000),
            Some("5m ago".to_owned())
        );
        assert_eq!(
            format_relative_time(100_000, 100_000 + 3 * 3_600_000),
            Some("3h ago".to_owned())
        );
        assert_eq!(
            format_relative_time(100_000, 100_000 + 2 * 86_400_000),
            Some("2d ago".to_owned())
        );
        // Future clock skew clamps cleanly instead of underflowing.
        assert_eq!(
            format_relative_time(200_000, 100_000),
            Some("just now".to_owned())
        );
    }

    #[test]
    fn matches_query_checks_name_guild_and_chips_case_insensitively() {
        let badges = ["GIF Banner", "Nameplate", "Theme"];
        assert!(matches_friend_query("Alex", "Night Club", &badges, ""));
        assert!(matches_friend_query("Alex", "Night Club", &badges, "   "));
        assert!(matches_friend_query("Alex", "Night Club", &badges, "alex"));
        assert!(matches_friend_query("Alex", "Night Club", &badges, "NIGHT"));
        assert!(matches_friend_query(
            "Alex",
            "Night Club",
            &badges,
            "gif banner"
        ));
        assert!(matches_friend_query("Alex", "Night Club", &badges, "plate"));
        assert!(!matches_friend_query(
            "Alex",
            "Night Club",
            &badges,
            "frame"
        ));
    }

    #[test]
    fn filter_and_sort_keeps_synced_first_and_hidden_last_stably() {
        let items = vec![
            friend(
                1,
                "Zoe",
                "Lounge",
                vec!["Frame"],
                FriendStatus::Hidden,
                true,
                900,
            ),
            friend(
                2,
                "Bex",
                "Lounge",
                vec!["GIF Banner"],
                FriendStatus::Failed,
                false,
                800,
            ),
            friend(
                3,
                "Cora",
                "Arcade",
                vec!["Theme"],
                FriendStatus::Downloading,
                false,
                700,
            ),
            friend(
                4,
                "aria",
                "Arcade",
                vec!["Nameplate"],
                FriendStatus::Synced,
                false,
                500,
            ),
            friend(
                5,
                "Drew",
                "Arcade",
                vec!["Nameplate", "Effect"],
                FriendStatus::Synced,
                false,
                500,
            ),
            friend(
                6,
                "Eli",
                "Arcade",
                vec!["Nameplate"],
                FriendStatus::Synced,
                false,
                600,
            ),
        ];

        let all_ids: Vec<Id> = filter_and_sort_friends(&items, "")
            .into_iter()
            .map(|i| i.uid)
            .collect();
        // Synced (updated_at desc, then name asc: Eli[6], aria[4], Drew[5]) -> Downloading(3) -> Failed(2) -> Hidden(1).
        assert_eq!(all_ids, vec![6, 4, 5, 3, 2, 1]);

        let plate_ids: Vec<Id> = filter_and_sort_friends(&items, "nameplate")
            .into_iter()
            .map(|i| i.uid)
            .collect();
        assert_eq!(plate_ids, vec![6, 4, 5]);
    }

    #[test]
    fn friends_list_cache_hits_and_invalidates_on_query_or_fingerprint() {
        let mut cache = FriendsListCache::default();
        let sample = vec![friend(
            1,
            "Nova",
            "Main",
            vec!["GIF Banner"],
            FriendStatus::Synced,
            false,
            100,
        )];
        let (first, hidden) = cache.get_or_build(42, "", || (sample.clone(), 0));
        assert_eq!(first.len(), 1);
        assert_eq!(hidden, 0);
        assert_eq!((cache.hits, cache.misses), (0, 1));

        // Same fingerprint & query: zero rebuilds.
        let (second, _) = cache.get_or_build(42, "", || panic!("should hit cache"));
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!((cache.hits, cache.misses), (1, 1));

        // Query change invalidates cache.
        let (empty, _) = cache.get_or_build(42, "zzz", || (Vec::new(), 0));
        assert!(empty.is_empty());
        assert_eq!((cache.hits, cache.misses), (1, 2));

        // Fingerprint change invalidates cache.
        let (updated, hidden2) = cache.get_or_build(99, "zzz", || (sample, 1));
        assert_eq!(updated.len(), 1);
        assert_eq!(hidden2, 1);
        assert_eq!((cache.hits, cache.misses), (1, 3));
    }
}
