//! Self-only & opt-in shared cosmetics rendering data. Never modify gateway users or cached profile responses.
pub(super) mod assets;
pub(super) mod catalog;

use super::{Root, color, profile_editor::Kind, profile_frames, settings::Page};
use crate::{
    editor::Editor,
    net::{Request, Upload},
    plugins::local_cosmetics::{
        PersonalQolStore, SHARE_PREFIX, ShareItem, SharePayload, SharedCosmeticsStore, SharedEntry,
        SyncRegistry, UserCosmetics, allow_others_to_edit, auto_import_from_chat, encode_share,
        is_safe_http_url, now_unix_secs, parse_message_share, resolve_message_banner_attachment,
        set_setting, sharing_enabled, should_auto_import,
    },
};

pub(super) const IMAGE_FILTERS: &[super::native_dialog::FileFilter] = &[
    super::native_dialog::FileFilter {
        name: "Images & GIFs",
        spec: "*.gif;*.webp;*.png;*.jpg;*.jpeg;*.apng",
    },
    super::native_dialog::FileFilter {
        name: "All files",
        spec: "*.*",
    },
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum StudioSection {
    #[default]
    Studio,
    Outfits,
    FriendsSync,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum CatalogFilter {
    #[default]
    All,
    Favorites,
    Recent,
    Equipped,
}

pub(super) fn local_media_key(uid: Id, slot: &str, source: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    source.hash(&mut hash);
    format!("local-art:{uid}:{slot}:{}", hash.finish())
}

pub(super) fn now_unix_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

pub(super) fn downscale_static_if_needed(bytes: Vec<u8>, slot: &str) -> Vec<u8> {
    let (max_w, max_h) = if slot == "banner" {
        (1200u32, 500u32)
    } else if slot == "avatar" {
        (512u32, 512u32)
    } else if matches!(slot, "plate" | "nameplate_picture") {
        (600u32, 120u32)
    } else {
        return bytes;
    };
    let Ok(img) = image::load_from_memory(&bytes) else {
        return bytes;
    };
    if img.width() <= max_w && img.height() <= max_h {
        return bytes;
    }
    let resized = img.resize(max_w, max_h, image::imageops::FilterType::Triangle);
    let mut out = Vec::new();
    let mut cur = std::io::Cursor::new(&mut out);
    if resized.write_to(&mut cur, image::ImageFormat::WebP).is_ok() && !out.is_empty() {
        out
    } else {
        bytes
    }
}

pub(super) fn image_from_hydrated_bytes(key: &str, bytes: Vec<u8>) -> Arc<gpui::Image> {
    let format = super::image_format(key, &bytes);
    Arc::new(gpui::Image::from_bytes(format, bytes))
}
use catalog::{Card, Catalog};
use dc_state::{
    Id, Message, User,
    collectibles::{AvatarDecoration, Nameplate},
};
use gpui::{
    AnyElement, ClipboardItem, Context, Entity, FontWeight, SharedString, Subscription, div,
    prelude::*, px, rgba,
};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum MediaHydration {
    Loading,
    Ready {
        animated: bool,
        bytes_len: usize,
    },
    Failed {
        reason: String,
        attempts: u32,
        next_retry_ms: u64,
    },
}

fn apply_avatar_attachment(item: &mut ShareItem, message: &Message, single: bool) {
    if single && item.cosmetics.custom_avatar.is_none() {
        item.cosmetics.custom_avatar =
            crate::plugins::local_cosmetics::resolve_art_attachment(message, true);
    }
}

#[derive(Default)]
pub(super) struct PublishState {
    generation: u64,
    debounce: Option<gpui::Task<()>>,
    queue: std::collections::BTreeMap<(Id, Id), bool>,
    active: Option<(String, Id, Id, u64)>,
    last: HashMap<Id, u64>,
    pub status: String,
    pub errors: std::collections::BTreeMap<(Id, Id), String>,
}
impl PublishState {
    pub(super) fn busy(&self) -> bool {
        self.debounce.is_some() || self.active.is_some() || !self.queue.is_empty()
    }

    fn changed(&mut self) -> u64 {
        self.queue.retain(|_, force| *force);
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }
    fn due(&self, generation: u64, sharing: bool, enabled: bool) -> bool {
        sharing && enabled && generation == self.generation
    }
    fn matches(&self, key: &str) -> bool {
        self.active.as_ref().is_some_and(|a| a.0 == key)
    }
    fn duplicate(&self, cid: Id, hash: u64) -> bool {
        self.last.get(&cid) == Some(&hash)
    }
}

#[test]
fn custom_avatar_url_round_trips_and_uses_avatar_media_key() {
    let raw = "  https://cdn.example.com/media/avatar_12345  ";
    let normalized = assets::normalize_direct_image_url(raw);
    assert_eq!(normalized, "https://cdn.example.com/media/avatar_12345");
    assert!(is_safe_http_url(&normalized));

    let cosmetics = UserCosmetics {
        custom_avatar: Some(normalized.clone()),
        ..Default::default()
    };
    let (clean, stripped) = cosmetics.sanitized_for_share();
    assert!(!stripped);
    assert_eq!(clean.custom_avatar.as_deref(), Some(normalized.as_str()));

    let item = ShareItem {
        user_id: 4242,
        label: Some("Tester".into()),
        editable: true,
        updated_at: 1234,
        cosmetics: clean,
        banner_from_attachment: false,
    };
    let encoded = encode_share(&[item]).expect("encode share");
    let decoded = crate::plugins::local_cosmetics::decode_share(&encoded).expect("decode share");
    assert_eq!(
        decoded.entries[0].cosmetics.custom_avatar.as_deref(),
        Some(normalized.as_str())
    );
    let key = local_media_key(4242, "avatar", &normalized);
    assert!(key.starts_with("local-art:4242:avatar:"));
}

#[test]
fn local_cosmetics_debounce_gate_and_success_dedup() {
    let mut state = PublishState::default();
    assert!(!state.busy());
    state.queue.insert((1, 2), false);
    assert!(state.busy());
    let first = state.changed();
    assert!(!state.busy());
    let latest = state.changed();
    assert!(!state.due(first, true, true));
    assert!(!state.due(latest, false, true));
    assert!(!state.due(latest, true, false));
    assert!(state.due(latest, true, true));
    state.last.insert(1, 2);
    assert!(state.duplicate(1, 2));
    assert!(!state.duplicate(1, 3));
    assert!(!state.duplicate(2, 2));
    assert!(
        serde_json::from_str::<PersonalQolStore>("{}")
            .unwrap()
            .auto_sync
    );
}

fn prepare_sync(
    data: UserCosmetics,
    owner: Id,
    label: String,
    editable: bool,
) -> Result<(String, Vec<Upload>, u64), String> {
    use std::hash::{Hash, Hasher};
    let (clean, _) = data.sanitized_for_share();
    let mut files = Vec::new();
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    let mut banner_from_attachment = false;
    for (avatar, source) in [(false, data.banner), (true, data.custom_avatar)] {
        if let Some(raw) = source
            && let Some(mut file) = prepare_local_banner_upload(&raw).map_err(|e| {
                if avatar {
                    e.replace("banner", "avatar")
                } else {
                    e
                }
            })?
        {
            if avatar {
                file.description = Some("Gravecord shared avatar".into())
            } else {
                banner_from_attachment = true
            }
            avatar.hash(&mut hash);
            std::fs::read(&file.path)
                .map_err(|e| e.to_string())?
                .hash(&mut hash);
            files.push(file);
        }
    }
    let mut item = ShareItem {
        user_id: owner,
        label: Some(label),
        editable,
        updated_at: 0,
        cosmetics: clean,
        banner_from_attachment,
    };
    encode_share(std::slice::from_ref(&item))?.hash(&mut hash);
    item.updated_at = now_unix_secs();
    Ok((encode_share(&[item])?, files, hash.finish()))
}

#[derive(Default)]
pub(super) struct State {
    pub owner: Option<Id>,
    pub data: UserCosmetics,
    pub shared: SharedCosmeticsStore,
    pub sync: SyncRegistry,
    pub qol: PersonalQolStore,
    pub target: Option<Id>,
    sharing_on: bool,
    last_scanned_channel: Option<Id>,
    last_synced_guild: Option<Id>,
    pub catalog: Catalog,
    pub open: bool,
    pub tab: Option<Kind>,
    pub page: usize,
    pub fields: Vec<Entity<Editor>>,
    pub events: Vec<Subscription>,
    pub status: String,
    pub pins: HashSet<String>,
    pub returning: Option<super::profile_editor::Open>,
    pub media: HashMap<(Id, &'static str), String>,
    pub outfit_page: usize,
    outfit_loading: HashSet<String>,
    outfit_failed: HashSet<String>,
    pub media_by_source: HashMap<String, String>,
    pub media_sources: HashMap<(Id, &'static str), String>,
    hydration_tasks: HashMap<(Id, &'static str), gpui::Task<()>>,
    pub media_status: HashMap<(Id, &'static str), MediaHydration>,
    pub sync_in_flight: HashSet<Id>,
    pub sync_cooldowns_ms: HashMap<Id, u64>,
    pub hover_preview: Option<(Kind, Id)>,
    pub filter_favorites: bool,
    pub show_synced_drawer: bool,
    pub publishing: PublishState,
    pub section: StudioSection,
    pub catalog_filter: CatalogFilter,
    pub banner_popover_open: bool,
    pub banner_url_status: Option<(String, bool)>,
    pub banner_url_checking: bool,
    banner_generation: u64,
    pub avatar_popover_open: bool,
    pub avatar_url_status: Option<(String, bool)>,
    pub avatar_url_checking: bool,
    avatar_generation: u64,
    pub reset_menu_open: bool,
    pub channel_picker_open: bool,
    pub advanced_share_open: bool,
    pub advanced_manual_open: bool,
    pub editing_preset_id: Option<String>,
    pub editing_rule_preset_id: Option<String>,
    pub auto_outfit: crate::plugins::local_cosmetics::AutoOutfitController,
    pub expanded_code_msgs: HashSet<Id>,
    pub undo_stack: Vec<UserCosmetics>,
    pub studio_catalog_scroll: gpui::ScrollHandle,
    pub studio_preview_scroll: gpui::ScrollHandle,
    pub studio_page_scroll: gpui::ScrollHandle,
    pub friends_sync_scroll: gpui::ScrollHandle,
    pub outfits_scroll: gpui::ScrollHandle,
    pub friends_preview_id: Option<Id>,
    pub friends_list_cache: std::cell::RefCell<super::settings::friends_sync::FriendsListCache>,
    plates: HashMap<Id, Nameplate>,
    requested: HashSet<String>,
    routes: HashMap<String, String>,
    pub catalog_failures: HashMap<String, u8>,
    pub preview_epoch: u64,
    next_collection: u32,
    collections_done: bool,
}

impl Root {
    pub(super) fn local_self(&self, id: Id) -> Option<&UserCosmetics> {
        (self.local.owner == Some(id)
            && self
                .stores
                .current_user
                .as_ref()
                .is_some_and(|u| u.id == id)
            && crate::plugin_on!("LocalCosmetics"))
        .then_some(&self.local.data)
    }

    pub(super) fn local_cosmetics_for(&self, id: Id) -> Option<&UserCosmetics> {
        if let Some(mine) = self.local_self(id) {
            return Some(mine);
        }
        if !sharing_enabled() {
            return None;
        }
        self.local
            .shared
            .entries
            .get(&id)
            .filter(|e| !e.muted)
            .map(|e| &e.cosmetics)
    }

    pub(super) fn local_main(&self) -> bool {
        self.profile_editor
            .as_ref()
            .is_some_and(|e| e.guild.is_none())
            && self
                .local
                .owner
                .is_some_and(|id| self.local_self(id).is_some())
    }

    pub(super) fn local_plate<'a>(&'a self, user: &'a User) -> Option<&'a Nameplate> {
        self.local_cosmetics_for(user.id)
            .and_then(|_| self.local.plates.get(&user.id))
            .or(user.nameplate.as_deref())
    }

    pub(super) fn local_media(&self, id: Id, slot: &str) -> Option<(String, Arc<gpui::Image>)> {
        self.local_cosmetics_for(id)?;
        let key = self.local.media.get(&(id, slot))?;
        Some((key.clone(), self.images.get(key)?.clone()))
    }

    // Inactive presets are not active media slots. Reuse their image keys without
    // changing the owner's equipped avatar/banner or blocking the render thread.
    pub(super) fn outfit_media(
        &mut self,
        slot: &'static str,
        source: &str,
        cx: &mut Context<Self>,
    ) -> Option<(String, Arc<gpui::Image>)> {
        let owner = self.local.owner?;
        self.local_self(owner)?;
        if let Some(media) = self.local_media_by_source(source) {
            return Some(media);
        }
        if !assets::valid(source) {
            return None;
        }
        let key = local_media_key(owner, slot, source);
        if let Some(image) = self.images.get(&key).cloned() {
            return Some((key, image));
        }
        if self.local.outfit_loading.len() >= 4
            || self.local.outfit_failed.contains(&key)
            || !self.local.outfit_loading.insert(key.clone())
        {
            return None;
        }
        let source = source.to_owned();
        let task = cx.background_executor().spawn(async move {
            let bytes =
                assets::disk_cache_read(&source).or_else(|| assets::read_detailed(&source).ok())?;
            Some(if assets::animated(&bytes) {
                bytes
            } else {
                downscale_static_if_needed(bytes, slot)
            })
        });
        cx.spawn(async move |this, cx| {
            let bytes = task.await;
            let _ = this.update(cx, |this, cx| {
                this.local.outfit_loading.remove(&key);
                if this.local_self(owner).is_none() {
                    return;
                }
                if let Some(bytes) = bytes {
                    this.images
                        .insert(key.clone(), image_from_hydrated_bytes(&key, bytes));
                } else {
                    this.local.outfit_failed.insert(key);
                }
                cx.notify();
            });
        })
        .detach();
        None
    }

    pub(super) fn retry_outfit_images(&mut self) {
        self.local.outfit_failed.clear();
    }

    pub(super) fn local_media_by_source(&self, source: &str) -> Option<(String, Arc<gpui::Image>)> {
        if !crate::plugin_on!("LocalCosmetics") {
            return None;
        }
        let key = self.local.media_by_source.get(source)?;
        Some((key.clone(), self.images.get(key)?.clone()))
    }

    pub(super) fn local_avatar_source(&self, id: Id) -> Option<(String, String)> {
        let (key, _) = self.local_media(id, "avatar")?;
        Some((key, String::new()))
    }

    pub(super) fn local_active_target(&self) -> Option<Id> {
        let owner = self.local.owner?;
        match self.local.target {
            Some(id) if id == owner => Some(owner),
            Some(id) if sharing_enabled() && self.local.shared.entries.contains_key(&id) => {
                Some(id)
            }
            _ => Some(owner),
        }
    }

    pub(super) fn local_target_editable(&self, target: Id) -> bool {
        if Some(target) == self.local.owner {
            return true;
        }
        sharing_enabled()
            && self
                .local
                .shared
                .entries
                .get(&target)
                .is_some_and(|entry| entry.editable)
    }

    pub(super) fn local_cosmetics_of_target(&self, target: Id) -> Option<&UserCosmetics> {
        if Some(target) == self.local.owner {
            Some(&self.local.data)
        } else if sharing_enabled() {
            self.local.shared.entries.get(&target).map(|e| &e.cosmetics)
        } else {
            None
        }
    }

    pub(super) fn local_user_label(&self, id: Id) -> String {
        if Some(id) == self.local.owner
            && let Some(me) = self.stores.current_user.as_ref()
        {
            return me.display_name().to_owned();
        }
        if let Some(user) = self.stores.users.get(&id) {
            return user.display_name().to_owned();
        }
        if let Some(label) = self
            .local
            .shared
            .entries
            .get(&id)
            .and_then(|e| e.label.as_ref())
        {
            return label.clone();
        }
        id.to_string()
    }

    pub(super) fn sync_local_cosmetics(&mut self, cx: &mut Context<Self>) {
        let owner = self
            .stores
            .current_user
            .as_ref()
            .map(|u| u.id)
            .filter(|_| crate::plugin_on!("LocalCosmetics"));
        let sharing = owner.is_some() && sharing_enabled();
        if owner != self.local.owner {
            self.local = State {
                owner,
                target: owner,
                sharing_on: sharing,
                ..Default::default()
            };
            self.profile_effects.borrow_mut().pinned.clear();
            if let Some(id) = owner {
                self.local.data = UserCosmetics::load(id);
                self.local.shared = SharedCosmeticsStore::load(id);
                self.local.sync = SyncRegistry::load(id);
                self.local.qol = PersonalQolStore::load(id);

                self.hydrate_all_local(cx);
                if sharing && auto_import_from_chat() {
                    self.local.last_scanned_channel = self.channel;
                    self.scan_channel_shared_cosmetics(cx);
                    self.sync_all_decoration_channels(cx);
                }
            }
            super::regions::invalidate_all(cx);
        } else if sharing != self.local.sharing_on {
            self.local.sharing_on = sharing;
            if !sharing {
                self.local.publishing = PublishState::default();
                self.local.target = owner;
                self.local.last_scanned_channel = None;
            }
            self.hydrate_all_local(cx);
            if sharing && auto_import_from_chat() {
                self.local.last_scanned_channel = self.channel;
                self.scan_channel_shared_cosmetics(cx);
            }
            super::regions::invalidate_all(cx);
            cx.notify();
        } else if sharing && auto_import_from_chat() {
            if self.channel != self.local.last_scanned_channel {
                self.local.last_scanned_channel = self.channel;
                self.scan_channel_shared_cosmetics(cx);
            }
            if self.guild != self.local.last_synced_guild {
                self.local.last_synced_guild = self.guild;
                if let Some(gid) = self.guild {
                    self.sync_guild_decoration_channels(gid, false, cx);
                }
            }
        }
        let open = owner.is_some()
            && self
                .settings
                .as_ref()
                .is_some_and(|s| s.page == Page::Decorations);
        if self.local.open != open {
            self.local.open = open;
            if open {
                self.fetch_local(
                    "categories",
                    "/collectibles-categories?include_bundles=true&variants_return_style=2",
                );
                self.fetch_local("effects", "/user-profile-effects");
                self.fetch_local("v2", super::profile_editor::CATEGORIES_ROUTE);
                self.fetch_local("owned", super::profile_editor::PURCHASES_ROUTE);
                for tab in ["home", "orbs"] {
                    self.fetch_local(tab, &super::shop::data::shop_home_route(tab));
                }
                self.fetch_collection_page();
                self.hydrate_equipment();
                self.observe_cosmetics();
            } else {
                self.set_studio_hover(None, cx);
                self.local.pins.clear();
                self.local.fields.clear();
                self.local.events.clear();
                if let Some(editor) = self.local.returning.take() {
                    self.profile_editor = Some(editor);
                }
            }
        }
    }

    fn observe_cosmetics(&mut self) {
        let catalog = &mut self.local.catalog;
        for guild in &self.stores.guilds {
            for member in self.stores.members.of(guild.id) {
                for d in [
                    member.avatar_decoration.as_ref(),
                    member.user.avatar_decoration.as_deref(),
                ]
                .into_iter()
                .flatten()
                {
                    if d.sku_id > 0 {
                        catalog.add(Card {
                            kind: Kind::Decoration,
                            sku: d.sku_id,
                            label: format!("Observed {}", d.sku_id),
                            picture: d.static_url(),
                            asset: d
                                .asset
                                .as_deref()
                                .map(str::trim)
                                .filter(|a| !a.is_empty())
                                .map(str::to_owned),
                            palette: None,
                        });
                    }
                }
                if let Some(p) = &member.user.nameplate
                    && p.sku_id > 0
                {
                    let label = if p.label.trim().is_empty() {
                        format!("Observed {}", p.sku_id)
                    } else {
                        p.label.clone()
                    };
                    catalog.add(Card {
                        kind: Kind::Nameplate,
                        sku: p.sku_id,
                        label,
                        picture: p.static_url(),
                        palette: Some(p.palette.clone()),
                        asset: None,
                    });
                }
            }
        }
        for (key, body) in &self.fetched {
            if key.starts_with("shop:") {
                catalog.ingest(body);
            }
            if key.starts_with("profile:") {
                for profile in [body, &body["user_profile"], &body["guild_member_profile"]] {
                    if let Some(items) = profile["collectibles"].as_array() {
                        for item in items {
                            catalog.ingest(item);
                        }
                    }
                }
            }
        }
    }

    fn fetch_collection_page(&mut self) {
        if self.local.open && !self.local.collections_done {
            let offset = self.local.next_collection;
            self.fetch_local(
                &format!("collections-{offset}"),
                &super::shop::data::collections_route(offset, 5),
            );
        }
    }

    fn fetch_local(&mut self, key: &str, route: &str) {
        let Some(id) = self.local.owner else { return };
        if self.local.requested.insert(key.to_owned()) {
            self.local.routes.insert(key.to_owned(), route.to_owned());
            let _ = self.requests.send(Request::Fetch {
                key: format!("local-catalog:{id}:{key}"),
                route: route.to_owned(),
            });
        }
    }

    pub(super) fn set_studio_hover(&mut self, next: Option<(Kind, Id)>, cx: &mut Context<Self>) {
        if self.local.hover_preview == next {
            return;
        }
        let old = self.local.hover_preview;
        self.local.hover_preview = next;
        if matches!(old, Some((Kind::Effect, _))) || matches!(next, Some((Kind::Effect, _))) {
            self.local.preview_epoch = self.local.preview_epoch.wrapping_add(1);
            // Hover changes only the preview pin. Do not fetch every friend's frames again.
            let mut effects = self.profile_effects.borrow_mut();
            let hovered = next.and_then(|(kind, id)| (kind == Kind::Effect).then_some(id));
            if let Some(id) = hovered
                && effects.store.get(id).is_none_or(|fx| fx.layers.is_empty())
                && let Some(fx) = self
                    .local
                    .catalog
                    .effects
                    .get(&id)
                    .filter(|fx| !fx.layers.is_empty())
            {
                effects.store.insert_for(id, fx.clone());
            }
            effects.pin_locals(
                self.active_cosmetics_pairs()
                    .filter_map(|(_, c)| c.profile_effect_sku)
                    .chain(hovered),
            );
            drop(effects);
            if let Some((Kind::Effect, id)) = next
                && self
                    .profile_effects
                    .borrow()
                    .store
                    .get(id)
                    .is_none_or(|e| e.layers.is_empty())
            {
                self.fetch_local(
                    &format!("hover-{id}"),
                    &dc_state::profile_effects::product_route(id),
                );
            }
        }
        // The Settings pane observes Root. Hover changes do not affect chat or member regions.
        cx.notify();
    }

    fn retry_catalog_key(&mut self, key: &str) {
        if let Some(route) = self.local.routes.get(key).cloned() {
            self.local.requested.remove(key);
            self.fetch_local(key, &route);
        }
    }

    pub(super) fn retry_studio_art(&mut self, cx: &mut Context<Self>) {
        for key in std::mem::take(&mut self.local.catalog_failures).into_keys() {
            self.retry_catalog_key(&key);
        }
        for key in self
            .images
            .retries
            .forget_resting_with_prefix("local-preview:")
        {
            self.requested.remove(&key);
        }
        {
            let mut tiles = self.gif_tiles.borrow_mut();
            tiles.clear_failed_with_prefix("local-tile:");
            tiles.clear_failed_with_prefix("pe-stream:studio-hover:");
        }
        crate::net::clear_studio_image_errors();
        self.local.preview_epoch = self.local.preview_epoch.wrapping_add(1);
        self.profile_effects.borrow_mut().retry_pinned();
        super::regions::invalidate_all(cx);
        cx.notify();
    }

    pub(super) fn local_catalog_fetched(
        &mut self,
        key: &str,
        body: &Value,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self.local.owner else {
            return;
        };
        let Some(key) = key.strip_prefix(&format!("local-catalog:{owner}:")) else {
            return;
        };
        if key == "categories"
            && (body["fetch_failed"] == true
                || body.as_array().is_some_and(Vec::is_empty)
                || (!body.is_array() && !body["categories"].is_array())
                || body["categories"].as_array().is_some_and(Vec::is_empty))
        {
            self.fetch_local("bare", "/collectibles-categories");
            return;
        }
        let mut missing = false;
        if let Some(id) = key
            .strip_prefix("hover-")
            .and_then(|s| s.parse::<Id>().ok())
        {
            if let Some(effect) = dc_state::profile_effects::ProfileEffect::from_product(body)
                .filter(|e| !e.layers.is_empty())
            {
                self.local.catalog.effects.insert(id, effect.clone());
                self.profile_effects
                    .borrow_mut()
                    .store
                    .insert_for(id, effect);
            } else {
                missing = self
                    .profile_effects
                    .borrow()
                    .store
                    .get(id)
                    .is_none_or(|e| e.layers.is_empty());
            }
        }
        if missing || (body["fetch_failed"] == true && !key.starts_with("hover-")) {
            let count = self
                .local
                .catalog_failures
                .entry(key.to_owned())
                .or_default();
            *count = count.saturating_add(1);
            if *count <= 2 {
                let delay = 600u64 * u64::from(*count);
                let key = key.to_owned();
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(delay))
                        .await;
                    let _ = this.update(cx, |this, _| {
                        if this.local.owner == Some(owner)
                            && this.local.catalog_failures.contains_key(&key)
                        {
                            this.retry_catalog_key(&key);
                        }
                    });
                })
                .detach();
            }
        } else {
            self.local.catalog_failures.remove(key);
            self.local.catalog.ingest(body);
            if key.starts_with("collections-") {
                if let Some(next) = catalog::next_page(self.local.next_collection, body) {
                    self.local.next_collection = next;
                    self.fetch_collection_page();
                } else {
                    self.local.collections_done = true;
                }
            }
            self.hydrate_equipment();
        }
        super::regions::invalidate_all(cx);
        cx.notify();
    }

    pub(super) fn save_local(&mut self, data: UserCosmetics, cx: &mut Context<Self>) {
        let Some(id) = self.local.owner.filter(|id| self.local_self(*id).is_some()) else {
            return;
        };
        if data != self.local.data {
            self.schedule_auto_sync(cx);
        }
        data.save(id);
        self.local.data = data;
        self.local.status.clear();
        self.hydrate_all_local(cx);
        super::regions::invalidate_all(cx);
        cx.notify();
    }

    pub(super) fn push_local_undo(&mut self, prev: UserCosmetics) {
        if self.local.undo_stack.last() == Some(&prev) {
            return;
        }
        self.local.undo_stack.push(prev);
        if self.local.undo_stack.len() > 16 {
            self.local.undo_stack.remove(0);
        }
    }

    pub(super) fn undo_local_cosmetics(&mut self, cx: &mut Context<Self>) {
        let Some(prev) = self.local.undo_stack.pop() else {
            return;
        };
        self.save_local(prev, cx);
        self.show_success_toast("Undid last change.".to_owned(), cx);
        cx.notify();
    }

    /// Lists text-postable channels in the given server, sorted by channel position.
    pub(super) fn local_cosmetics_guild_text_channels(&self, guild_id: Id) -> Vec<(Id, String)> {
        let Some(guild) = self.stores.guild(guild_id) else {
            return Vec::new();
        };
        let mut channels: Vec<(i64, Id, String)> = guild
            .channels
            .iter()
            .filter(|c| {
                c.kind == dc_state::ChannelKind::Text || c.kind == dc_state::ChannelKind::Other(5)
            })
            .map(|c| (c.position, c.id, c.name.clone()))
            .collect();
        channels.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
        channels
            .into_iter()
            .map(|(_, id, name)| (id, name))
            .collect()
    }

    pub(super) fn channel_name_in_guild(&self, guild_id: Id, channel_id: Id) -> Option<String> {
        self.stores
            .guild(guild_id)
            .and_then(|g| g.channels.iter().find(|c| c.id == channel_id))
            .map(|c| c.name.clone())
    }

    pub(super) fn set_primary_sync_channel(
        &mut self,
        guild_id: Id,
        channel_id: Id,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self.local.owner else {
            return;
        };
        self.local.sync.set_primary_channel(guild_id, channel_id);
        self.local.sync.save(owner);
        self.local.channel_picker_open = false;
        let label = self
            .channel_name_in_guild(guild_id, channel_id)
            .map(|n| format!("#{n}"))
            .unwrap_or_else(|| channel_id.to_string());
        self.show_success_toast(format!("Auto-syncing with {label}…"), cx);
        self.fetch_sync_channel_page(guild_id, channel_id, None, 0, true, cx);
        cx.notify();
    }

    pub(super) fn pick_local_banner_file(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.local_active_target() else {
            return;
        };
        if !self.local_target_editable(target) {
            self.local.banner_url_status =
                Some(("This user's look is view-only.".to_owned(), false));
            cx.notify();
            return;
        }
        let expected_owner = self.local.owner;
        self.local.banner_generation = self.local.banner_generation.wrapping_add(1);
        let generation = self.local.banner_generation;
        self.local.banner_url_checking = false;
        let picked = super::native_dialog::open_paths(
            gpui::PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("Choose a banner image or GIF".into()),
            },
            IMAGE_FILTERS,
            cx,
        );
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let path_for_read = path.clone();
            let info_res = cx
                .background_executor()
                .spawn(async move {
                    let bytes = std::fs::read(&path_for_read)
                        .map_err(|_| "Could not read that image file.".to_owned())?;
                    if bytes.len() > assets::LIMIT {
                        return Err(
                            "That image is over 8 MiB (too large to share via Discord).".to_owned()
                        );
                    }
                    let info = assets::inspect(&bytes).ok_or_else(|| {
                        "Unsupported image file. Pick a GIF, WebP, PNG, or JPEG.".to_owned()
                    })?;
                    let url = assets::file_url(&path_for_read)
                        .ok_or_else(|| "Invalid file path.".to_owned())?;
                    Ok((
                        url,
                        if info.animated {
                            bytes
                        } else {
                            downscale_static_if_needed(bytes, "banner")
                        },
                        info,
                    ))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(owner) = this.local.owner else {
                    return;
                };
                if expected_owner != Some(owner) || generation != this.local.banner_generation {
                    return;
                }
                match info_res {
                    Ok((url, final_bytes, info)) => {
                        let badge = info.shareable_badge_text(true);
                        let key = local_media_key(owner, "banner", &url);
                        let bytes_len = final_bytes.len();
                        this.images
                            .insert(key.clone(), image_from_hydrated_bytes(&key, final_bytes));
                        this.local.media_status.insert(
                            (owner, "banner"),
                            MediaHydration::Ready {
                                animated: info.animated,
                                bytes_len,
                            },
                        );
                        let mut c = this.local.data.clone();
                        this.push_local_undo(c.clone());
                        c.banner = Some(url);
                        this.local.banner_url_status = Some((badge.clone(), true));
                        this.local.banner_url_checking = false;
                        this.local.target = Some(owner);
                        this.save_local(c, cx);
                        this.show_success_toast(badge, cx);
                    }
                    Err(err) => {
                        this.local.banner_url_status = Some((err.clone(), false));
                        this.local.banner_url_checking = false;
                        this.put_app_toast(err, false, cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn apply_local_banner_url(&mut self, raw: String, cx: &mut Context<Self>) {
        let Some(target) = self.local_active_target() else {
            return;
        };
        if !self.local_target_editable(target) {
            self.local.banner_url_status =
                Some(("This user's look is view-only.".to_owned(), false));
            cx.notify();
            return;
        }
        let normalized = assets::normalize_direct_image_url(&raw);
        if !is_safe_http_url(&normalized) {
            self.local.banner_url_status = Some((
                "Paste a direct https:// link to a GIF, WebP, PNG, or JPEG.".to_owned(),
                false,
            ));
            cx.notify();
            return;
        }
        let expected_owner = self.local.owner;
        self.local.banner_generation = self.local.banner_generation.wrapping_add(1);
        let generation = self.local.banner_generation;
        self.local.banner_url_checking = true;
        self.local.banner_url_status = Some(("Checking image link…".to_owned(), true));
        cx.notify();
        let url_for_fetch = normalized.clone();
        let task = cx.background_executor().spawn(async move {
            let bytes = assets::read_detailed(&url_for_fetch)?;
            let info = assets::inspect(&bytes).ok_or(assets::AssetError::UnsupportedFormat)?;
            let bytes = if info.animated {
                bytes
            } else {
                downscale_static_if_needed(bytes, "banner")
            };
            Ok::<_, assets::AssetError>((bytes, info))
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| {
                if expected_owner != this.local.owner || generation != this.local.banner_generation
                {
                    return;
                }
                this.local.banner_url_checking = false;
                match res {
                    Ok((final_bytes, info)) => {
                        let badge = info.shareable_badge_text(false);
                        let key = local_media_key(target, "banner", &normalized);
                        let bytes_len = final_bytes.len();
                        this.images
                            .insert(key.clone(), image_from_hydrated_bytes(&key, final_bytes));
                        this.local.media_status.insert(
                            (target, "banner"),
                            MediaHydration::Ready {
                                animated: info.animated,
                                bytes_len,
                            },
                        );
                        if let Some(mut c) = this.local_cosmetics_of_target(target).cloned() {
                            if Some(target) == this.local.owner {
                                this.push_local_undo(c.clone());
                            }
                            c.banner = Some(normalized);
                            this.local.banner_url_status = Some((badge.clone(), true));
                            this.save_local_target(target, c, cx);
                            this.show_success_toast(badge, cx);
                        }
                    }
                    Err(err) => {
                        this.local.banner_url_status = Some((err.short_message(), false));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn clear_local_banner(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.local_active_target() else {
            return;
        };
        if !self.local_target_editable(target) {
            return;
        }
        let Some(mut c) = self.local_cosmetics_of_target(target).cloned() else {
            return;
        };
        if Some(target) == self.local.owner {
            self.push_local_undo(c.clone());
        }
        c.banner = None;
        self.local.banner_generation = self.local.banner_generation.wrapping_add(1);
        self.local.banner_url_checking = false;
        self.local.banner_url_status = None;
        self.save_local_target(target, c, cx);
    }

    pub(super) fn pick_local_avatar_file(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.local_active_target() else {
            return;
        };
        if !self.local_target_editable(target) {
            self.local.avatar_url_status =
                Some(("This user's look is view-only.".to_owned(), false));
            cx.notify();
            return;
        }
        let expected_owner = self.local.owner;
        self.local.avatar_generation = self.local.avatar_generation.wrapping_add(1);
        let generation = self.local.avatar_generation;
        self.local.avatar_url_checking = false;
        let picked = super::native_dialog::open_paths(
            gpui::PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("Choose a profile avatar image or GIF".into()),
            },
            IMAGE_FILTERS,
            cx,
        );
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let path_for_read = path.clone();
            let info_res = cx
                .background_executor()
                .spawn(async move {
                    let bytes = std::fs::read(&path_for_read)
                        .map_err(|_| "Could not read that image file.".to_owned())?;
                    if bytes.len() > assets::LIMIT {
                        return Err(
                            "That image is over 8 MiB (too large to share via Discord).".to_owned()
                        );
                    }
                    let info = assets::inspect(&bytes).ok_or_else(|| {
                        "Unsupported image file. Pick a GIF, WebP, PNG, or JPEG.".to_owned()
                    })?;
                    let url = assets::file_url(&path_for_read)
                        .ok_or_else(|| "Invalid file path.".to_owned())?;
                    Ok((
                        url,
                        if info.animated {
                            bytes
                        } else {
                            downscale_static_if_needed(bytes, "avatar")
                        },
                        info,
                    ))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(owner) = this.local.owner else {
                    return;
                };
                if expected_owner != Some(owner) || generation != this.local.avatar_generation {
                    return;
                }
                match info_res {
                    Ok((url, final_bytes, info)) => {
                        let badge = info.shareable_badge_text(true);
                        let key = local_media_key(owner, "avatar", &url);
                        let bytes_len = final_bytes.len();
                        this.images
                            .insert(key.clone(), image_from_hydrated_bytes(&key, final_bytes));
                        this.local.media_status.insert(
                            (owner, "avatar"),
                            MediaHydration::Ready {
                                animated: info.animated,
                                bytes_len,
                            },
                        );
                        let mut c = this.local.data.clone();
                        this.push_local_undo(c.clone());
                        c.custom_avatar = Some(url);
                        this.local.avatar_url_status = Some((badge.clone(), true));
                        this.local.avatar_url_checking = false;
                        this.local.target = Some(owner);
                        this.save_local(c, cx);
                        this.show_success_toast(badge, cx);
                    }
                    Err(err) => {
                        this.local.avatar_url_status = Some((err.clone(), false));
                        this.local.avatar_url_checking = false;
                        this.put_app_toast(err, false, cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn apply_local_avatar_url(&mut self, raw: String, cx: &mut Context<Self>) {
        let Some(target) = self.local_active_target() else {
            return;
        };
        if !self.local_target_editable(target) {
            self.local.avatar_url_status =
                Some(("This user's look is view-only.".to_owned(), false));
            cx.notify();
            return;
        }
        let normalized = assets::normalize_direct_image_url(&raw);
        if !is_safe_http_url(&normalized) {
            self.local.avatar_url_status = Some((
                "Paste a direct https:// link to a GIF, WebP, PNG, or JPEG.".to_owned(),
                false,
            ));
            cx.notify();
            return;
        }
        let expected_owner = self.local.owner;
        self.local.avatar_generation = self.local.avatar_generation.wrapping_add(1);
        let generation = self.local.avatar_generation;
        self.local.avatar_url_checking = true;
        self.local.avatar_url_status = Some(("Checking image link…".to_owned(), true));
        cx.notify();
        let url_for_fetch = normalized.clone();
        let task = cx.background_executor().spawn(async move {
            let bytes = assets::read_detailed(&url_for_fetch)?;
            let info = assets::inspect(&bytes).ok_or(assets::AssetError::UnsupportedFormat)?;
            let bytes = if info.animated {
                bytes
            } else {
                downscale_static_if_needed(bytes, "avatar")
            };
            Ok::<_, assets::AssetError>((bytes, info))
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| {
                if expected_owner != this.local.owner || generation != this.local.avatar_generation
                {
                    return;
                }
                this.local.avatar_url_checking = false;
                match res {
                    Ok((final_bytes, info)) => {
                        let badge = info.shareable_badge_text(false);
                        let key = local_media_key(target, "avatar", &normalized);
                        let bytes_len = final_bytes.len();
                        this.images
                            .insert(key.clone(), image_from_hydrated_bytes(&key, final_bytes));
                        this.local.media_status.insert(
                            (target, "avatar"),
                            MediaHydration::Ready {
                                animated: info.animated,
                                bytes_len,
                            },
                        );
                        if let Some(mut c) = this.local_cosmetics_of_target(target).cloned() {
                            if Some(target) == this.local.owner {
                                this.push_local_undo(c.clone());
                            }
                            c.custom_avatar = Some(normalized);
                            this.local.avatar_url_status = Some((badge.clone(), true));
                            this.save_local_target(target, c, cx);
                            this.show_success_toast(badge, cx);
                        }
                    }
                    Err(err) => {
                        this.local.avatar_url_status = Some((err.short_message(), false));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn clear_local_avatar(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.local_active_target() else {
            return;
        };
        if !self.local_target_editable(target) {
            return;
        }
        let Some(mut c) = self.local_cosmetics_of_target(target).cloned() else {
            return;
        };
        if Some(target) == self.local.owner {
            self.push_local_undo(c.clone());
        }
        c.custom_avatar = None;
        self.local.avatar_generation = self.local.avatar_generation.wrapping_add(1);
        self.local.avatar_url_checking = false;
        self.local.avatar_url_status = None;
        self.save_local_target(target, c, cx);
    }

    pub(super) fn save_local_target(
        &mut self,
        target: Id,
        data: UserCosmetics,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self.local.owner else {
            return;
        };
        if target == owner {
            self.save_local(data, cx);
            return;
        }
        if !sharing_enabled() {
            return;
        }
        let Some(entry) = self.local.shared.entries.get_mut(&target) else {
            return;
        };
        if !entry.editable {
            self.local.status = "This user's shared decorations are view-only.".to_owned();
            cx.notify();
            return;
        }
        entry.cosmetics = data;
        entry.updated_at = now_unix_secs();
        self.local.shared.save(owner);
        self.local.status.clear();
        self.hydrate_all_local(cx);
        super::regions::invalidate_all(cx);
        cx.notify();
    }

    fn active_cosmetics_pairs(&self) -> impl Iterator<Item = (Id, &UserCosmetics)> {
        let owner = self.local.owner;
        let shared = owner.is_some() && (self.local.sharing_on || sharing_enabled());
        owner.into_iter().map(|uid| (uid, &self.local.data)).chain(
            self.local
                .shared
                .entries
                .iter()
                .filter_map(move |(&uid, entry)| {
                    (shared && Some(uid) != owner && !entry.muted)
                        .then_some((uid, &entry.cosmetics))
                }),
        )
    }

    fn hydrate_equipment(&mut self) {
        let mut pinned_effects = Vec::new();
        let mut missing_products = Vec::new();
        let mut frame_layers_to_request = Vec::new();

        for (_, c) in self.active_cosmetics_pairs() {
            if let Some(id) = c.profile_effect_sku {
                pinned_effects.push(id);
                if let Some(fx) = self
                    .local
                    .catalog
                    .effects
                    .get(&id)
                    .filter(|fx| !fx.layers.is_empty())
                {
                    self.profile_effects
                        .borrow_mut()
                        .store
                        .insert_for(id, fx.clone());
                } else if self.profile_effects.borrow().store.get(id).is_none() {
                    missing_products.push(id);
                }
            }
            if let Some(id) = c.profile_frame_sku {
                if let Some(f) = self.local.catalog.frames.get(&id).cloned() {
                    frame_layers_to_request.push(f);
                } else {
                    missing_products.push(id);
                }
            }
        }

        if let Some((Kind::Effect, id)) = self.local.hover_preview {
            pinned_effects.push(id);
            if let Some(fx) = self
                .local
                .catalog
                .effects
                .get(&id)
                .filter(|fx| !fx.layers.is_empty())
            {
                self.profile_effects
                    .borrow_mut()
                    .store
                    .insert_for(id, fx.clone());
            }
        }
        self.profile_effects.borrow_mut().pin_locals(pinned_effects);
        for f in &frame_layers_to_request {
            self.request_local_frame_layers(f);
        }
        for id in missing_products {
            self.fetch_local(
                &format!("product-{id}"),
                &format!("/collectibles-products/{id}"),
            );
        }
    }

    pub(super) fn hydrate_all_local(&mut self, cx: &mut Context<Self>) {
        self.local.sharing_on = sharing_enabled();
        self.hydrate_equipment();
        let pairs: Vec<_> = self
            .active_cosmetics_pairs()
            .map(|(uid, c)| (uid, c.clone()))
            .collect();
        self.local.plates.clear();

        let mut active_slots = HashSet::new();
        let mut desired_sources = HashMap::new();

        for (uid, c) in &pairs {
            if let Some(plate_pic) = c.nameplate_picture.as_ref() {
                let plate = Nameplate {
                    sku_id: plate_pic.parse().unwrap_or(0),
                    label: if Some(*uid) == self.local.owner {
                        "Local".into()
                    } else {
                        "Shared".into()
                    },
                    palette: c.nameplate_palette.clone().unwrap_or_default(),
                };
                if plate.sku_id != 0 {
                    self.request_image(format!("nameplate:{}", plate.sku_id), plate.static_url());
                }
                self.local.plates.insert(*uid, plate);
            }
            let valid_source = |s: &str| {
                if Some(*uid) == self.local.owner {
                    assets::valid(s)
                } else {
                    is_safe_http_url(s)
                }
            };
            let sources = [
                (
                    "avatar",
                    c.custom_avatar.clone().filter(|s| valid_source(s)),
                ),
                ("banner", c.banner.clone().filter(|s| valid_source(s))),
                (
                    "plate",
                    c.nameplate_picture.clone().filter(|s| valid_source(s)),
                ),
                (
                    "decoration",
                    c.avatar_decoration
                        .as_ref()
                        .and_then(|d| d.asset.clone())
                        .filter(|s| valid_source(s)),
                ),
            ];
            for (slot, source) in sources {
                if let Some(source) = source {
                    active_slots.insert((*uid, slot));
                    desired_sources.insert((*uid, slot), source);
                }
            }
        }

        self.local
            .hydration_tasks
            .retain(|k, _| active_slots.contains(k));
        self.local.media.retain(|k, _| active_slots.contains(k));
        self.local
            .media_sources
            .retain(|k, _| active_slots.contains(k));
        self.local
            .media_status
            .retain(|k, _| active_slots.contains(k));
        self.local.media_by_source.clear();

        for ((uid, slot), source) in desired_sources {
            let key = local_media_key(uid, slot, &source);
            self.local
                .media_by_source
                .insert(source.clone(), key.clone());
            let same = self.local.media.get(&(uid, slot)) == Some(&key);
            if same && self.local.hydration_tasks.contains_key(&(uid, slot)) {
                continue;
            }
            self.local.hydration_tasks.remove(&(uid, slot));
            self.local.media.insert((uid, slot), key.clone());
            self.local.media_sources.insert((uid, slot), source.clone());
            if let Some(img) = self.images.get(&key) {
                let anim = assets::animated(img.bytes());
                let bytes_len = img.bytes().len();
                self.local.media_status.insert(
                    (uid, slot),
                    MediaHydration::Ready {
                        animated: anim,
                        bytes_len,
                    },
                );
                continue;
            }
            self.spawn_media_hydration(uid, slot, source, key, 0, cx);
        }
    }

    fn spawn_media_hydration(
        &mut self,
        uid: Id,
        slot: &'static str,
        source: String,
        key: String,
        attempt: u32,
        cx: &mut Context<Self>,
    ) {
        self.local
            .media_status
            .insert((uid, slot), MediaHydration::Loading);
        let owner = self.local.owner;
        let source_for_task = source.clone();
        let task = cx.background_executor().spawn(async move {
            let bytes = if let Some(bytes) = assets::disk_cache_read(&source_for_task) {
                bytes
            } else {
                let bytes = assets::read_detailed(&source_for_task)?;
                assets::disk_cache_write(&source_for_task, uid, slot, &bytes);
                bytes
            };
            let anim = assets::animated(&bytes);
            let final_bytes = if anim {
                bytes
            } else {
                downscale_static_if_needed(bytes, slot)
            };
            Ok::<_, assets::AssetError>((anim, final_bytes))
        });
        let hydration = cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.local.owner != owner || this.local.media.get(&(uid, slot)) != Some(&key) {
                    return;
                }
                this.local.hydration_tasks.remove(&(uid,slot));
                match result {
                    Ok((anim, final_bytes)) => {
                        let bytes_len = final_bytes.len();
                        this.images
                            .insert(key.clone(), image_from_hydrated_bytes(&key, final_bytes));
                        this.local.media_status.insert(
                            (uid, slot),
                            MediaHydration::Ready {
                                animated: anim,
                                bytes_len,
                            },
                        );
                    }
                    Err(err) => {
                        let reason = err.short_message();
                        let next_attempt = attempt + 1;
                        let backoff_secs: u64 = match next_attempt {
                            1 => 3,
                            2 => 10,
                            3 => 30,
                            _ => 90,
                        };
                        let now_ms = now_unix_ms();
                        this.local.media_status.insert(
                            (uid, slot),
                            MediaHydration::Failed {
                                reason: reason.clone(),
                                attempts: next_attempt,
                                next_retry_ms: now_ms + backoff_secs * 1000,
                            },
                        );
                        if Some(uid) == owner {
                            this.local.status = format!("Cannot load {slot}: {reason}");
                        } else if slot == "banner"
                            && matches!(err, assets::AssetError::HttpStatus(403 | 404))
                            && let Some(entry) = this.local.shared.entries.get(&uid)
                            && let (Some(gid), Some(cid)) =
                                (entry.source_guild_id, entry.banner_source_channel_id)
                        {
                            // Refresh expired Discord attachment URL from sync channel.
                            this.fetch_sync_channel_page(gid, cid, None, 0, false, cx);
                        }
                        if next_attempt <= 4 {
                            let retry_key = key.clone();
                            let retry_src = source.clone();
                            cx.spawn(async move |this, cx| {
                                cx.background_executor()
                                    .timer(std::time::Duration::from_secs(backoff_secs))
                                    .await;
                                let _ = this.update(cx, |this, cx| {
                                    if this.local.owner == owner
                                        && this.local.media.get(&(uid, slot)) == Some(&retry_key)
                                        && matches!(this.local.media_status.get(&(uid, slot)), Some(MediaHydration::Failed { attempts, .. }) if *attempts == next_attempt)
                                        && !this.images.has_bytes(&retry_key)
                                    {
                                        this.spawn_media_hydration(
                                            uid,
                                            slot,
                                            retry_src,
                                            retry_key,
                                            next_attempt,
                                            cx,
                                        );
                                    }
                                });
                            })
                            .detach();
                        }
                    }
                }
                super::regions::invalidate_all(cx);
                cx.notify();
            });
        });
        self.local.hydration_tasks.insert((uid, slot), hydration);
    }

    pub(super) fn retry_local_media(
        &mut self,
        uid: Id,
        slot: &'static str,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.local.media_sources.get(&(uid, slot)).cloned() else {
            return;
        };
        let key = local_media_key(uid, slot, &source);
        self.images.invalidate(&key);
        self.spawn_media_hydration(uid, slot, source, key, 0, cx);
        cx.notify();
    }

    pub(super) fn local_image_pins(&self, protected: &mut HashSet<u64>) {
        if self.local.owner.is_none() {
            return;
        }
        let mut pin = |key: &str| {
            if let Some(id) = self.images.peek_id(key) {
                protected.insert(id);
            }
        };
        for k in self.local.media.values().chain(self.local.pins.iter()) {
            pin(k);
        }
        for (uid, c) in self.active_cosmetics_pairs() {
            if let Some(id) = c.profile_frame_sku
                && let Some(f) = self.local.catalog.frames.get(&id)
            {
                for l in &f.layers {
                    pin(&profile_frames::layer_key(&f.sku, &l.id));
                }
            }
            if let Some(p) = self.local.plates.get(&uid) {
                pin(&format!("nameplate:{}", p.sku_id));
            }
            if let Some(d) = &c.avatar_decoration {
                pin(&super::member_avatars::decoration_static_key(d));
                pin(&super::member_avatars::decoration_animated_key(d));
            }
        }
    }

    pub(super) fn local_equip(&mut self, kind: Kind, id: Id, cx: &mut Context<Self>) {
        let Some(target) = self.local_active_target() else {
            return;
        };
        let Some(mut c) = self.local_cosmetics_of_target(target).cloned() else {
            return;
        };
        if !self.local_target_editable(target) {
            self.local.status = "This user's shared decorations are view-only.".to_owned();
            cx.notify();
            return;
        }
        if Some(target) == self.local.owner {
            self.push_local_undo(c.clone());
        }
        let card = self.local.catalog.get(kind, id);
        if let Some(owner) = self.local.owner
            && target == owner
        {
            self.local.qol.push_recent(kind.item_kind(), id);
            self.local.qol.save(owner);
        }
        match kind {
            Kind::Decoration => {
                c.avatar_decoration = Some(AvatarDecoration {
                    sku_id: id,
                    asset: card.and_then(|c| c.asset.clone()),
                    expires_at: None,
                })
            }
            Kind::Nameplate => {
                c.nameplate_picture = Some(id.to_string());
                c.nameplate_palette = card.and_then(|c| c.palette.clone());
            }
            Kind::Effect => c.profile_effect_sku = Some(id),
            Kind::Frame => c.profile_frame_sku = Some(id),
        }
        self.save_local_target(target, c, cx)
    }

    pub(super) fn build_share_code_for(&self, target: Id) -> Result<(String, bool), &'static str> {
        let owner = self.local.owner.ok_or("Not signed in.")?;
        let cosmetics = self
            .local_cosmetics_of_target(target)
            .ok_or("No decorations found for user.")?;
        let (clean, stripped_local) = cosmetics.sanitized_for_share();
        let editable = if target == owner {
            allow_others_to_edit()
        } else {
            self.local
                .shared
                .entries
                .get(&target)
                .is_some_and(|e| e.editable)
        };
        let item = ShareItem {
            user_id: target,
            label: Some(self.local_user_label(target)),
            editable,
            updated_at: now_unix_secs(),
            cosmetics: clean,
            banner_from_attachment: false,
        };
        let code = encode_share(&[item])?;
        Ok((code, stripped_local))
    }

    pub(super) fn build_share_code_with_local_banner(
        &self,
        target: Id,
    ) -> Result<(String, Option<Upload>, bool), String> {
        let owner = self
            .local
            .owner
            .ok_or_else(|| "Not signed in.".to_owned())?;
        if target == owner
            && let Some(raw_banner) = self.local.data.banner.as_deref()
            && let Some(upload) = prepare_local_banner_upload(raw_banner)?
        {
            let mut for_share = self.local.data.clone();
            for_share.banner = None;
            let (clean, other_stripped) = for_share.sanitized_for_share();
            let item = ShareItem {
                user_id: target,
                label: Some(self.local_user_label(target)),
                editable: allow_others_to_edit(),
                updated_at: now_unix_secs(),
                cosmetics: clean,
                banner_from_attachment: true,
            };
            let code = encode_share(&[item]).map_err(str::to_owned)?;
            return Ok((code, Some(upload), other_stripped));
        }
        let (code, stripped_local) = self.build_share_code_for(target).map_err(str::to_owned)?;
        Ok((code, None, stripped_local))
    }

    pub(super) fn build_group_pack_code(&self) -> Result<(String, bool), &'static str> {
        let owner = self.local.owner.ok_or("Not signed in.")?;
        let mut stripped_any = false;
        let mut items = Vec::new();
        let (own_clean, own_stripped) = self.local.data.sanitized_for_share();
        stripped_any |= own_stripped;
        if !own_clean.is_empty() || self.local.shared.entries.is_empty() {
            items.push(ShareItem {
                user_id: owner,
                label: Some(self.local_user_label(owner)),
                editable: allow_others_to_edit(),
                updated_at: now_unix_secs(),
                cosmetics: own_clean,
                banner_from_attachment: false,
            });
        }
        for (&uid, entry) in &self.local.shared.entries {
            let (clean, stripped) = entry.cosmetics.sanitized_for_share();
            stripped_any |= stripped;
            items.push(ShareItem {
                user_id: uid,
                label: entry
                    .label
                    .clone()
                    .or_else(|| Some(self.local_user_label(uid))),
                editable: entry.editable,
                updated_at: entry.updated_at.max(now_unix_secs()),
                cosmetics: clean,
                banner_from_attachment: false,
            });
        }
        let code = encode_share(&items)?;
        Ok((code, stripped_any))
    }

    pub(super) fn apply_shared_payload(
        &mut self,
        payload: SharePayload,
        source_message_id: Option<Id>,
        cx: &mut Context<Self>,
    ) -> (usize, Option<Id>) {
        let Some(owner) = self.local.owner else {
            return (0, None);
        };
        let single_id = (payload.entries.len() == 1).then(|| payload.entries[0].user_id);
        let mut count = 0usize;
        let mut self_changed = false;
        let mut shared_changed = false;
        for item in payload.entries {
            if item.user_id == owner {
                let mut next = item.cosmetics;
                if let Some(existing_banner) = self.local.data.banner.as_ref()
                    && existing_banner
                        .trim()
                        .get(..5)
                        .is_some_and(|p| p.eq_ignore_ascii_case("file:"))
                    && (item.banner_from_attachment || next.banner.is_none())
                {
                    next.banner = Some(existing_banner.clone());
                }
                self.local.data = next;
                self_changed = true;
                count += 1;
            } else {
                let label = item.label.or_else(|| {
                    self.stores
                        .users
                        .get(&item.user_id)
                        .map(|u| u.display_name().to_owned())
                });
                let prev = self.local.shared.entries.get(&item.user_id);
                let prev_muted = prev.is_some_and(|e| e.muted);
                self.local.shared.entries.insert(
                    item.user_id,
                    SharedEntry {
                        user_id: item.user_id,
                        label,
                        editable: item.editable,
                        cosmetics: item.cosmetics,
                        updated_at: item.updated_at,
                        source_message_id,
                        source_guild_id: None,
                        source_channel_id: None,
                        banner_source_channel_id: None,
                        banner_source_message_id: None,
                        muted: prev_muted,
                    },
                );
                shared_changed = true;
                count += 1;
            }
        }
        if self_changed {
            self.local.data.save(owner);
            self.schedule_auto_sync(cx);
        }
        if shared_changed {
            self.local.shared.save(owner);
        }
        if count > 0 {
            self.hydrate_all_local(cx);
            super::regions::invalidate_all(cx);
            cx.notify();
        }
        (count, single_id)
    }

    pub(super) fn remove_shared_user(&mut self, user_id: Id, cx: &mut Context<Self>) {
        let Some(owner) = self.local.owner else {
            return;
        };
        if self.local.shared.entries.remove(&user_id).is_some() {
            self.local.shared.save(owner);
            if self.local.target == Some(user_id) {
                self.local.target = Some(owner);
            }
            self.hydrate_all_local(cx);
            super::regions::invalidate_all(cx);
            cx.notify();
        }
    }

    pub(super) fn share_code_to_composer(
        &mut self,
        code: String,
        attachment: Option<Upload>,
        cx: &mut Context<Self>,
    ) {
        if self.channel.is_some() {
            let existing = self.composer.read(cx).text().to_owned();
            let next = if existing.trim().is_empty() {
                code
            } else if existing.ends_with('\n') || existing.ends_with(' ') {
                format!("{existing}{code}")
            } else {
                format!("{existing}\n{code}")
            };
            self.composer.update(cx, |editor, _| editor.set_text(&next));
            let attached = if let Some(upload) = attachment {
                self.sync_channel_attachments();
                if let Some(mut pending) = super::uploads::Pending::from_upload(upload) {
                    pending.anonymise = Some(false);
                    if !self
                        .pending_files
                        .iter()
                        .any(|existing| existing.path == pending.path)
                    {
                        self.pending_files.push(pending);
                    }
                    true
                } else {
                    false
                }
            } else {
                false
            };
            self.close_settings(cx);
            self.show_success_toast(
                if attached {
                    "Share code + banner attached in chat box — press Enter to send!".to_owned()
                } else {
                    "Share code placed in chat box — press Enter to send!".to_owned()
                },
                cx,
            );
            cx.notify();
        } else {
            cx.write_to_clipboard(ClipboardItem::new_string(code));
            if attachment.is_some() {
                let msg = "No open channel — share code copied without local banner. Open a channel or click Publish to Sync Channel to attach your local banner.".to_owned();
                self.local.status = msg.clone();
                self.show_success_toast(msg, cx);
                cx.notify();
            } else {
                self.show_success_toast(
                    "No open channel — share code copied to clipboard!".to_owned(),
                    cx,
                );
            }
        }
    }

    pub(super) fn maybe_auto_import_shared_message(
        &mut self,
        message: &Message,
        cx: &mut Context<Self>,
    ) {
        if !sharing_enabled() || !message.content.contains(SHARE_PREFIX) {
            return;
        }
        let Some(owner) = self.local.owner else {
            return;
        };
        let Some(payload) = parse_message_share(&message.content) else {
            return;
        };
        let guild_id = self.guild_of_channel(message.channel_id);
        let mut sync_changed = false;
        let mut newly_discovered = false;
        if let Some(gid) = guild_id {
            if self.local.sync.register(gid, message.channel_id, false) {
                sync_changed = true;
                newly_discovered = true;
            }
            if message.author.id == owner {
                self.local
                    .sync
                    .record_my_post(gid, message.channel_id, message.id, now_unix_ms());
                sync_changed = true;
            }
            self.local.sync.record_watermark(
                gid,
                message.channel_id,
                Some(message.id),
                now_unix_ms(),
            );
        }
        if sync_changed {
            self.local.sync.save(owner);
        }
        if !auto_import_from_chat() {
            return;
        }
        let att_banner = resolve_message_banner_attachment(message);
        let single_entry = payload.entries.len() == 1;
        let mut changed = false;
        for mut item in payload.entries {
            apply_avatar_attachment(&mut item, message, single_entry);
            let has_att_banner = item.banner_from_attachment
                || (single_entry && item.cosmetics.banner.is_none() && att_banner.is_some());
            if has_att_banner && let Some(ref url) = att_banner {
                item.cosmetics.banner = Some(url.clone());
            }
            let existing = self.local.shared.entries.get(&item.user_id);
            let same_msg_url_refresh = existing.is_some_and(|prev| {
                prev.source_message_id == Some(message.id)
                    && item.cosmetics.banner.is_some()
                    && prev.cosmetics.banner != item.cosmetics.banner
            });
            if should_auto_import(owner, message.author.id, message.id, &item, existing)
                || (item.user_id == message.author.id
                    && item.user_id != owner
                    && same_msg_url_refresh)
            {
                let label = item
                    .label
                    .or_else(|| Some(message.author.display_name().to_owned()));
                let prev_muted = existing.is_some_and(|e| e.muted);
                self.local.shared.entries.insert(
                    item.user_id,
                    SharedEntry {
                        user_id: item.user_id,
                        label,
                        editable: item.editable,
                        cosmetics: item.cosmetics,
                        updated_at: item.updated_at,
                        source_message_id: Some(message.id),
                        source_guild_id: guild_id,
                        source_channel_id: Some(message.channel_id),
                        banner_source_channel_id: has_att_banner.then_some(message.channel_id),
                        banner_source_message_id: has_att_banner.then_some(message.id),
                        muted: prev_muted,
                    },
                );
                changed = true;
            }
        }
        if sync_changed {
            self.local.sync.save(owner);
        }
        if changed {
            self.local.shared.save(owner);
            self.hydrate_all_local(cx);
            super::regions::invalidate_all(cx);
            cx.notify();
        }
        if newly_discovered && let Some(gid) = guild_id {
            self.fetch_sync_channel_page(gid, message.channel_id, None, 0, true, cx);
        }
    }

    pub(super) fn handle_deleted_sync_message(
        &mut self,
        channel_id: Id,
        message_id: Id,
        cx: &mut Context<Self>,
    ) {
        if !sharing_enabled() {
            return;
        }
        let Some(owner) = self.local.owner else {
            return;
        };
        if self.local.sync.clear_deleted_post(channel_id, message_id) {
            self.local.publishing.last.remove(&channel_id);
            self.local.sync.save(owner);
            cx.notify();
        }
    }

    pub(super) fn toggle_sync_channel(
        &mut self,
        guild_id: Id,
        channel_id: Id,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self.local.owner else {
            return;
        };
        if self.local.sync.is_registered(guild_id, channel_id) {
            self.local.sync.unregister(guild_id, channel_id);
            self.local.sync.save(owner);
            self.show_success_toast("Removed Decorations Sync Channel.".to_owned(), cx);
        } else {
            self.local.sync.register(guild_id, channel_id, true);
            self.local.sync.save(owner);
            self.show_success_toast(
                "Registered as Decorations Sync Channel — syncing…".to_owned(),
                cx,
            );
            self.fetch_sync_channel_page(guild_id, channel_id, None, 0, true, cx);
        }
        cx.notify();
    }

    pub(super) fn sync_all_decoration_channels(&mut self, cx: &mut Context<Self>) {
        if !auto_import_from_chat() {
            return;
        }
        let channels = self.local.sync.all_channels();
        for (gid, cfg) in channels {
            self.sync_single_channel_with_cooldown(gid, &cfg, false, cx);
        }
    }

    pub(super) fn sync_guild_decoration_channels(
        &mut self,
        guild_id: Id,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        if !auto_import_from_chat() && !force {
            return;
        }
        let channels = self.local.sync.channels_for_guild(guild_id).to_vec();
        for cfg in channels {
            self.sync_single_channel_with_cooldown(guild_id, &cfg, force, cx);
        }
    }

    fn sync_single_channel_with_cooldown(
        &mut self,
        guild_id: Id,
        cfg: &crate::plugins::local_cosmetics::SyncChannelConfig,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        let now_ms = now_unix_ms();
        let cooldown_ms = if force { 5_000 } else { 60_000 };
        let last = self
            .local
            .sync_cooldowns_ms
            .get(&cfg.channel_id)
            .copied()
            .unwrap_or(cfg.last_synced_ms);
        if now_ms.saturating_sub(last) < cooldown_ms {
            return;
        }
        // Fetch without `after` so automatic sync also sees edited posts and refreshed attachment URLs.
        self.fetch_sync_channel_page(guild_id, cfg.channel_id, None, 0, !force, cx);
    }

    fn fetch_sync_channel_page(
        &mut self,
        guild_id: Id,
        channel_id: Id,
        cursor: Option<Id>,
        page: u8,
        incremental: bool,
        cx: &mut Context<Self>,
    ) {
        if page == 0 && !self.local.sync_in_flight.insert(channel_id) {
            return;
        }
        self.local
            .sync_cooldowns_ms
            .insert(channel_id, now_unix_ms());
        let route = match cursor {
            Some(id) if incremental => {
                format!("/channels/{channel_id}/messages?limit=100&after={id}")
            }
            Some(id) => format!("/channels/{channel_id}/messages?limit=100&before={id}"),
            None => format!("/channels/{channel_id}/messages?limit=100"),
        };
        let mode = if incremental { "after" } else { "before" };
        let _ = self.requests.send(Request::Fetch {
            key: format!("local-sync:{guild_id}:{channel_id}:{page}:{mode}"),
            route,
        });
        cx.notify();
    }

    pub(super) fn handle_local_sync_fetched(
        &mut self,
        key: &str,
        body: &Value,
        cx: &mut Context<Self>,
    ) {
        let Some(rest) = key.strip_prefix("local-sync:") else {
            return;
        };
        let mut parts = rest.split(':');
        let (Some(gid), Some(cid), Some(page), Some(mode)) = (
            parts.next().and_then(|s| s.parse::<Id>().ok()),
            parts.next().and_then(|s| s.parse::<Id>().ok()),
            parts.next().and_then(|s| s.parse::<u8>().ok()),
            parts.next(),
        ) else {
            return;
        };
        let Some(owner) = self.local.owner else {
            self.local.sync_in_flight.remove(&cid);
            return;
        };
        if body["fetch_failed"] == true {
            self.local.sync_in_flight.remove(&cid);
            return;
        }
        let Some(arr) = body.as_array() else {
            self.local.sync_in_flight.remove(&cid);
            return;
        };

        let mut newest_id: Option<Id> = None;
        let mut oldest_id: Option<Id> = None;
        let mut changed = false;

        for raw in arr {
            let Some(msg) = Message::from_value(raw) else {
                continue;
            };
            newest_id = Some(newest_id.map_or(msg.id, |p| p.max(msg.id)));
            oldest_id = Some(oldest_id.map_or(msg.id, |p| p.min(msg.id)));
            if !msg.content.contains(SHARE_PREFIX) {
                continue;
            }
            if msg.author.id == owner {
                self.local
                    .sync
                    .record_my_post(gid, cid, msg.id, now_unix_ms());
            }
            let Some(payload) = parse_message_share(&msg.content) else {
                continue;
            };
            let att_banner = resolve_message_banner_attachment(&msg);
            let single_entry = payload.entries.len() == 1;
            for mut item in payload.entries {
                apply_avatar_attachment(&mut item, &msg, single_entry);
                let has_att_banner = item.banner_from_attachment
                    || (single_entry && item.cosmetics.banner.is_none() && att_banner.is_some());
                if has_att_banner && let Some(ref url) = att_banner {
                    item.cosmetics.banner = Some(url.clone());
                }
                let existing = self.local.shared.entries.get(&item.user_id);
                let same_msg_url_refresh = existing.is_some_and(|prev| {
                    prev.source_message_id == Some(msg.id)
                        && item.cosmetics.banner.is_some()
                        && prev.cosmetics.banner != item.cosmetics.banner
                });
                if should_auto_import(owner, msg.author.id, msg.id, &item, existing)
                    || (item.user_id == msg.author.id
                        && item.user_id != owner
                        && same_msg_url_refresh)
                {
                    let label = item
                        .label
                        .or_else(|| Some(msg.author.display_name().to_owned()));
                    let prev_muted = existing.is_some_and(|e| e.muted);
                    self.local.shared.entries.insert(
                        item.user_id,
                        SharedEntry {
                            user_id: item.user_id,
                            label,
                            editable: item.editable,
                            cosmetics: item.cosmetics,
                            updated_at: item.updated_at,
                            source_message_id: Some(msg.id),
                            source_guild_id: Some(gid),
                            source_channel_id: Some(cid),
                            banner_source_channel_id: has_att_banner.then_some(cid),
                            banner_source_message_id: has_att_banner.then_some(msg.id),
                            muted: prev_muted,
                        },
                    );
                    changed = true;
                }
            }
        }

        self.local
            .sync
            .record_watermark(gid, cid, newest_id, now_unix_ms());
        self.local.sync.save(owner);
        if changed {
            self.local.shared.save(owner);
            self.hydrate_all_local(cx);
            super::regions::invalidate_all(cx);
        }

        // Paginate responsibly up to 3 pages (300 recent messages) on initial catch-up.
        const MAX_INITIAL_SYNC_PAGES: u8 = 3;
        if mode == "before"
            && arr.len() >= 100
            && page + 1 < MAX_INITIAL_SYNC_PAGES
            && let Some(cursor) = oldest_id
        {
            self.fetch_sync_channel_page(gid, cid, Some(cursor), page + 1, false, cx);
        } else {
            self.local.sync_in_flight.remove(&cid);
        }
        cx.notify();
    }

    fn schedule_auto_sync(&mut self, cx: &mut Context<Self>) {
        let Some(owner) = self.local.owner else {
            return;
        };
        if !self.local.qol.auto_sync
            || !sharing_enabled()
            || !self.local.sync.all_channels().iter().any(|(_, c)| c.pinned)
        {
            return;
        }
        let generation = self.local.publishing.changed();
        self.local.publishing.debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(1700))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.local.owner == Some(owner) && generation == this.local.publishing.generation
                {
                    this.local.publishing.debounce = None;
                    cx.notify();
                }
                if this.local.owner != Some(owner)
                    || !this.local.publishing.due(
                        generation,
                        sharing_enabled(),
                        this.local.qol.auto_sync,
                    )
                {
                    return;
                }
                for (gid, c) in this.local.sync.all_channels() {
                    if c.pinned {
                        this.local
                            .publishing
                            .queue
                            .entry((gid, c.channel_id))
                            .or_insert(false);
                    }
                }
                this.drive_publish(cx);
                cx.notify();
            });
        }));
    }

    pub(super) fn publish_to_sync_channel(
        &mut self,
        guild_id: Id,
        channel_id: Id,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self.local.owner.filter(|_| sharing_enabled()) else {
            return;
        };
        self.local.sync.register(guild_id, channel_id, true);
        self.local.sync.save(owner);
        self.local
            .publishing
            .queue
            .insert((guild_id, channel_id), true);
        self.drive_publish(cx);
    }

    fn drive_publish(&mut self, cx: &mut Context<Self>) {
        let Some(owner) = self.local.owner.filter(|_| sharing_enabled()) else {
            return;
        };
        if self.local.publishing.active.is_some() {
            return;
        }
        while let Some(((gid, cid), force)) = self.local.publishing.queue.pop_first() {
            if !self.publish_allowed(gid, cid, force) {
                continue;
            }
            let generation = self.local.publishing.generation;
            let key = format!("local-publish:{owner}:{gid}:{cid}:{}", now_unix_ms());
            self.local.publishing.active = Some((key.clone(), gid, cid, 0));
            self.local.publishing.status = if force {
                "Syncing…"
            } else {
                "Auto-syncing…"
            }
            .into();
            let data = self.local.data.clone();
            let label = self.local_user_label(owner);
            let editable = allow_others_to_edit();
            cx.notify();
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move { prepare_sync(data, owner, label, editable) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if !this.local.publishing.matches(&key) {
                        return;
                    }
                    if !this.publish_allowed(gid, cid, force)
                        || (!force && generation != this.local.publishing.generation)
                    {
                        this.local.publishing.active = None;
                        this.local.publishing.status.clear();
                        this.drive_publish(cx);
                        cx.notify();
                        return;
                    }
                    match result {
                        Ok((content, files, hash)) => {
                            let prev = this
                                .local
                                .sync
                                .channels_for_guild(gid)
                                .iter()
                                .find(|c| c.channel_id == cid)
                                .and_then(|c| c.my_last_post_id);
                            if !force
                                && prev.is_some()
                                && this.local.publishing.duplicate(cid, hash)
                            {
                                this.local.publishing.active = None;
                                this.local.publishing.status = "Synced ✓".into();
                                this.drive_publish(cx);
                                cx.notify();
                                return;
                            }
                            this.local.publishing.active = Some((key.clone(), gid, cid, hash));
                            if this
                                .requests
                                .send(Request::PublishLocalCosmetics {
                                    owner,
                                    key: key.clone(),
                                    channel: cid,
                                    content,
                                    files,
                                    replace_message: prev,
                                })
                                .is_err()
                            {
                                this.handle_local_publish_result(
                                    &key,
                                    &serde_json::json!({"error":"Disconnected"}),
                                    cx,
                                );
                            }
                        }
                        Err(error) => this.handle_local_publish_result(
                            &key,
                            &serde_json::json!({"error":error}),
                            cx,
                        ),
                    }
                });
            })
            .detach();
            break;
        }
    }

    fn publish_allowed(&self, gid: Id, cid: Id, force: bool) -> bool {
        sharing_enabled()
            && (force || self.local.qol.auto_sync)
            && self
                .local
                .sync
                .channels_for_guild(gid)
                .iter()
                .any(|c| c.channel_id == cid && c.pinned)
    }

    pub(super) fn handle_local_publish_result(
        &mut self,
        key: &str,
        body: &Value,
        cx: &mut Context<Self>,
    ) {
        if !self.local.publishing.matches(key) {
            return;
        }
        let Some((_, gid, cid, hash)) = self.local.publishing.active.take() else {
            return;
        };
        if let Some(owner) = self.local.owner
            && sharing_enabled()
            && self.local.sync.is_registered(gid, cid)
        {
            if body["ok"] == true
                && let Some(id) = body["message"]["id"].as_str().and_then(|s| s.parse().ok())
            {
                self.local.sync.record_my_post(gid, cid, id, now_unix_ms());
                self.local.sync.save(owner);
                self.local.publishing.last.insert(cid, hash);
                if self.local.publishing.queue.is_empty()
                    && self.local.publishing.debounce.is_none()
                    && self.local.publishing.errors.is_empty()
                {
                    self.put_app_toast("Look synced".into(), true, cx);
                }
                self.local.publishing.errors.remove(&(gid, cid));
                self.local.publishing.status = "Synced ✓".into();
            } else {
                self.local.publishing.status.clear();
                self.local.publishing.errors.insert(
                    (gid, cid),
                    body["error"].as_str().unwrap_or("Sync failed").to_owned(),
                );
            }
        }
        self.drive_publish(cx);
        cx.notify();
    }

    pub(super) fn save_preset(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(owner) = self.local.owner else {
            return;
        };
        let id = format!("preset-{}", now_unix_ms());
        let Some(preset) =
            self.local
                .qol
                .save_preset(id, &name, self.local.data.clone(), now_unix_secs())
        else {
            return;
        };
        self.local.qol.save(owner);
        self.show_success_toast(format!("Saved outfit \"{}\"!", preset.name), cx);
        cx.notify();
    }

    pub(super) fn update_preset(&mut self, preset_id: &str, cx: &mut Context<Self>) {
        let Some(owner) = self.local.owner else {
            return;
        };
        if self
            .local
            .qol
            .update_preset(preset_id, self.local.data.clone(), now_unix_secs())
        {
            self.local.qol.save(owner);
            self.show_success_toast("Updated outfit with your current look!".to_owned(), cx);
            cx.notify();
        }
    }

    pub(super) fn rename_preset(
        &mut self,
        preset_id: &str,
        new_name: String,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self.local.owner else {
            return;
        };
        if self
            .local
            .qol
            .rename_preset(preset_id, &new_name, now_unix_secs())
        {
            self.local.qol.save(owner);
            self.local.editing_preset_id = None;
            self.show_success_toast("Outfit renamed!".to_owned(), cx);
            cx.notify();
        }
    }

    pub(super) fn apply_preset(&mut self, preset_id: &str, cx: &mut Context<Self>) {
        let Some(cosmetics) = self
            .local
            .qol
            .presets
            .iter()
            .find(|p| p.id == preset_id)
            .map(|p| p.cosmetics.clone())
        else {
            return;
        };
        self.push_local_undo(self.local.data.clone());
        self.save_local(cosmetics, cx);
        self.put_app_toast("Outfit equipped".into(), true, cx);
    }

    pub(super) fn apply_and_share_preset(&mut self, preset_id: &str, cx: &mut Context<Self>) {
        let Some(cosmetics) = self
            .local
            .qol
            .presets
            .iter()
            .find(|p| p.id == preset_id)
            .map(|p| p.cosmetics.clone())
        else {
            return;
        };
        self.push_local_undo(self.local.data.clone());
        self.save_local(cosmetics, cx);
        if let Some(gid) = self.guild
            && let Some(cfg) = self.local.sync.primary_channel_for_guild(gid).cloned()
        {
            self.publish_to_sync_channel(gid, cfg.channel_id, cx);
        } else if let Some((gid, cfg)) = self.local.sync.all_channels().into_iter().next() {
            self.publish_to_sync_channel(gid, cfg.channel_id, cx);
        } else {
            self.local.section = StudioSection::FriendsSync;
            self.show_success_toast(
                "Equipped! Pick a server channel to share your look.".to_owned(),
                cx,
            );
            cx.notify();
        }
    }

    pub(super) fn delete_preset(&mut self, preset_id: &str, cx: &mut Context<Self>) {
        let Some(owner) = self.local.owner else {
            return;
        };
        if self.local.qol.delete_preset(preset_id) {
            if self.local.editing_preset_id.as_deref() == Some(preset_id) {
                self.local.editing_preset_id = None;
            }
            self.local.qol.save(owner);
            cx.notify();
        }
    }

    pub(in crate::ui) fn reconcile_auto_outfit(&mut self, cx: &mut Context<Self>) {
        if !crate::plugin_on!("LocalCosmetics") || self.local.owner.is_none() {
            return;
        }
        let focus_mode = self.stores.notification_quiet_mode();
        let running_games: Vec<String> = self
            .detect
            .store
            .running_games()
            .iter()
            .filter_map(|g| g.name.clone())
            .collect();
        let next = self.local.auto_outfit.evaluate(
            &self.local.data,
            &self.local.qol.presets,
            focus_mode,
            &running_games,
        );
        if let Some(cosmetics) = next {
            self.save_local(cosmetics, cx);
        }
    }

    pub(super) fn update_preset_auto_rule(
        &mut self,
        preset_id: &str,
        rule: crate::plugins::local_cosmetics::OutfitTriggerRule,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self.local.owner else {
            return;
        };
        if let Some(preset) = self
            .local
            .qol
            .presets
            .iter_mut()
            .find(|p| p.id == preset_id)
        {
            preset.auto_rule = rule;
            self.local.qol.save(owner);
            self.reconcile_auto_outfit(cx);
            cx.notify();
        }
    }

    pub(super) fn toggle_favorite_item(&mut self, kind: Kind, sku: Id, cx: &mut Context<Self>) {
        let Some(owner) = self.local.owner else {
            return;
        };
        self.local.qol.toggle_favorite(kind.item_kind(), sku);
        self.local.qol.save(owner);
        cx.notify();
    }

    pub(super) fn shuffle_local_tab(&mut self, kind: Kind, cx: &mut Context<Self>) {
        let matching: Vec<Id> = self
            .local
            .catalog
            .cards
            .iter()
            .filter(|c| c.kind == kind)
            .map(|c| c.sku)
            .collect();
        if matching.is_empty() {
            return;
        }
        let idx = (now_unix_ms() as usize) % matching.len();
        self.local_equip(kind, matching[idx], cx);
    }

    pub(super) fn toggle_mute_shared_user(&mut self, uid: Id, cx: &mut Context<Self>) {
        let Some(owner) = self.local.owner else {
            return;
        };
        if self.local.shared.toggle_muted(uid).is_some() {
            self.local.shared.save(owner);
            self.hydrate_all_local(cx);
            super::regions::invalidate_all(cx);
            cx.notify();
        }
    }

    pub(super) fn scan_channel_shared_cosmetics(&mut self, cx: &mut Context<Self>) {
        if let Some(channel) = self.channel {
            self.scan_channel_shared_cosmetics_in(channel, cx);
        }
    }

    pub(super) fn scan_channel_shared_cosmetics_in(&mut self, channel: Id, cx: &mut Context<Self>) {
        if !auto_import_from_chat() {
            return;
        }
        let Some(owner) = self.local.owner else {
            return;
        };
        let Some(messages) = self.stores.messages.get(&channel) else {
            return;
        };
        let candidates: Vec<Message> = messages
            .iter()
            .filter(|m| m.content.contains(SHARE_PREFIX))
            .cloned()
            .collect();
        let mut changed = false;
        let mut sync_changed = false;
        let guild_id = self.guild_of_channel(channel);
        for message in candidates {
            if let Some(gid) = guild_id {
                if self.local.sync.register(gid, channel, false) {
                    sync_changed = true;
                }
                if message.author.id == owner {
                    self.local
                        .sync
                        .record_my_post(gid, channel, message.id, now_unix_ms());
                    sync_changed = true;
                }
            }
            let Some(payload) = parse_message_share(&message.content) else {
                continue;
            };
            let att_banner = resolve_message_banner_attachment(&message);
            let single_entry = payload.entries.len() == 1;
            for mut item in payload.entries {
                apply_avatar_attachment(&mut item, &message, single_entry);
                let has_att_banner = item.banner_from_attachment
                    || (single_entry && item.cosmetics.banner.is_none() && att_banner.is_some());
                if has_att_banner && let Some(ref url) = att_banner {
                    item.cosmetics.banner = Some(url.clone());
                }
                let existing = self.local.shared.entries.get(&item.user_id);
                let same_msg_url_refresh = existing.is_some_and(|prev| {
                    prev.source_message_id == Some(message.id)
                        && item.cosmetics.banner.is_some()
                        && prev.cosmetics.banner != item.cosmetics.banner
                });
                if should_auto_import(owner, message.author.id, message.id, &item, existing)
                    || (item.user_id == message.author.id
                        && item.user_id != owner
                        && same_msg_url_refresh)
                {
                    let label = item
                        .label
                        .or_else(|| Some(message.author.display_name().to_owned()));
                    let prev_muted = existing.is_some_and(|e| e.muted);
                    self.local.shared.entries.insert(
                        item.user_id,
                        SharedEntry {
                            user_id: item.user_id,
                            label,
                            editable: item.editable,
                            cosmetics: item.cosmetics,
                            updated_at: item.updated_at,
                            source_message_id: Some(message.id),
                            source_guild_id: guild_id,
                            source_channel_id: Some(channel),
                            banner_source_channel_id: has_att_banner.then_some(channel),
                            banner_source_message_id: has_att_banner.then_some(message.id),
                            muted: prev_muted,
                        },
                    );
                    changed = true;
                }
            }
        }
        if sync_changed {
            self.local.sync.save(owner);
        }
        if changed {
            self.local.shared.save(owner);
            self.hydrate_all_local(cx);
            super::regions::invalidate_all(cx);
            cx.notify();
        }
    }

    pub(super) fn local_cosmetics_message_accessory(
        &self,
        message: &Message,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !crate::plugin_on!("LocalCosmetics") || !message.content.contains(SHARE_PREFIX) {
            return None;
        }
        let Some(mut payload) = parse_message_share(&message.content) else {
            return None;
        };
        let att_banner = resolve_message_banner_attachment(message);
        if payload.entries.len() == 1 {
            apply_avatar_attachment(&mut payload.entries[0], message, true);
        }
        if payload.entries.len() == 1
            && (payload.entries[0].banner_from_attachment
                || payload.entries[0].cosmetics.banner.is_none())
            && let Some(ref url) = att_banner
        {
            payload.entries[0].cosmetics.banner = Some(url.clone());
        }
        let msg_id = message.id;
        let author_name = message.author.display_name().to_owned();
        let author_avatar = {
            let (key, _) = self.guild_avatar_source_in(&message.author, None);
            self.images.get(&key).cloned()
        };
        let author_initial = author_name
            .chars()
            .next()
            .map(|ch| ch.to_uppercase().to_string())
            .unwrap_or_else(|| "?".to_owned());

        let render_avatar = |img_opt: Option<Arc<gpui::Image>>, initial: String| {
            if let Some(av) = img_opt {
                gpui::img(av)
                    .size(px(28.))
                    .flex_none()
                    .rounded_full()
                    .object_fit(gpui::ObjectFit::Cover)
                    .into_any_element()
            } else {
                div()
                    .size(px(28.))
                    .flex_none()
                    .rounded_full()
                    .bg(rgba(0x5865f2ff))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.))
                    .font_weight(FontWeight(700.))
                    .text_color(rgba(0xffffffff))
                    .child(initial)
                    .into_any_element()
            }
        };

        let render_chip = |label: String, accent: bool| {
            div()
                .flex_none()
                .px(px(7.))
                .py(px(2.))
                .rounded_full()
                .bg(if accent {
                    rgba(0x5865f22e)
                } else {
                    rgba(0xffffff14)
                })
                .text_size(px(11.))
                .font_weight(FontWeight(550.))
                .text_color(if accent {
                    rgba(0xb7beffff).into()
                } else {
                    color("--text-default")
                })
                .child(label)
        };

        // Zero-friction onboarding banner when LocalCosmetics is ON but sharing is still OFF.
        if !sharing_enabled() {
            let onboarding_payload = payload.clone();
            let preview_chips: Vec<String> = if payload.entries.len() == 1 {
                let item = &payload.entries[0];
                let mut list: Vec<String> = item
                    .cosmetics
                    .badge_chips(item.banner_from_attachment)
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
                if list.is_empty() {
                    list.push("Custom Look".to_owned());
                }
                list
            } else {
                vec![format!("{} friends", payload.entries.len())]
            };

            return Some(
                div()
                    .id(SharedString::from(format!("lc-onboard-card-{msg_id}")))
                    .mt(px(4.))
                    .p(px(10.))
                    .max_w(px(460.))
                    .rounded(px(10.))
                    .bg(color("--background-surface-higher"))
                    .border_1()
                    .border_color(rgba(0x5865f266))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(render_avatar(author_avatar, author_initial))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.))
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .font_weight(FontWeight(650.))
                                            .text_color(color("--text-strong"))
                                            .child("Want to see friends' custom decorations?"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(color("--text-muted"))
                                            .child(format!(
                                                "{author_name} shared a custom profile look."
                                            )),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(4.))
                            .children(preview_chips.into_iter().map(|c| render_chip(c, false))),
                    )
                    .child(
                        div().flex().items_center().gap(px(8.)).child(
                            div()
                                .id(SharedString::from(format!("lc-enable-apply-{msg_id}")))
                                .cursor_pointer()
                                .rounded(px(7.))
                                .px(px(12.))
                                .py(px(6.))
                                .bg(rgba(0x5865f2ff))
                                .hover(|s| s.bg(rgba(0x5865f2cc)))
                                .text_size(px(12.))
                                .font_weight(FontWeight(650.))
                                .text_color(rgba(0xffffffff))
                                .child("Enable & Apply")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    set_setting("shareDecorations", true);
                                    this.sync_local_cosmetics(cx);
                                    let (applied, _) = this.apply_shared_payload(
                                        onboarding_payload.clone(),
                                        Some(msg_id),
                                        cx,
                                    );
                                    this.show_success_toast(
                                        format!(
                                            "Sharing enabled! Applied {applied} custom look(s)."
                                        ),
                                        cx,
                                    );
                                })),
                        ),
                    )
                    .into_any_element(),
            );
        }

        let owner = self.local.owner?;
        let count = payload.entries.len();
        let single = (count == 1).then(|| &payload.entries[0]);

        let (primary_name, subtitle) = if let Some(item) = single {
            let name = item
                .label
                .clone()
                .unwrap_or_else(|| self.local_user_label(item.user_id));
            (name, "Updated their look".to_owned())
        } else {
            (
                author_name.clone(),
                format!("Shared a group pack ({count} friends)"),
            )
        };

        let already_applied = payload.entries.iter().all(|item| {
            if item.user_id == owner {
                let (mine_clean, _) = self.local.data.sanitized_for_share();
                let (item_clean, _) = item.cosmetics.sanitized_for_share();
                let has_local_file_banner = self.local.data.banner.as_deref().is_some_and(|b| {
                    b.trim()
                        .get(..5)
                        .is_some_and(|p| p.eq_ignore_ascii_case("file:"))
                });
                let mut item_cmp = item_clean;
                if has_local_file_banner && item.banner_from_attachment && att_banner.is_some() {
                    item_cmp.banner = None;
                }
                mine_clean == item_cmp
            } else {
                self.local
                    .shared
                    .entries
                    .get(&item.user_id)
                    .is_some_and(|e| e.cosmetics == item.cosmetics && e.editable == item.editable)
            }
        });

        let payload_apply = payload.clone();
        let payload_edit = payload.clone();
        let single_target =
            single.map(|item| (item.user_id, item.editable || item.user_id == owner));
        let raw_token = crate::plugins::local_cosmetics::extract_share_token(&message.content)
            .unwrap_or_default()
            .to_owned();
        let code_expanded = self.local.expanded_code_msgs.contains(&msg_id);

        let is_auto_synced = self
            .guild_of_channel(message.channel_id)
            .is_some_and(|gid| self.local.sync.is_registered(gid, message.channel_id));
        let single_uid = single.map(|item| item.user_id);
        let banner_status =
            single_uid.and_then(|uid| self.local.media_status.get(&(uid, "banner")));
        let banner_animated = matches!(
            banner_status,
            Some(MediaHydration::Ready { animated: true, .. })
        ) || single.is_some_and(|item| {
            item.banner_from_attachment
                || item
                    .cosmetics
                    .banner
                    .as_deref()
                    .is_some_and(|b| b.to_ascii_lowercase().contains(".gif"))
        });
        let banner_thumb =
            single_uid.and_then(|uid| self.local_media(uid, "banner").map(|(_, img)| img));
        let status_pill: Option<(&'static str, u32, u32)> = match banner_status {
            Some(MediaHydration::Loading) => Some(("Downloading…", 0x5865f233, 0xb7beffff)),
            Some(MediaHydration::Failed { .. }) => Some(("Failed", 0xda373c33, 0xff9a9dff)),
            _ if already_applied && is_auto_synced => {
                Some(("Auto-Synced ✓", 0x24804638, 0x77e89bff))
            }
            _ if already_applied => Some(("Applied ✓", 0x24804638, 0x77e89bff)),
            _ => None,
        };
        let retry_uid = matches!(banner_status, Some(MediaHydration::Failed { .. }))
            .then_some(single_uid)
            .flatten();

        let mut item_chips: Vec<(String, bool)> = Vec::new();
        if let Some(item) = single {
            let badges = item.cosmetics.badge_chips(banner_animated);
            if badges.is_empty() {
                item_chips.push(("Reset / Default".to_owned(), false));
            } else {
                for b in badges {
                    item_chips.push((b.to_owned(), b == "GIF Banner"));
                }
            }
            item_chips.push((
                if item.editable {
                    "Editable".to_owned()
                } else {
                    "View-only".to_owned()
                },
                false,
            ));
        } else {
            let editable_count = payload.entries.iter().filter(|e| e.editable).count();
            item_chips.push((format!("{count} friends"), true));
            item_chips.push((format!("{editable_count}/{count} editable"), false));
        }

        let btn =
            |id: SharedString,
             label: &'static str,
             primary: bool,
             on_click: Box<dyn Fn(&mut Root, &mut Context<Root>) + 'static>| {
                div()
                    .id(id)
                    .flex_none()
                    .cursor_pointer()
                    .rounded(px(6.))
                    .px(px(10.))
                    .py(px(5.))
                    .bg(if primary {
                        rgba(0x5865f2ff).into()
                    } else {
                        color("--background-mod-normal")
                    })
                    .hover(|s| s.bg(rgba(0x5865f2cc)))
                    .text_size(px(12.))
                    .font_weight(FontWeight(600.))
                    .text_color(if primary {
                        rgba(0xffffffff).into()
                    } else {
                        color("--text-strong")
                    })
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)))
            };

        let mut actions = div().flex().flex_wrap().items_center().gap(px(6.));
        if let Some(uid) = retry_uid {
            actions = actions.child(btn(
                SharedString::from(format!("lc-retry-{msg_id}")),
                "Retry",
                false,
                Box::new(move |this, cx| {
                    this.retry_local_media(uid, "banner", cx);
                }),
            ));
        }
        actions = actions.child(btn(
            SharedString::from(format!("lc-apply-{msg_id}")),
            if already_applied {
                "Applied"
            } else {
                "Apply Look"
            },
            !already_applied,
            Box::new(move |this, cx| {
                let (applied, _) =
                    this.apply_shared_payload(payload_apply.clone(), Some(msg_id), cx);
                this.show_success_toast(
                    format!("Applied custom look for {applied} friend(s)!"),
                    cx,
                );
            }),
        ));

        if let Some((target_id, can_edit)) = single_target {
            actions = actions.child(btn(
                SharedString::from(format!("lc-edit-{msg_id}")),
                if can_edit { "Edit Look" } else { "Preview" },
                false,
                Box::new(move |this, cx| {
                    this.apply_shared_payload(payload_edit.clone(), Some(msg_id), cx);
                    this.open_decorations_for(target_id, None, cx);
                }),
            ));
        }

        if !raw_token.is_empty() {
            actions = actions.child(
                div()
                    .id(SharedString::from(format!("lc-toggle-code-{msg_id}")))
                    .flex_none()
                    .cursor_pointer()
                    .rounded(px(6.))
                    .px(px(8.))
                    .py(px(5.))
                    .bg(rgba(0x00000000))
                    .hover(|s| s.bg(color("--background-mod-normal")))
                    .text_size(px(11.))
                    .font_weight(FontWeight(600.))
                    .text_color(color("--text-muted"))
                    .child(if code_expanded {
                        "Hide Code"
                    } else {
                        "</> Show Code"
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.local.expanded_code_msgs.remove(&msg_id) {
                            this.local.expanded_code_msgs.insert(msg_id);
                        }
                        cx.notify();
                    })),
            );
        }

        let preview_snippet = if raw_token.chars().count() > 88 {
            let cut: String = raw_token.chars().take(88).collect();
            format!("{cut}…")
        } else {
            raw_token.clone()
        };
        let copy_token = raw_token.clone();

        Some(
            div()
                .id(SharedString::from(format!("lc-share-card-{msg_id}")))
                .mt(px(4.))
                .p(px(10.))
                .max_w(px(460.))
                .rounded(px(10.))
                .bg(color("--background-surface-higher"))
                .border_l_4()
                .border_color(rgba(0x5865f2ff))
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
                                .gap(px(8.))
                                .min_w_0()
                                .flex_1()
                                .child(render_avatar(author_avatar, author_initial))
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
                                                .child(primary_name),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(11.))
                                                .text_color(color("--text-muted"))
                                                .child(subtitle),
                                        ),
                                ),
                        )
                        .when_some(status_pill, |d, (label_txt, bg_hex, fg_hex)| {
                            d.child(
                                div()
                                    .flex_none()
                                    .px(px(7.))
                                    .py(px(2.))
                                    .rounded_full()
                                    .bg(rgba(bg_hex))
                                    .text_size(px(11.))
                                    .font_weight(FontWeight(650.))
                                    .text_color(rgba(fg_hex))
                                    .child(label_txt),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .when_some(banner_thumb, |d, img| {
                            d.child(
                                gpui::img(img)
                                    .flex_none()
                                    .w(px(58.))
                                    .h(px(26.))
                                    .rounded(px(5.))
                                    .object_fit(gpui::ObjectFit::Cover),
                            )
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_wrap()
                                .gap(px(4.))
                                .children(
                                    item_chips
                                        .into_iter()
                                        .map(|(lbl, accent)| render_chip(lbl, accent)),
                                ),
                        ),
                )
                .child(actions)
                .when(code_expanded && !raw_token.is_empty(), |card| {
                    card.child(
                        div()
                            .p(px(7.))
                            .rounded(px(6.))
                            .bg(color("--background-base-lower"))
                            .border_1()
                            .border_color(color("--border-subtle"))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(color("--text-muted"))
                                    .child(preview_snippet),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("lc-copy-{msg_id}")))
                                    .flex_none()
                                    .cursor_pointer()
                                    .rounded(px(5.))
                                    .px(px(8.))
                                    .py(px(3.))
                                    .bg(color("--background-mod-normal"))
                                    .hover(|s| s.bg(rgba(0x5865f2cc)))
                                    .text_size(px(11.))
                                    .font_weight(FontWeight(600.))
                                    .text_color(color("--text-strong"))
                                    .child("Copy")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_token.clone(),
                                        ));
                                        this.show_success_toast(
                                            "Share code copied!".to_owned(),
                                            cx,
                                        );
                                    })),
                            ),
                    )
                })
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::local_cosmetics::{decode_share, encode_share};
    use image::{ImageEncoder as _, RgbaImage};

    fn animated_gif_bytes() -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            encoder
                .set_repeat(image::codecs::gif::Repeat::Infinite)
                .unwrap();
            let frames = [0u8, 255u8].into_iter().map(|shade| {
                image::Frame::from_parts(
                    RgbaImage::from_pixel(2, 2, image::Rgba([shade, 32, 64, 255])),
                    0,
                    0,
                    image::Delay::from_numer_denom_ms(50, 1),
                )
            });
            encoder.encode_frames(frames).unwrap();
        }
        bytes
    }

    fn static_webp_bytes(shade: u8) -> Vec<u8> {
        let mut bytes = Vec::new();
        let img = RgbaImage::from_pixel(2, 2, image::Rgba([shade, 96, 128, 255]));
        image::codecs::webp::WebPEncoder::new_lossless(&mut bytes)
            .encode(img.as_raw(), 2, 2, image::ExtendedColorType::Rgba8)
            .unwrap();
        bytes
    }

    fn webp_bitstream_chunk(webp: &[u8]) -> Vec<u8> {
        let mut at = 12usize;
        while at + 8 <= webp.len() {
            let tag = &webp[at..at + 4];
            let len = u32::from_le_bytes([webp[at + 4], webp[at + 5], webp[at + 6], webp[at + 7]])
                as usize;
            let padded = len + (len & 1);
            let total = 8 + padded;
            if (tag == b"VP8L" || tag == b"VP8 ") && at + total <= webp.len() {
                return webp[at..at + total].to_vec();
            }
            at += total;
        }
        panic!("expected VP8/VP8L chunk in lossless webp");
    }

    fn append_riff_chunk(out: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]) {
        out.extend_from_slice(tag);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            out.push(0);
        }
    }

    fn animated_webp_bytes(extra_leading_chunk: usize) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(b"WEBP");
        // VP8X: animation flag (0x02) + alpha flag (0x10), 2x2 canvas (stored as width-1, height-1).
        append_riff_chunk(&mut body, b"VP8X", &[0x12, 0, 0, 0, 1, 0, 0, 1, 0, 0]);
        if extra_leading_chunk > 0 {
            let padding = vec![0x41u8; extra_leading_chunk];
            append_riff_chunk(&mut body, b"EXIF", &padding);
        }
        append_riff_chunk(&mut body, b"ANIM", &[0, 0, 0, 0, 0, 0]);
        for shade in [10u8, 220u8] {
            let frame_chunk = webp_bitstream_chunk(&static_webp_bytes(shade));
            let mut anmf = Vec::with_capacity(16 + frame_chunk.len());
            anmf.extend_from_slice(&[0, 0, 0]); // X
            anmf.extend_from_slice(&[0, 0, 0]); // Y
            anmf.extend_from_slice(&[1, 0, 0]); // width - 1 = 1
            anmf.extend_from_slice(&[1, 0, 0]); // height - 1 = 1
            anmf.extend_from_slice(&[50, 0, 0]); // 50 ms
            anmf.push(0x02); // do not blend
            anmf.extend_from_slice(&frame_chunk);
            append_riff_chunk(&mut body, b"ANMF", &anmf);
        }
        let mut riff = Vec::with_capacity(8 + body.len());
        riff.extend_from_slice(b"RIFF");
        riff.extend_from_slice(&(body.len() as u32).to_le_bytes());
        riff.extend_from_slice(&body);
        riff
    }

    fn static_png_bytes() -> Vec<u8> {
        let mut bytes = Vec::new();
        let img = RgbaImage::from_pixel(2, 2, image::Rgba([20, 40, 60, 255]));
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(img.as_raw(), 2, 2, image::ExtendedColorType::Rgba8)
            .unwrap();
        bytes
    }

    fn static_jpeg_bytes() -> Vec<u8> {
        let mut bytes = Vec::new();
        let img = image::RgbImage::from_pixel(2, 2, image::Rgb([20, 40, 60]));
        image::codecs::jpeg::JpegEncoder::new(&mut bytes)
            .write_image(img.as_raw(), 2, 2, image::ExtendedColorType::Rgb8)
            .unwrap();
        bytes
    }

    #[test]
    fn shared_user_animated_gif_webp_and_apng_banners_resolve_as_animated_while_static_stay_static()
    {
        let owner_id: Id = 1001;
        let shared_uid: Id = 2002;
        assert_ne!(shared_uid, owner_id);

        // Extensionless CDN URL without Discord's `a_` hash prefix must survive share encoding and
        // still be treated as valid shared banner artwork.
        let banner_url = "https://cdn.example.com/media/1234567890".to_owned();
        let shared_item = ShareItem {
            user_id: shared_uid,
            label: Some("Sender".into()),
            editable: false,
            updated_at: 1_750_000_000,
            banner_from_attachment: false,
            cosmetics: UserCosmetics {
                banner: Some(banner_url.clone()),
                ..UserCosmetics::default()
            },
        };
        let code = encode_share(&[shared_item]).unwrap();
        let decoded = decode_share(&code).unwrap();
        let recovered_url = decoded.entries[0].cosmetics.banner.as_deref().unwrap();
        assert_eq!(recovered_url, banner_url);
        assert!(is_safe_http_url(recovered_url));

        let key = local_media_key(shared_uid, "banner", recovered_url);
        assert!(key.starts_with(&format!("local-art:{shared_uid}:banner:")));

        let gif_bytes = animated_gif_bytes();
        assert!(assets::validate(&gif_bytes));
        assert!(assets::animated(&gif_bytes));
        let gif_image = image_from_hydrated_bytes(&key, gif_bytes);
        assert!(crate::ui::gif_tiles::animated(gif_image.bytes()));
        assert_eq!(
            crate::ui::gif_tiles::decoded_frame_count_for_test(&gif_image),
            Some(2)
        );
        let gif_playback = crate::ui::profile_art::local_banner_playback(
            &key,
            gif_image.bytes(),
            300.,
            105.,
            1.,
            false,
        )
        .expect("shared animated GIF banner must resolve to loop playback");
        assert_eq!(gif_playback.1, (300, 105));
        assert!(gif_playback.0.starts_with("local-banner-loop:"));
        assert!(
            crate::ui::profile_art::local_banner_playback(
                &key,
                gif_image.bytes(),
                300.,
                105.,
                1.,
                true
            )
            .is_none()
        );

        for extra_exif in [0usize, 5000usize] {
            let webp_bytes = animated_webp_bytes(extra_exif);
            assert!(assets::validate(&webp_bytes));
            assert!(assets::animated(&webp_bytes));
            let webp_image = image_from_hydrated_bytes(&key, webp_bytes);
            assert!(crate::ui::gif_tiles::animated(webp_image.bytes()));
            assert_eq!(
                crate::ui::gif_tiles::decoded_frame_count_for_test(&webp_image),
                Some(2)
            );
            assert!(
                crate::ui::profile_art::local_banner_playback(
                    &key,
                    webp_image.bytes(),
                    300.,
                    105.,
                    1.,
                    false
                )
                .is_some()
            );
        }

        let apng_bytes =
            include_bytes!("../../../tests/fixtures/profile_effect_layer.png").to_vec();
        assert!(assets::validate(&apng_bytes));
        assert!(assets::animated(&apng_bytes));
        let apng_image = image_from_hydrated_bytes(&key, apng_bytes);
        assert!(crate::ui::gif_tiles::animated(apng_image.bytes()));
        assert!(crate::ui::gif_tiles::decoded_frame_count_for_test(&apng_image).unwrap_or(0) > 1);
        assert!(
            crate::ui::profile_art::local_banner_playback(
                &key,
                apng_image.bytes(),
                300.,
                105.,
                1.,
                false
            )
            .is_some()
        );

        for static_bytes in [
            static_png_bytes(),
            static_jpeg_bytes(),
            static_webp_bytes(44),
        ] {
            assert!(assets::validate(&static_bytes));
            assert!(!assets::animated(&static_bytes));
            let static_image = image_from_hydrated_bytes(&key, static_bytes);
            assert!(!crate::ui::gif_tiles::animated(static_image.bytes()));
            assert!(
                crate::ui::profile_art::local_banner_playback(
                    &key,
                    static_image.bytes(),
                    300.,
                    105.,
                    1.,
                    false
                )
                .is_none()
            );
        }
    }

    #[test]
    fn prepare_local_banner_upload_validates_and_normalizes_extensions() {
        use std::io::Write as _;

        // HTTPS URLs do not produce an attachment upload.
        assert!(
            prepare_local_banner_upload("https://cdn.example.com/banner.gif")
                .unwrap()
                .is_none()
        );

        let dir = std::env::temp_dir().join(format!(
            "gravecord-banner-upload-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);

        // Animated GIF saved with `.image` extension should be normalized to `.gif`.
        let gif_path = dir.join("deadbeef.image");
        std::fs::write(&gif_path, animated_gif_bytes()).unwrap();
        let gif_url = assets::file_url(&gif_path).unwrap();
        let gif_up = prepare_local_banner_upload(&gif_url)
            .unwrap()
            .expect("GIF upload");
        assert_eq!(gif_up.name, "deadbeef.gif");
        assert_eq!(
            gif_up.description.as_deref(),
            Some("Gravecord shared banner")
        );

        // Static JPEG keeps `.jpg`.
        let jpg_path = dir.join("cat.jpg");
        std::fs::write(&jpg_path, static_jpeg_bytes()).unwrap();
        let jpg_url = assets::file_url(&jpg_path).unwrap();
        let jpg_up = prepare_local_banner_upload(&jpg_url)
            .unwrap()
            .expect("JPEG upload");
        assert_eq!(jpg_up.name, "cat.jpg");

        // Oversized (> 8 MiB) file returns a clear error.
        let big_path = dir.join("too-big.gif");
        {
            let mut f = std::fs::File::create(&big_path).unwrap();
            f.write_all(&vec![0u8; assets::LIMIT + 1]).unwrap();
        }
        let big_url = assets::file_url(&big_path).unwrap();
        assert!(prepare_local_banner_upload(&big_url).is_err());

        // Missing file returns an error.
        let missing_url = assets::file_url(&dir.join("missing.gif")).unwrap();
        assert!(prepare_local_banner_upload(&missing_url).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Validates and prepares a local `file://` banner for Discord attachment upload (<= 8 MiB).
/// Normalizes `.image` / extensionless files to a real image extension derived from magic bytes.
pub(super) fn prepare_local_banner_upload(raw_banner: &str) -> Result<Option<Upload>, String> {
    use std::io::Read as _;
    let trimmed = raw_banner.trim();
    if !trimmed
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("file:"))
    {
        return Ok(None);
    }
    let url = reqwest::Url::parse(trimmed)
        .map_err(|_| "Local banner file path is invalid.".to_owned())?;
    let path = url
        .to_file_path()
        .map_err(|()| "Local banner file path is invalid.".to_owned())?;
    if !path.is_file() {
        return Err("Local banner file could not be found on disk.".to_owned());
    }
    let meta =
        std::fs::metadata(&path).map_err(|_| "Local banner file could not be read.".to_owned())?;
    if meta.len() > assets::LIMIT as u64 {
        return Err("Local banner exceeds the 8 MiB Discord upload limit.".to_owned());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&path)
        .map_err(|_| "Local banner file could not be opened.".to_owned())?
        .take(assets::LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Local banner file could not be read.".to_owned())?;
    if bytes.len() > assets::LIMIT {
        return Err("Local banner exceeds the 8 MiB Discord upload limit.".to_owned());
    }
    if !assets::validate(&bytes) {
        return Err("Local banner is not a supported GIF, WebP, PNG, or JPEG image.".to_owned());
    }
    let fmt = image::guess_format(&bytes)
        .map_err(|_| "Local banner is not a supported GIF, WebP, PNG, or JPEG image.".to_owned())?;
    let canonical_ext = match fmt {
        image::ImageFormat::Gif => "gif",
        image::ImageFormat::WebP => "webp",
        image::ImageFormat::Png => "png",
        image::ImageFormat::Jpeg => "jpg",
        _ => {
            return Err(
                "Local banner is not a supported GIF, WebP, PNG, or JPEG image.".to_owned(),
            );
        }
    };
    let current_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let ext_matches = match fmt {
        image::ImageFormat::Gif => current_ext.as_deref() == Some("gif"),
        image::ImageFormat::WebP => current_ext.as_deref() == Some("webp"),
        image::ImageFormat::Png => matches!(current_ext.as_deref(), Some("png" | "apng")),
        image::ImageFormat::Jpeg => matches!(current_ext.as_deref(), Some("jpg" | "jpeg")),
        _ => false,
    };
    let name = if ext_matches {
        path.file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("banner.{canonical_ext}"))
    } else {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("banner");
        format!("{stem}.{canonical_ext}")
    };
    Ok(Some(Upload {
        path,
        name,
        description: Some("Gravecord shared banner".to_owned()),
        is_clip: false,
        clip: None,
    }))
}
