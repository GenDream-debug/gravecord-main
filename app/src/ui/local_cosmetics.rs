//! Self-only & opt-in shared cosmetics rendering data. Never modify gateway users or cached profile responses.
pub(super) mod assets;
pub(super) mod catalog;

use super::{Root, color, profile_editor::Kind, profile_frames, settings::Page};
use crate::{
    editor::Editor,
    net::Request,
    plugins::local_cosmetics::{
        SHARE_PREFIX, ShareItem, SharePayload, SharedCosmeticsStore, SharedEntry, UserCosmetics,
        allow_others_to_edit, auto_import_from_chat, encode_share, is_safe_http_url, now_unix_secs,
        parse_message_share, sharing_enabled, should_auto_import,
    },
};

pub(super) fn local_media_key(uid: Id, slot: &str, source: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    source.hash(&mut hash);
    format!("local-art:{uid}:{slot}:{}", hash.finish())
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

#[derive(Default)]
pub(super) struct State {
    pub owner: Option<Id>,
    pub data: UserCosmetics,
    pub shared: SharedCosmeticsStore,
    pub target: Option<Id>,
    sharing_on: bool,
    last_scanned_channel: Option<Id>,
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
    pub media_by_source: HashMap<String, String>,
    plates: HashMap<Id, Nameplate>,
    requested: HashSet<String>,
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
        self.local.shared.entries.get(&id).map(|e| &e.cosmetics)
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
            .or(user.nameplate.as_ref())
    }

    pub(super) fn local_media(&self, id: Id, slot: &str) -> Option<(String, Arc<gpui::Image>)> {
        self.local_cosmetics_for(id)?;
        let key = self.local.media.get(&(id, slot))?;
        Some((key.clone(), self.images.get(key)?.clone()))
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
                self.hydrate_all_local(cx);
                if sharing && auto_import_from_chat() {
                    self.local.last_scanned_channel = self.channel;
                    self.scan_channel_shared_cosmetics(cx);
                }
            }
            super::regions::invalidate_all(cx);
        } else if sharing != self.local.sharing_on {
            self.local.sharing_on = sharing;
            if !sharing {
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
        } else if sharing && auto_import_from_chat() && self.channel != self.local.last_scanned_channel {
            self.local.last_scanned_channel = self.channel;
            self.scan_channel_shared_cosmetics(cx);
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
                            asset: d.asset.clone(),
                            palette: None,
                        });
                    }
                }
                if let Some(p) = &member.user.nameplate {
                    catalog.add(Card {
                        kind: Kind::Nameplate,
                        sku: p.sku_id,
                        label: p.label.clone(),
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
            let _ = self.requests.send(Request::Fetch {
                key: format!("local-catalog:{id}:{key}"),
                route: route.to_owned(),
            });
        }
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
        if body["fetch_failed"] == true {
            self.local.status = "Some artwork could not be loaded. Reopen to retry.".to_owned();
            self.local.requested.remove(key);
            if key == "bare" {
                self.local.requested.remove("categories");
            }
        } else {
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
        data.save(id);
        self.local.data = data;
        self.local.status.clear();
        self.hydrate_all_local(cx);
        super::regions::invalidate_all(cx);
        cx.notify();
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

    fn active_cosmetics_pairs(&self) -> Vec<(Id, UserCosmetics)> {
        let Some(owner) = self.local.owner else {
            return Vec::new();
        };
        let mut out = vec![(owner, self.local.data.clone())];
        if self.local.sharing_on || sharing_enabled() {
            for (&uid, entry) in &self.local.shared.entries {
                if uid != owner {
                    out.push((uid, entry.cosmetics.clone()));
                }
            }
        }
        out
    }

    fn hydrate_equipment(&mut self) {
        let pairs = self.active_cosmetics_pairs();
        let mut pinned_effects = Vec::new();
        let mut missing_products = Vec::new();
        let mut frame_layers_to_request = Vec::new();

        for (_, c) in &pairs {
            if let Some(id) = c.profile_effect_sku {
                pinned_effects.push(id);
                if let Some(fx) = self.local.catalog.effects.get(&id) {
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
        let pairs = self.active_cosmetics_pairs();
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

        self.local.media.retain(|k, _| active_slots.contains(k));
        self.local.media_by_source.clear();

        for ((uid, slot), source) in desired_sources {
            let key = local_media_key(uid, slot, &source);
            self.local.media_by_source.insert(source.clone(), key.clone());
            self.local.media.insert((uid, slot), key.clone());
            if self.images.has_bytes(&key) {
                continue;
            }
            let owner = self.local.owner;
            let task = cx
                .background_executor()
                .spawn(async move { assets::read(&source) });
            cx.spawn(async move |this, cx| {
                let data = task.await;
                let _ = this.update(cx, |this, cx| {
                    if this.local.owner != owner
                        || this.local.media.get(&(uid, slot)) != Some(&key)
                    {
                        return;
                    }
                    if let Some(bytes) = data {
                        this.images
                            .insert(key.clone(), image_from_hydrated_bytes(&key, bytes));
                    } else if Some(uid) == owner {
                        this.local.status =
                            format!("Cannot load {slot}. Choose a valid image up to 8 MiB.");
                    }
                    super::regions::invalidate_all(cx);
                    cx.notify();
                });
            })
            .detach();
        }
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
        let card = self.local.catalog.get(kind, id);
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
        };
        let code = encode_share(&[item])?;
        Ok((code, stripped_local))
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
                self.local.data = item.cosmetics;
                self_changed = true;
                count += 1;
            } else {
                let label = item
                    .label
                    .or_else(|| self.stores.users.get(&item.user_id).map(|u| u.display_name().to_owned()));
                self.local.shared.entries.insert(
                    item.user_id,
                    SharedEntry {
                        user_id: item.user_id,
                        label,
                        editable: item.editable,
                        cosmetics: item.cosmetics,
                        updated_at: item.updated_at,
                        source_message_id,
                    },
                );
                shared_changed = true;
                count += 1;
            }
        }
        if self_changed {
            self.local.data.save(owner);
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

    pub(super) fn share_code_to_composer(&mut self, code: String, cx: &mut Context<Self>) {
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
            self.close_settings(cx);
            self.show_success_toast(
                "Share code placed in chat box — press Enter to send!".to_owned(),
                cx,
            );
            cx.notify();
        } else {
            cx.write_to_clipboard(ClipboardItem::new_string(code));
            self.show_success_toast(
                "No open channel — share code copied to clipboard!".to_owned(),
                cx,
            );
        }
    }

    pub(super) fn maybe_auto_import_shared_message(
        &mut self,
        message: &Message,
        cx: &mut Context<Self>,
    ) {
        if !auto_import_from_chat() || !message.content.contains(SHARE_PREFIX) {
            return;
        }
        let Some(owner) = self.local.owner else {
            return;
        };
        let Some(payload) = parse_message_share(&message.content) else {
            return;
        };
        let mut changed = false;
        for item in payload.entries {
            let existing = self.local.shared.entries.get(&item.user_id);
            if should_auto_import(owner, message.author.id, message.id, &item, existing) {
                let label = item
                    .label
                    .or_else(|| Some(message.author.display_name().to_owned()));
                self.local.shared.entries.insert(
                    item.user_id,
                    SharedEntry {
                        user_id: item.user_id,
                        label,
                        editable: item.editable,
                        cosmetics: item.cosmetics,
                        updated_at: item.updated_at,
                        source_message_id: Some(message.id),
                    },
                );
                changed = true;
            }
        }
        if changed {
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

    pub(super) fn scan_channel_shared_cosmetics_in(
        &mut self,
        channel: Id,
        cx: &mut Context<Self>,
    ) {
        if !auto_import_from_chat() {
            return;
        }
        let Some(owner) = self.local.owner else {
            return;
        };
        let Some(messages) = self.stores.messages.get(&channel) else {
            return;
        };
        let candidates: Vec<(Id, Id, String, String)> = messages
            .iter()
            .filter(|m| m.content.contains(SHARE_PREFIX))
            .map(|m| {
                (
                    m.id,
                    m.author.id,
                    m.author.display_name().to_owned(),
                    m.content.clone(),
                )
            })
            .collect();
        let mut changed = false;
        for (msg_id, author_id, author_name, content) in candidates {
            let Some(payload) = parse_message_share(&content) else {
                continue;
            };
            for item in payload.entries {
                let existing = self.local.shared.entries.get(&item.user_id);
                if should_auto_import(owner, author_id, msg_id, &item, existing) {
                    let label = item.label.or(Some(author_name.clone()));
                    self.local.shared.entries.insert(
                        item.user_id,
                        SharedEntry {
                            user_id: item.user_id,
                            label,
                            editable: item.editable,
                            cosmetics: item.cosmetics,
                            updated_at: item.updated_at,
                            source_message_id: Some(msg_id),
                        },
                    );
                    changed = true;
                }
            }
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
        if !message.content.contains(SHARE_PREFIX) || !sharing_enabled() {
            return None;
        }
        let payload = parse_message_share(&message.content)?;
        let owner = self.local.owner?;
        let count = payload.entries.len();
        let single = (count == 1).then(|| &payload.entries[0]);

        let title = if let Some(item) = single {
            let name = item
                .label
                .clone()
                .unwrap_or_else(|| self.local_user_label(item.user_id));
            format!("Shared Decorations — {name}")
        } else {
            format!("Shared Decoration Pack ({count} users)")
        };

        let mut tags = Vec::new();
        if let Some(item) = single {
            let summary = item.cosmetics.summary();
            if summary.is_empty() {
                tags.push("Empty / Reset".to_owned());
            } else {
                tags.push(summary.join(" · "));
            }
            tags.push(if item.editable {
                "Editable".to_owned()
            } else {
                "View-only".to_owned()
            });
        } else {
            let editable_count = payload.entries.iter().filter(|e| e.editable).count();
            tags.push(format!("{editable_count}/{count} editable"));
        }

        let already_applied = payload.entries.iter().all(|item| {
            if item.user_id == owner {
                self.local.data == item.cosmetics
            } else {
                self.local
                    .shared
                    .entries
                    .get(&item.user_id)
                    .is_some_and(|e| e.cosmetics == item.cosmetics && e.editable == item.editable)
            }
        });

        let msg_id = message.id;
        let payload_apply = payload.clone();
        let payload_edit = payload.clone();
        let single_target = single.map(|item| (item.user_id, item.editable || item.user_id == owner));
        let raw_token = crate::plugins::local_cosmetics::extract_share_token(&message.content)
            .unwrap_or_default()
            .to_owned();

        let btn = |id: SharedString,
                   label: &'static str,
                   primary: bool,
                   on_click: Box<dyn Fn(&mut Root, &mut Context<Root>) + 'static>| {
            div()
                .id(id)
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
        actions = actions.child(btn(
            SharedString::from(format!("lc-apply-{msg_id}")),
            if already_applied { "Applied" } else { "Apply" },
            !already_applied,
            Box::new(move |this, cx| {
                let (applied, _) =
                    this.apply_shared_payload(payload_apply.clone(), Some(msg_id), cx);
                this.show_success_toast(
                    format!("Applied shared decorations for {applied} user(s)."),
                    cx,
                );
            }),
        ));

        if let Some((target_id, can_edit)) = single_target {
            actions = actions.child(btn(
                SharedString::from(format!("lc-edit-{msg_id}")),
                if can_edit { "Apply & Edit" } else { "Preview" },
                false,
                Box::new(move |this, cx| {
                    this.apply_shared_payload(payload_edit.clone(), Some(msg_id), cx);
                    this.open_decorations_for(target_id, None, cx);
                }),
            ));
        }

        if !raw_token.is_empty() {
            actions = actions.child(btn(
                SharedString::from(format!("lc-copy-{msg_id}")),
                "Copy Code",
                false,
                Box::new(move |this, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(raw_token.clone()));
                    this.show_success_toast("Share code copied!".to_owned(), cx);
                }),
            ));
        }

        Some(
            div()
                .id(SharedString::from(format!("lc-share-card-{msg_id}")))
                .mt(px(4.))
                .p(px(10.))
                .max_w(px(460.))
                .rounded(px(8.))
                .bg(color("--background-surface-higher"))
                .border_l_4()
                .border_color(rgba(0x5865f2ff))
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_weight(FontWeight(600.))
                                .text_color(color("--text-strong"))
                                .child(title),
                        ),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(color("--text-muted"))
                        .child(tags.join(" · ")),
                )
                .child(actions)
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
            let len =
                u32::from_le_bytes([webp[at + 4], webp[at + 5], webp[at + 6], webp[at + 7]])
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
        let gif_playback =
            crate::ui::profile_art::local_banner_playback(&key, gif_image.bytes(), 300., 105., 1., false)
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

        let apng_bytes = include_bytes!("../../../tests/fixtures/profile_effect_layer.png").to_vec();
        assert!(assets::validate(&apng_bytes));
        assert!(assets::animated(&apng_bytes));
        let apng_image = image_from_hydrated_bytes(&key, apng_bytes);
        assert!(crate::ui::gif_tiles::animated(apng_image.bytes()));
        assert!(
            crate::ui::gif_tiles::decoded_frame_count_for_test(&apng_image).unwrap_or(0) > 1
        );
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

        for static_bytes in [static_png_bytes(), static_jpeg_bytes(), static_webp_bytes(44)] {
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
}
