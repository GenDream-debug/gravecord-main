//! Device-local overrides and opt-in shared decoration packs. Keep account data separate from plugin backups and Discord's profile JSON.
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use dc_state::{
    Id, Message, collectibles::AvatarDecoration, display_name_styles::DisplayNameStyles,
};
use flate2::{Compression, read::DeflateDecoder, write::DeflateEncoder};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read as _, Write as _},
};

pub(crate) const SHARE_PREFIX: &str = "gravecord-decor:v1:";
const MAX_SHARE_TOKEN_LEN: usize = 131_072;
const MAX_SHARE_JSON_LEN: usize = 256 * 1024;
const MAX_SHARE_ENTRIES: usize = 200;
const MAX_URL_LEN: usize = 2048;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct UserCosmetics {
    pub avatar_decoration: Option<AvatarDecoration>,
    pub nameplate_picture: Option<String>,
    pub nameplate_palette: Option<String>,
    pub profile_effect_sku: Option<Id>,
    pub profile_frame_sku: Option<Id>,
    pub banner: Option<String>,
    pub custom_avatar: Option<String>,
    pub theme_colors: Option<[u32; 2]>,
    pub name_style: Option<DisplayNameStyles>,
}

pub(crate) fn is_safe_http_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_LEN {
        return false;
    }
    let Ok(parsed) = reqwest::Url::parse(trimmed) else {
        return false;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some()
}

fn is_safe_asset_hash(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 128
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn starts_with_file_scheme(trimmed: &str) -> bool {
    trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"))
}

fn sanitize_http_field(opt: Option<String>, stripped_local: &mut bool) -> Option<String> {
    let raw = opt?;
    let trimmed = raw.trim();
    if starts_with_file_scheme(trimmed) {
        *stripped_local = true;
        return None;
    }
    is_safe_http_url(trimmed).then(|| trimmed.to_owned())
}

fn sanitize_nameplate_picture(opt: Option<String>, stripped_local: &mut bool) -> Option<String> {
    let raw = opt?;
    let trimmed = raw.trim();
    if starts_with_file_scheme(trimmed) {
        *stripped_local = true;
        return None;
    }
    if !trimmed.is_empty()
        && trimmed.len() <= 32
        && trimmed.bytes().all(|b| b.is_ascii_digit())
        && trimmed.parse::<u64>().is_ok_and(|n| n > 0)
    {
        return Some(trimmed.to_owned());
    }
    is_safe_http_url(trimmed).then(|| trimmed.to_owned())
}

fn sanitize_decoration(
    opt: Option<AvatarDecoration>,
    stripped_local: &mut bool,
) -> Option<AvatarDecoration> {
    let mut deco = opt?;
    deco.expires_at = None;
    deco.asset = deco.asset.and_then(|asset| {
        let trimmed = asset.trim();
        if starts_with_file_scheme(trimmed) {
            *stripped_local = true;
            return None;
        }
        if trimmed.contains("://") {
            is_safe_http_url(trimmed).then(|| trimmed.to_owned())
        } else {
            is_safe_asset_hash(trimmed).then(|| trimmed.to_owned())
        }
    });
    if deco.sku_id == 0 && deco.asset.is_none() {
        None
    } else {
        Some(deco)
    }
}

fn truncate_str(raw: String, max_chars: usize) -> String {
    raw.trim().chars().take(max_chars).collect()
}

impl UserCosmetics {
    fn key(id: Id) -> String {
        format!("local_self:{id}")
    }

    pub fn load(id: Id) -> Self {
        crate::storage::get(&Self::key(id))
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, id: Id) {
        if self == &Self::default() {
            crate::storage::remove(&Self::key(id));
        } else if let Ok(value) = serde_json::to_value(self) {
            crate::storage::set(&Self::key(id), value);
        }
    }

    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    pub fn summary(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.avatar_decoration.is_some() {
            out.push("Avatar Deco");
        }
        if self.nameplate_picture.is_some() {
            out.push("Nameplate");
        }
        if self.profile_effect_sku.is_some() {
            out.push("Effect");
        }
        if self.profile_frame_sku.is_some() {
            out.push("Frame");
        }
        if self.banner.is_some() {
            out.push("Banner");
        }
        if self.custom_avatar.is_some() {
            out.push("Avatar");
        }
        if self.theme_colors.is_some() {
            out.push("Theme");
        }
        if self.name_style.is_some() {
            out.push("Name Style");
        }
        out
    }

    /// Friendly pill badges for UI cards (distinguishes GIF/animated banners when known).
    pub fn badge_chips(&self, banner_animated: bool) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.banner.is_some() {
            out.push(if banner_animated {
                "GIF Banner"
            } else {
                "Banner"
            });
        }
        if self.avatar_decoration.is_some() {
            out.push("Avatar Deco");
        }
        if self.nameplate_picture.is_some() {
            out.push("Nameplate");
        }
        if self.profile_effect_sku.is_some() {
            out.push("Effect");
        }
        if self.profile_frame_sku.is_some() {
            out.push("Frame");
        }
        if self.custom_avatar.is_some() {
            out.push("Avatar");
        }
        if self.theme_colors.is_some() {
            out.push("Theme");
        }
        if self.name_style.is_some() {
            out.push("Name Style");
        }
        out
    }

    /// Clones cosmetics into a portable form for sharing, stripping local `file://` or invalid URLs.
    pub fn sanitized_for_share(&self) -> (Self, bool) {
        let mut stripped_local = false;
        let out = Self {
            avatar_decoration: sanitize_decoration(
                self.avatar_decoration.clone(),
                &mut stripped_local,
            ),
            nameplate_picture: sanitize_nameplate_picture(
                self.nameplate_picture.clone(),
                &mut stripped_local,
            ),
            nameplate_palette: self
                .nameplate_palette
                .as_ref()
                .map(|p| truncate_str(p.clone(), 64))
                .filter(|p| !p.is_empty()),
            profile_effect_sku: self.profile_effect_sku.filter(|&id| id > 0),
            profile_frame_sku: self.profile_frame_sku.filter(|&id| id > 0),
            banner: sanitize_http_field(self.banner.clone(), &mut stripped_local),
            custom_avatar: sanitize_http_field(self.custom_avatar.clone(), &mut stripped_local),
            theme_colors: self
                .theme_colors
                .map(|[a, b]| [a & 0x00ff_ffff, b & 0x00ff_ffff]),
            name_style: self.name_style.as_ref().map(|style| DisplayNameStyles {
                font_id: style.font_id,
                effect_id: style.effect_id,
                colors: style
                    .colors
                    .iter()
                    .take(8)
                    .map(|c| c & 0x00ff_ffff)
                    .collect(),
            }),
        };
        (out, stripped_local)
    }

    /// Strictly validates cosmetics received from a shared payload (`file://` and unsafe URLs are dropped).
    pub fn sanitized_from_share(self) -> Self {
        let (clean, _) = self.sanitized_for_share();
        clean
    }
}

pub(crate) fn sharing_enabled() -> bool {
    if !crate::plugin_on!("LocalCosmetics") {
        return false;
    }
    crate::plugins::with(|state| {
        state.value("LocalCosmetics", "shareDecorations") == serde_json::Value::Bool(true)
    })
}

pub(crate) fn allow_others_to_edit() -> bool {
    if !crate::plugin_on!("LocalCosmetics") {
        return false;
    }
    crate::plugins::with(|state| {
        state.value("LocalCosmetics", "allowOthersToEdit") != serde_json::Value::Bool(false)
    })
}

pub(crate) fn auto_import_from_chat() -> bool {
    if !sharing_enabled() {
        return false;
    }
    crate::plugins::with(|state| {
        state.value("LocalCosmetics", "autoImportFromChat") != serde_json::Value::Bool(false)
    })
}

pub(crate) fn set_setting(key: &str, value: bool) {
    crate::plugins::update(|state| {
        state.set_value("LocalCosmetics", key, &serde_json::Value::Bool(value));
    });
}

pub(crate) fn now_unix_secs() -> u64 {
    chrono::Utc::now().timestamp().max(0) as u64
}

fn serialize_id<S: Serializer>(id: &Id, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&id.to_string())
}

fn deserialize_id<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Id, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    match value {
        serde_json::Value::Number(num) => num
            .as_u64()
            .ok_or_else(|| serde::de::Error::custom("invalid numeric user id")),
        serde_json::Value::String(text) => text
            .trim()
            .parse::<u64>()
            .map_err(|_| serde::de::Error::custom("invalid string user id")),
        _ => Err(serde::de::Error::custom(
            "expected string or integer user id",
        )),
    }
}

fn default_true() -> bool {
    true
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct SharedEntry {
    pub user_id: Id,
    pub label: Option<String>,
    #[serde(default = "default_true")]
    pub editable: bool,
    pub cosmetics: UserCosmetics,
    pub updated_at: u64,
    pub source_message_id: Option<Id>,
    pub source_guild_id: Option<Id>,
    pub source_channel_id: Option<Id>,
    pub banner_source_channel_id: Option<Id>,
    pub banner_source_message_id: Option<Id>,
    pub muted: bool,
}

impl Default for SharedEntry {
    fn default() -> Self {
        Self {
            user_id: 0,
            label: None,
            editable: true,
            cosmetics: UserCosmetics::default(),
            updated_at: 0,
            source_message_id: None,
            source_guild_id: None,
            source_channel_id: None,
            banner_source_channel_id: None,
            banner_source_message_id: None,
            muted: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct SyncChannelConfig {
    #[serde(serialize_with = "serialize_id", deserialize_with = "deserialize_id")]
    pub channel_id: Id,
    pub pinned: bool,
    pub last_seen_message_id: Option<Id>,
    pub last_synced_ms: u64,
    pub my_last_post_id: Option<Id>,
    pub my_last_post_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct SyncRegistry {
    pub guilds: BTreeMap<Id, Vec<SyncChannelConfig>>,
}

impl SyncRegistry {
    fn key(owner: Id) -> String {
        format!("local_sync_channels:{owner}")
    }

    pub fn load(owner: Id) -> Self {
        let Some(raw) = crate::storage::get(&Self::key(owner)) else {
            return Self::default();
        };
        serde_json::from_value(raw).unwrap_or_default()
    }

    pub fn save(&self, owner: Id) {
        if self.guilds.is_empty() {
            crate::storage::remove(&Self::key(owner));
        } else if let Ok(val) = serde_json::to_value(self) {
            crate::storage::set(&Self::key(owner), val);
        }
    }

    pub fn register(&mut self, guild_id: Id, channel_id: Id, pinned: bool) -> bool {
        if guild_id == 0 || channel_id == 0 {
            return false;
        }
        let list = self.guilds.entry(guild_id).or_default();
        if let Some(existing) = list.iter_mut().find(|c| c.channel_id == channel_id) {
            if pinned && !existing.pinned {
                existing.pinned = true;
                return true;
            }
            return false;
        }
        list.push(SyncChannelConfig {
            channel_id,
            pinned,
            ..Default::default()
        });
        true
    }

    pub fn unregister(&mut self, guild_id: Id, channel_id: Id) -> bool {
        let Some(list) = self.guilds.get_mut(&guild_id) else {
            return false;
        };
        let before = list.len();
        list.retain(|c| c.channel_id != channel_id);
        let changed = list.len() != before;
        if list.is_empty() {
            self.guilds.remove(&guild_id);
        }
        changed
    }

    pub fn is_registered(&self, guild_id: Id, channel_id: Id) -> bool {
        self.guilds
            .get(&guild_id)
            .is_some_and(|list| list.iter().any(|c| c.channel_id == channel_id))
    }

    pub fn guild_of_channel(&self, channel_id: Id) -> Option<Id> {
        self.guilds.iter().find_map(|(&gid, list)| {
            list.iter()
                .any(|c| c.channel_id == channel_id)
                .then_some(gid)
        })
    }

    pub fn channels_for_guild(&self, guild_id: Id) -> &[SyncChannelConfig] {
        self.guilds.get(&guild_id).map_or(&[], Vec::as_slice)
    }

    /// Returns the preferred sync channel for a server (pinned first, otherwise most recently active).
    pub fn primary_channel_for_guild(&self, guild_id: Id) -> Option<&SyncChannelConfig> {
        let list = self.guilds.get(&guild_id)?;
        list.iter().find(|c| c.pinned).or_else(|| list.first())
    }

    /// Sets a single primary pinned sync channel for a server, preserving metadata if already registered.
    pub fn set_primary_channel(&mut self, guild_id: Id, channel_id: Id) -> bool {
        if guild_id == 0 || channel_id == 0 {
            return false;
        }
        let list = self.guilds.entry(guild_id).or_default();
        let mut changed = false;
        let mut found = false;
        for cfg in list.iter_mut() {
            if cfg.channel_id == channel_id {
                found = true;
                if !cfg.pinned {
                    cfg.pinned = true;
                    changed = true;
                }
            } else if cfg.pinned {
                cfg.pinned = false;
                changed = true;
            }
        }
        if !found {
            list.insert(
                0,
                SyncChannelConfig {
                    channel_id,
                    pinned: true,
                    ..Default::default()
                },
            );
            changed = true;
        } else {
            list.sort_by_key(|c| !c.pinned);
        }
        changed
    }

    pub fn all_channels(&self) -> Vec<(Id, SyncChannelConfig)> {
        let mut out = Vec::new();
        for (&gid, list) in &self.guilds {
            for cfg in list {
                out.push((gid, cfg.clone()));
            }
        }
        out
    }

    pub fn record_watermark(
        &mut self,
        guild_id: Id,
        channel_id: Id,
        last_msg_id: Option<Id>,
        now_ms: u64,
    ) {
        if let Some(list) = self.guilds.get_mut(&guild_id)
            && let Some(cfg) = list.iter_mut().find(|c| c.channel_id == channel_id)
        {
            if let Some(msg_id) = last_msg_id {
                cfg.last_seen_message_id = Some(
                    cfg.last_seen_message_id
                        .map_or(msg_id, |prev| prev.max(msg_id)),
                );
            }
            cfg.last_synced_ms = now_ms;
        }
    }

    pub fn record_my_post(&mut self, guild_id: Id, channel_id: Id, msg_id: Id, now_ms: u64) {
        let list = self.guilds.entry(guild_id).or_default();
        if let Some(cfg) = list.iter_mut().find(|c| c.channel_id == channel_id) {
            if cfg.my_last_post_id.is_none_or(|prev| msg_id >= prev) {
                cfg.my_last_post_id = Some(msg_id);
                cfg.my_last_post_ms = now_ms;
            }
        } else {
            list.push(SyncChannelConfig {
                channel_id,
                pinned: false,
                last_seen_message_id: Some(msg_id),
                last_synced_ms: now_ms,
                my_last_post_id: Some(msg_id),
                my_last_post_ms: now_ms,
            });
        }
    }

    pub fn clear_deleted_post(&mut self, channel_id: Id, msg_id: Id) -> bool {
        let mut changed = false;
        for list in self.guilds.values_mut() {
            for cfg in list.iter_mut() {
                if cfg.channel_id == channel_id && cfg.my_last_post_id == Some(msg_id) {
                    cfg.my_last_post_id = None;
                    changed = true;
                }
            }
        }
        changed
    }
}

/// Optional automatic outfit equip rules (Focus Mode and/or playing a specific game).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct OutfitTriggerRule {
    pub on_focus_mode: bool,
    pub on_game_name: Option<String>,
}

impl OutfitTriggerRule {
    pub fn matches_game(&self, running_games: &[String]) -> bool {
        let Some(ref target) = self.on_game_name else {
            return false;
        };
        let needle = target.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return false;
        }
        running_games
            .iter()
            .any(|g| g.to_ascii_lowercase().contains(&needle))
    }

    pub fn is_empty(&self) -> bool {
        !self.on_focus_mode
            && self
                .on_game_name
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
    }
}

/// Stateful controller that switches to a rule-matched outfit and cleanly restores the
/// user's previous outfit when all triggers end.
#[derive(Clone, Debug, Default)]
pub(crate) struct AutoOutfitController {
    previous: Option<UserCosmetics>,
    active_preset_id: Option<String>,
}

impl AutoOutfitController {
    /// Evaluates active triggers against saved presets (Focus Mode has priority over Game match).
    /// Returns `Some(new_cosmetics)` only when the equipped look should change.
    pub fn evaluate(
        &mut self,
        current: &UserCosmetics,
        presets: &[CosmeticPreset],
        focus_mode: bool,
        running_games: &[String],
    ) -> Option<UserCosmetics> {
        let matched = if focus_mode {
            presets.iter().find(|p| p.auto_rule.on_focus_mode)
        } else {
            None
        }
        .or_else(|| {
            presets
                .iter()
                .find(|p| p.auto_rule.matches_game(running_games))
        });

        match matched {
            Some(preset) => {
                if self.active_preset_id.as_deref() == Some(preset.id.as_str()) {
                    return None;
                }
                if self.previous.is_none() {
                    self.previous = Some(current.clone());
                }
                self.active_preset_id = Some(preset.id.clone());
                (current != &preset.cosmetics).then(|| preset.cosmetics.clone())
            }
            None => {
                self.active_preset_id = None;
                let restore = self.previous.take()?;
                (current != &restore).then_some(restore)
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct CosmeticPreset {
    pub id: String,
    pub name: String,
    pub cosmetics: UserCosmetics,
    pub updated_at: u64,
    #[serde(default)]
    pub auto_rule: OutfitTriggerRule,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct PersonalQolStore {
    pub presets: Vec<CosmeticPreset>,
    pub favorites: BTreeSet<String>,
    pub recents: Vec<String>,
    pub auto_publish_presets: bool,
    #[serde(default = "default_true")]
    pub auto_sync: bool,
}

impl Default for PersonalQolStore {
    fn default() -> Self {
        Self {
            presets: Vec::new(),
            favorites: BTreeSet::new(),
            recents: Vec::new(),
            auto_publish_presets: false,
            auto_sync: true,
        }
    }
}

impl PersonalQolStore {
    fn key(owner: Id) -> String {
        format!("local_qol:{owner}")
    }

    pub fn load(owner: Id) -> Self {
        let Some(raw) = crate::storage::get(&Self::key(owner)) else {
            return Self::default();
        };
        serde_json::from_value(raw).unwrap_or_default()
    }

    pub fn save(&self, owner: Id) {
        if self.presets.is_empty()
            && self.favorites.is_empty()
            && self.recents.is_empty()
            && self.auto_sync
            && !self.auto_publish_presets
        {
            crate::storage::remove(&Self::key(owner));
        } else if let Ok(val) = serde_json::to_value(self) {
            crate::storage::set(&Self::key(owner), val);
        }
    }

    pub fn item_key(kind_id: i64, sku: Id) -> String {
        format!("{kind_id}:{sku}")
    }

    pub fn is_favorite(&self, kind_id: i64, sku: Id) -> bool {
        let mut buf = [0u8; 48];
        let mut cursor = std::io::Cursor::new(&mut buf[..]);
        if write!(cursor, "{kind_id}:{sku}").is_ok() {
            let len = cursor.position() as usize;
            if let Ok(key) = std::str::from_utf8(&buf[..len]) {
                return self.favorites.contains(key);
            }
        }
        self.favorites.contains(&Self::item_key(kind_id, sku))
    }

    pub fn toggle_favorite(&mut self, kind_id: i64, sku: Id) -> bool {
        let k = Self::item_key(kind_id, sku);
        if !self.favorites.remove(&k) {
            self.favorites.insert(k);
            true
        } else {
            false
        }
    }

    pub fn push_recent(&mut self, kind_id: i64, sku: Id) {
        let k = Self::item_key(kind_id, sku);
        self.recents.retain(|x| x != &k);
        self.recents.insert(0, k);
        self.recents.truncate(16);
    }

    pub fn save_preset(
        &mut self,
        id: String,
        name: &str,
        cosmetics: UserCosmetics,
        updated_at: u64,
    ) -> Option<CosmeticPreset> {
        let trimmed = truncate_str(name.to_owned(), 48);
        if trimmed.is_empty() {
            return None;
        }
        let preset = CosmeticPreset {
            id,
            name: trimmed,
            cosmetics,
            updated_at,
            auto_rule: Default::default(),
        };
        self.presets.push(preset.clone());
        Some(preset)
    }

    pub fn update_preset(
        &mut self,
        preset_id: &str,
        cosmetics: UserCosmetics,
        updated_at: u64,
    ) -> bool {
        if let Some(p) = self.presets.iter_mut().find(|p| p.id == preset_id) {
            p.cosmetics = cosmetics;
            p.updated_at = updated_at;
            true
        } else {
            false
        }
    }

    pub fn rename_preset(&mut self, preset_id: &str, new_name: &str, updated_at: u64) -> bool {
        let trimmed = truncate_str(new_name.to_owned(), 48);
        if trimmed.is_empty() {
            return false;
        }
        if let Some(p) = self.presets.iter_mut().find(|p| p.id == preset_id) {
            p.name = trimmed;
            p.updated_at = updated_at;
            true
        } else {
            false
        }
    }

    pub fn delete_preset(&mut self, preset_id: &str) -> bool {
        let before = self.presets.len();
        self.presets.retain(|p| p.id != preset_id);
        self.presets.len() != before
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SharedCosmeticsStore {
    pub entries: BTreeMap<Id, SharedEntry>,
}

impl SharedCosmeticsStore {
    fn key(owner: Id) -> String {
        format!("local_shared:{owner}")
    }

    pub fn load(owner: Id) -> Self {
        let Some(raw) = crate::storage::get(&Self::key(owner)) else {
            return Self::default();
        };
        let list: Vec<SharedEntry> = if raw.is_array() {
            serde_json::from_value(raw).unwrap_or_default()
        } else if let Some(obj) = raw.as_object() {
            obj.values()
                .filter_map(|v| serde_json::from_value(v.clone()).ok())
                .collect()
        } else {
            Vec::new()
        };
        let mut entries = BTreeMap::new();
        for mut entry in list {
            if entry.user_id == 0 || entry.user_id == owner {
                continue;
            }
            entry.cosmetics = entry.cosmetics.sanitized_from_share();
            entry.label = entry
                .label
                .map(|l| truncate_str(l, 64))
                .filter(|l| !l.is_empty());
            entries.insert(entry.user_id, entry);
        }
        Self { entries }
    }

    pub fn save(&self, owner: Id) {
        if self.entries.is_empty() {
            crate::storage::remove(&Self::key(owner));
        } else {
            let list: Vec<&SharedEntry> = self.entries.values().collect();
            if let Ok(value) = serde_json::to_value(list) {
                crate::storage::set(&Self::key(owner), value);
            }
        }
    }

    pub fn toggle_muted(&mut self, user_id: Id) -> Option<bool> {
        let entry = self.entries.get_mut(&user_id)?;
        entry.muted = !entry.muted;
        Some(entry.muted)
    }

    pub fn set_muted(&mut self, user_id: Id, muted: bool) -> bool {
        if let Some(entry) = self.entries.get_mut(&user_id)
            && entry.muted != muted
        {
            entry.muted = muted;
            true
        } else {
            false
        }
    }

    pub fn visible_count(&self) -> usize {
        self.entries.values().filter(|e| !e.muted).count()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ShareItem {
    #[serde(serialize_with = "serialize_id", deserialize_with = "deserialize_id")]
    pub user_id: Id,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default = "default_true")]
    pub editable: bool,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub cosmetics: UserCosmetics,
    #[serde(default, skip_serializing_if = "is_false")]
    pub banner_from_attachment: bool,
}

/// Extracts the first image/GIF/WebP/APNG attachment URL from a Discord message carrying a decoration share.
pub(crate) fn resolve_message_banner_attachment(message: &Message) -> Option<String> {
    resolve_art_attachment(message, false)
}

pub(crate) fn resolve_art_attachment(message: &Message, avatar: bool) -> Option<String> {
    const MAX_BANNER_ATT_BYTES: u64 = 12 * 1024 * 1024;
    for att in &message.attachments {
        if (att.description.as_deref() == Some("Gravecord shared avatar")) != avatar {
            continue;
        }
        if att.size > MAX_BANNER_ATT_BYTES {
            continue;
        }
        let ct_ok = att
            .content_type
            .as_deref()
            .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("image/"));
        let lower_name = att.filename.to_ascii_lowercase();
        let ext_ok = lower_name.ends_with(".gif")
            || lower_name.ends_with(".webp")
            || lower_name.ends_with(".png")
            || lower_name.ends_with(".jpg")
            || lower_name.ends_with(".jpeg")
            || lower_name.ends_with(".apng");
        let desc_ok = att.description.as_deref() == Some("Gravecord shared banner");
        if ct_ok || ext_ok || desc_ok {
            let url = if !att.url.is_empty() {
                &att.url
            } else {
                &att.proxy_url
            };
            if is_safe_http_url(url) {
                return Some(url.clone());
            }
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SharePayload {
    pub v: u8,
    pub entries: Vec<ShareItem>,
}

pub(crate) fn encode_share(items: &[ShareItem]) -> Result<String, &'static str> {
    if items.is_empty() {
        return Err("Nothing to share.");
    }
    if items.len() > MAX_SHARE_ENTRIES {
        return Err("Too many users in a single share pack.");
    }
    let clean_items: Vec<ShareItem> = items
        .iter()
        .filter(|item| item.user_id > 0)
        .map(|item| {
            let (cosmetics, _) = item.cosmetics.sanitized_for_share();
            ShareItem {
                user_id: item.user_id,
                label: item
                    .label
                    .as_ref()
                    .map(|l| truncate_str(l.clone(), 64))
                    .filter(|l| !l.is_empty()),
                editable: item.editable,
                updated_at: item.updated_at,
                cosmetics,
                banner_from_attachment: item.banner_from_attachment,
            }
        })
        .collect();
    if clean_items.is_empty() {
        return Err("No valid user entries to share.");
    }
    let payload = SharePayload {
        v: 1,
        entries: clean_items,
    };
    let json = serde_json::to_vec(&payload).map_err(|_| "Failed to serialize share data.")?;
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
    encoder
        .write_all(&json)
        .map_err(|_| "Failed to compress share data.")?;
    let compressed = encoder
        .finish()
        .map_err(|_| "Failed to finish share compression.")?;
    let token = format!("{SHARE_PREFIX}{}", URL_SAFE_NO_PAD.encode(compressed));
    if token.len() > MAX_SHARE_TOKEN_LEN {
        return Err("Share code exceeds the maximum allowed size.");
    }
    Ok(token)
}

pub(crate) fn extract_share_token(text: &str) -> Option<&str> {
    let start = text.find(SHARE_PREFIX)?;
    let rest = &text[start..];
    let body = &rest[SHARE_PREFIX.len()..];
    let len = body
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        .take(MAX_SHARE_TOKEN_LEN + 1)
        .count();
    if len == 0 || SHARE_PREFIX.len() + len > MAX_SHARE_TOKEN_LEN {
        return None;
    }
    Some(&rest[..SHARE_PREFIX.len() + len])
}

fn validate_payload(payload: SharePayload) -> Option<SharePayload> {
    if payload.v != 1 || payload.entries.is_empty() || payload.entries.len() > MAX_SHARE_ENTRIES {
        return None;
    }
    let mut by_user = BTreeMap::new();
    for item in payload.entries {
        if item.user_id == 0 {
            continue;
        }
        let clean = ShareItem {
            user_id: item.user_id,
            label: item
                .label
                .map(|l| truncate_str(l, 64))
                .filter(|l| !l.is_empty()),
            editable: item.editable,
            updated_at: item.updated_at,
            cosmetics: item.cosmetics.sanitized_from_share(),
            banner_from_attachment: item.banner_from_attachment,
        };
        by_user.insert(clean.user_id, clean);
    }
    if by_user.is_empty() {
        return None;
    }
    Some(SharePayload {
        v: 1,
        entries: by_user.into_values().collect(),
    })
}

pub(crate) fn decode_share(input: &str) -> Option<SharePayload> {
    if let Some(token) = extract_share_token(input) {
        let encoded = &token[SHARE_PREFIX.len()..];
        let compressed = URL_SAFE_NO_PAD.decode(encoded).ok()?;
        let mut decoder =
            DeflateDecoder::new(compressed.as_slice()).take(MAX_SHARE_JSON_LEN as u64 + 1);
        let mut json = Vec::new();
        decoder.read_to_end(&mut json).ok()?;
        if json.len() > MAX_SHARE_JSON_LEN {
            return None;
        }
        let payload: SharePayload = serde_json::from_slice(&json).ok()?;
        return validate_payload(payload);
    }
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SHARE_JSON_LEN || !trimmed.starts_with('{') {
        return None;
    }
    if let Ok(payload) = serde_json::from_str::<SharePayload>(trimmed) {
        return validate_payload(payload);
    }
    if let Ok(item) = serde_json::from_str::<ShareItem>(trimmed) {
        return validate_payload(SharePayload {
            v: 1,
            entries: vec![item],
        });
    }
    None
}

pub(crate) fn parse_message_share(content: &str) -> Option<SharePayload> {
    if !content.contains(SHARE_PREFIX) {
        return None;
    }
    decode_share(content)
}

pub(crate) fn should_auto_import(
    owner: Id,
    author_id: Id,
    message_id: Id,
    item: &ShareItem,
    existing: Option<&SharedEntry>,
) -> bool {
    if item.user_id != author_id || item.user_id == owner || item.user_id == 0 {
        return false;
    }
    if let Some(prev) = existing {
        if let Some(prev_msg) = prev.source_message_id {
            if message_id < prev_msg {
                return false;
            }
            if message_id == prev_msg {
                return item.updated_at > prev.updated_at;
            }
        }
        if item.updated_at < prev.updated_at {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outfit_roundtrip_and_legacy_defaults() {
        let legacy: CosmeticPreset =
            serde_json::from_str(r#"{"cosmetics":{"profile_frame_sku":12}}"#).unwrap();
        assert_eq!(legacy.cosmetics.profile_frame_sku, Some(12));
        assert_eq!(legacy.cosmetics.theme_colors, None);
        assert_eq!(legacy.cosmetics.name_style, None);
        let mut store = PersonalQolStore::default();
        let mut look = UserCosmetics {
            avatar_decoration: Some(AvatarDecoration {
                sku_id: 42,
                asset: Some("asset".into()),
                expires_at: None,
            }),
            nameplate_picture: Some("777".into()),
            nameplate_palette: Some("sky".into()),
            profile_effect_sku: Some(3),
            profile_frame_sku: Some(4),
            banner: Some("banner.gif".into()),
            custom_avatar: Some("avatar.webp".into()),
            theme_colors: Some([1, 2]),
            name_style: Some(DisplayNameStyles {
                font_id: 8,
                effect_id: 3,
                colors: vec![123],
            }),
        };
        assert_eq!(
            store
                .save_preset("p".into(), "Cozy", look.clone(), 1)
                .unwrap()
                .cosmetics,
            look
        );
        look.theme_colors = Some([3, 4]);
        look.name_style.as_mut().unwrap().colors = vec![456];
        assert!(store.update_preset("p", look.clone(), 2));
        let loaded: PersonalQolStore =
            serde_json::from_slice(&serde_json::to_vec(&store).unwrap()).unwrap();
        assert_eq!(loaded.presets[0].cosmetics, look);
    }

    #[test]
    fn local_cosmetics_legacy_defaults_and_account_isolation() {
        let c: UserCosmetics =
            serde_json::from_str(r#"{"theme_colors":[1,2],"profile_frame_sku":30}"#).unwrap();
        assert_eq!(c.profile_effect_sku, None);
        assert_ne!(UserCosmetics::key(2), UserCosmetics::key(3));
        assert_ne!(SharedCosmeticsStore::key(2), SharedCosmeticsStore::key(3));
        assert_eq!(
            serde_json::from_value::<UserCosmetics>(serde_json::to_value(&c).unwrap()).unwrap(),
            c
        );
    }

    #[test]
    fn share_codec_round_trips_and_sanitizes_urls() {
        let item = ShareItem {
            user_id: 123_456_789_012_345_678,
            label: Some("Alice".into()),
            editable: true,
            updated_at: 1_700_000_000,
            banner_from_attachment: false,
            cosmetics: UserCosmetics {
                avatar_decoration: Some(AvatarDecoration {
                    sku_id: 42,
                    asset: Some("a_abc_123".into()),
                    expires_at: Some(999.0),
                }),
                nameplate_picture: Some("777".into()),
                nameplate_palette: Some("sky".into()),
                profile_effect_sku: Some(1001),
                profile_frame_sku: Some(2002),
                banner: Some("file:///C:/Users/secret.png".into()),
                custom_avatar: Some("https://cdn.example.com/avatar.webp".into()),
                theme_colors: Some([0x1122_3344, 0xffaa_bbcc]),
                name_style: Some(DisplayNameStyles {
                    font_id: 8,
                    effect_id: 3,
                    colors: vec![0xff11_2233],
                }),
            },
        };
        let (clean, stripped) = item.cosmetics.sanitized_for_share();
        assert!(stripped);
        assert_eq!(clean.banner, None);
        assert_eq!(
            clean.custom_avatar.as_deref(),
            Some("https://cdn.example.com/avatar.webp")
        );

        let token = encode_share(&[item]).unwrap();
        assert!(token.starts_with(SHARE_PREFIX));
        let msg = format!("Check my decorations!\n{token}\nHope you like it!");
        let decoded = parse_message_share(&msg).unwrap();
        assert_eq!(decoded.entries.len(), 1);
        let got = &decoded.entries[0];
        assert_eq!(got.user_id, 123_456_789_012_345_678);
        assert!(got.editable);
        assert_eq!(got.cosmetics.banner, None);
        assert_eq!(
            got.cosmetics.custom_avatar.as_deref(),
            Some("https://cdn.example.com/avatar.webp")
        );
        assert_eq!(got.cosmetics.theme_colors, Some([0x223344, 0xaabbcc]));
        assert_eq!(
            got.cosmetics.avatar_decoration.as_ref().unwrap().expires_at,
            None
        );
    }

    #[test]
    fn share_decode_rejects_file_urls_invalid_versions_and_oversized_payloads() {
        let raw_json = r#"{
            "v": 1,
            "entries": [{
                "user_id": "99",
                "editable": false,
                "cosmetics": {
                    "banner": "file:///etc/passwd",
                    "custom_avatar": "https://user:pass@evil.example/a.png",
                    "avatar_decoration": { "sku_id": 0, "asset": "file:///C:/x.png" },
                    "nameplate_picture": "javascript:alert(1)"
                }
            }]
        }"#;
        let decoded = decode_share(raw_json).unwrap();
        assert!(!decoded.entries[0].editable);
        assert!(decoded.entries[0].cosmetics.is_empty());

        assert!(decode_share(r#"{"v":2,"entries":[]}"#).is_none());
        assert!(parse_message_share("hello world").is_none());

        // Oversized deflated JSON should be rejected by the decompression cap.
        let huge = format!(
            r#"{{"v":1,"entries":[{{"user_id":"1","label":"{}","cosmetics":{{}}}}]}}"#,
            "a".repeat(MAX_SHARE_JSON_LEN + 1024)
        );
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(huge.as_bytes()).unwrap();
        let compressed = encoder.finish().unwrap();
        let huge_token = format!("{SHARE_PREFIX}{}", URL_SAFE_NO_PAD.encode(compressed));
        assert!(decode_share(&huge_token).is_none());
    }

    #[test]
    fn auto_import_prevents_spoofing_and_stale_replays() {
        let item = ShareItem {
            user_id: 200,
            label: Some("Bob".into()),
            editable: true,
            updated_at: 500,
            cosmetics: UserCosmetics::default(),
            banner_from_attachment: false,
        };
        // Spoofed user_id (author 300 posting for user 200) must NOT auto-import.
        assert!(!should_auto_import(100, 300, 10, &item, None));
        // Own user_id must NOT auto-import over local self.
        assert!(!should_auto_import(200, 200, 10, &item, None));
        // Matching author auto-imports when newer.
        assert!(should_auto_import(100, 200, 10, &item, None));

        let existing = SharedEntry {
            user_id: 200,
            label: Some("Bob".into()),
            editable: true,
            cosmetics: UserCosmetics::default(),
            updated_at: 500,
            source_message_id: Some(10),
            ..SharedEntry::default()
        };
        assert!(!should_auto_import(100, 200, 9, &item, Some(&existing)));
        assert!(!should_auto_import(100, 200, 10, &item, Some(&existing)));
        let edited_same_msg = ShareItem {
            updated_at: 501,
            ..item.clone()
        };
        assert!(should_auto_import(
            100,
            200,
            10,
            &edited_same_msg,
            Some(&existing)
        ));
        assert!(should_auto_import(100, 200, 11, &item, Some(&existing)));

        let older = ShareItem {
            updated_at: 400,
            ..item
        };
        assert!(!should_auto_import(100, 200, 12, &older, Some(&existing)));
    }

    #[test]
    fn share_round_trips_https_banner_and_maintains_v1_backward_compat() {
        let mut mine = UserCosmetics {
            banner: Some("https://cdn.example.com/banner.gif".into()),
            profile_frame_sku: Some(42),
            ..UserCosmetics::default()
        };
        assert!(mine.summary().contains(&"Banner"));
        assert!(mine.summary().contains(&"Frame"));

        let (_, stripped_from_item) = mine.sanitized_for_share();
        assert!(!stripped_from_item);
        let item = ShareItem {
            user_id: 777,
            label: Some("Alice".into()),
            editable: false,
            updated_at: 1234,
            cosmetics: mine.clone(),
            banner_from_attachment: false,
        };
        let code = encode_share(&[item]).unwrap();
        let msg = format!("Check my look: {code}");
        let parsed = parse_message_share(&msg).expect("message share code parses");
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(
            parsed.entries[0].cosmetics.banner.as_deref(),
            Some("https://cdn.example.com/banner.gif")
        );
        assert_eq!(parsed.entries[0].cosmetics.profile_frame_sku, Some(42));

        // Plain http:// URLs are also allowed and preserved; file:// banners are stripped.
        mine.banner = Some("http://example.org/banner.png".into());
        let (sanitized_http, stripped_http) = mine.sanitized_for_share();
        assert!(!stripped_http);
        assert_eq!(
            sanitized_http.banner.as_deref(),
            Some("http://example.org/banner.png")
        );

        let local_only = UserCosmetics {
            banner: Some("file:///C:/Users/Test/banner.png".into()),
            ..UserCosmetics::default()
        };
        let (clean_local, stripped_file) = local_only.sanitized_for_share();
        assert!(stripped_file);
        assert_eq!(clean_local.banner, None);

        // Backward compatibility: older v1 payloads without a "banner" key still decode cleanly.
        let legacy_json = r#"{
            "v": 1,
            "entries": [{
                "user_id": "55",
                "label": "Legacy",
                "editable": true,
                "cosmetics": {
                    "profile_effect_sku": 9001,
                    "custom_avatar": "https://cdn.example.com/av.png"
                }
            }]
        }"#;
        let legacy = decode_share(legacy_json).expect("legacy v1 payload parses");
        assert_eq!(legacy.entries.len(), 1);
        assert_eq!(legacy.entries[0].cosmetics.banner, None);
        assert_eq!(legacy.entries[0].cosmetics.profile_effect_sku, Some(9001));
    }

    #[test]
    fn sync_registry_discovers_pins_watermarks_and_clears_deleted_posts() {
        let mut reg = SyncRegistry::default();
        assert!(reg.register(10, 100, false));
        assert!(!reg.register(10, 100, false));
        assert!(reg.register(10, 100, true));
        assert!(reg.is_registered(10, 100));
        assert_eq!(reg.guild_of_channel(100), Some(10));

        reg.record_watermark(10, 100, Some(500), 1_700_000_000);
        reg.record_watermark(10, 100, Some(400), 1_700_000_010);
        assert_eq!(
            reg.channels_for_guild(10)[0].last_seen_message_id,
            Some(500)
        );

        reg.record_my_post(10, 100, 999, 1_700_000_020);
        assert_eq!(reg.channels_for_guild(10)[0].my_last_post_id, Some(999));
        assert!(reg.clear_deleted_post(100, 999));
        assert_eq!(reg.channels_for_guild(10)[0].my_last_post_id, None);
        assert!(reg.unregister(10, 100));
        assert!(!reg.is_registered(10, 100));
    }

    #[test]
    fn attachment_banner_extraction_and_qol_store_work() {
        let msg = Message::from_value(&serde_json::json!({
            "id": "10",
            "channel_id": "20",
            "author": {"id": "30", "username": "alice"},
            "content": "look",
            "timestamp": "2026-01-01T00:00:00.000000+00:00",
            "attachments": [{
                "id": "1",
                "filename": "banner.gif",
                "size": 1200000,
                "url": "https://cdn.discordapp.com/attachments/1/2/banner.gif",
                "proxy_url": "",
                "content_type": "image/gif"
            }]
        }))
        .unwrap();
        assert_eq!(
            resolve_message_banner_attachment(&msg).as_deref(),
            Some("https://cdn.discordapp.com/attachments/1/2/banner.gif")
        );

        let tagged_msg = Message::from_value(&serde_json::json!({
            "id": "11",
            "channel_id": "20",
            "author": {"id": "30", "username": "alice"},
            "content": "look",
            "timestamp": "2026-01-01T00:00:00.000000+00:00",
            "attachments": [{
                "id": "2",
                "filename": "abcdef.image",
                "description": "Gravecord shared banner",
                "size": 1200000,
                "url": "https://cdn.discordapp.com/attachments/1/2/abcdef.image",
                "proxy_url": ""
            }]
        }))
        .unwrap();
        assert_eq!(
            resolve_message_banner_attachment(&tagged_msg).as_deref(),
            Some("https://cdn.discordapp.com/attachments/1/2/abcdef.image")
        );

        let mut qol = PersonalQolStore::default();
        assert!(qol.toggle_favorite(0, 42));
        assert!(qol.is_favorite(0, 42));
        assert!(!qol.toggle_favorite(0, 42));
        qol.push_recent(2, 100);
        qol.push_recent(2, 200);
        qol.push_recent(2, 100);
        assert_eq!(qol.recents, vec!["2:100", "2:200"]);
    }

    #[test]
    fn preset_crud_and_serde_defaults_preserve_existing_data() {
        let mut qol: PersonalQolStore = serde_json::from_str("{}").unwrap();
        assert!(qol.presets.is_empty());
        assert!(!qol.auto_publish_presets);

        let look_a = UserCosmetics {
            banner: Some("https://cdn.example.com/a.gif".into()),
            profile_effect_sku: Some(11),
            ..Default::default()
        };
        let look_b = UserCosmetics {
            banner: Some("https://cdn.example.com/b.webp".into()),
            profile_frame_sku: Some(22),
            ..Default::default()
        };
        assert!(
            qol.save_preset("p1".into(), "   ", look_a.clone(), 100)
                .is_none()
        );
        let created = qol
            .save_preset("p1".into(), "  Cozy Night  ", look_a.clone(), 100)
            .unwrap();
        assert_eq!(created.name, "Cozy Night");
        assert_eq!(qol.presets.len(), 1);

        assert!(qol.rename_preset("p1", "Starry Vibes", 110));
        assert!(!qol.rename_preset("p1", "   ", 115));
        assert_eq!(qol.presets[0].name, "Starry Vibes");
        assert_eq!(qol.presets[0].updated_at, 110);

        assert!(qol.update_preset("p1", look_b.clone(), 120));
        assert_eq!(qol.presets[0].cosmetics, look_b);
        assert_eq!(qol.presets[0].updated_at, 120);
        assert!(!qol.update_preset("missing", look_a, 130));

        assert!(qol.delete_preset("p1"));
        assert!(!qol.delete_preset("p1"));
        assert!(qol.presets.is_empty());
    }

    #[test]
    fn friend_mute_hide_and_primary_sync_channel_selection() {
        let mut store = SharedCosmeticsStore::default();
        store.entries.insert(
            42,
            SharedEntry {
                user_id: 42,
                label: Some("Friend".into()),
                cosmetics: UserCosmetics {
                    banner: Some("https://cdn.example.com/banner.gif".into()),
                    profile_frame_sku: Some(7),
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        assert_eq!(store.visible_count(), 1);
        assert_eq!(
            store.entries[&42].cosmetics.badge_chips(true),
            vec!["GIF Banner", "Frame"]
        );
        assert_eq!(store.toggle_muted(42), Some(true));
        assert_eq!(store.visible_count(), 0);
        assert!(!store.set_muted(42, true));
        assert!(store.set_muted(42, false));
        assert_eq!(store.visible_count(), 1);
        assert_eq!(store.toggle_muted(999), None);

        let mut reg = SyncRegistry::default();
        assert!(reg.register(10, 100, false));
        assert!(reg.set_primary_channel(10, 200));
        assert_eq!(reg.primary_channel_for_guild(10).unwrap().channel_id, 200);
        assert!(reg.primary_channel_for_guild(10).unwrap().pinned);
        assert!(reg.set_primary_channel(10, 100));
        assert_eq!(reg.primary_channel_for_guild(10).unwrap().channel_id, 100);
        assert!(
            !reg.channels_for_guild(10)
                .iter()
                .find(|c| c.channel_id == 200)
                .unwrap()
                .pinned
        );
    }

    #[test]
    fn v1_share_code_with_attachment_banner_flag_round_trips() {
        let item = ShareItem {
            user_id: 555_666_777,
            label: Some("Nova".into()),
            editable: true,
            updated_at: 1_750_000_123,
            cosmetics: UserCosmetics {
                profile_effect_sku: Some(404),
                nameplate_picture: Some("909".into()),
                nameplate_palette: Some("cobalt".into()),
                ..Default::default()
            },
            banner_from_attachment: true,
        };
        let code = encode_share(&[item]).unwrap();
        let parsed = parse_message_share(&format!("updated look! {code}")).unwrap();
        assert_eq!(parsed.entries.len(), 1);
        assert!(parsed.entries[0].banner_from_attachment);
        assert_eq!(parsed.entries[0].cosmetics.profile_effect_sku, Some(404));
        assert_eq!(
            parsed.entries[0].cosmetics.nameplate_picture.as_deref(),
            Some("909")
        );
    }

    #[test]
    fn auto_outfit_controller_switches_prioritizes_focus_and_restores() {
        let base = UserCosmetics {
            nameplate_palette: Some("default".into()),
            ..Default::default()
        };
        let game_look = UserCosmetics {
            nameplate_palette: Some("crimson".into()),
            ..Default::default()
        };
        let focus_look = UserCosmetics {
            nameplate_palette: Some("cobalt".into()),
            ..Default::default()
        };
        let presets = vec![
            CosmeticPreset {
                id: "game".into(),
                name: "Gaming".into(),
                cosmetics: game_look.clone(),
                updated_at: 1,
                auto_rule: OutfitTriggerRule {
                    on_focus_mode: false,
                    on_game_name: Some("elden".into()),
                },
            },
            CosmeticPreset {
                id: "focus".into(),
                name: "Deep Work".into(),
                cosmetics: focus_look.clone(),
                updated_at: 2,
                auto_rule: OutfitTriggerRule {
                    on_focus_mode: true,
                    on_game_name: None,
                },
            },
        ];

        let mut ctrl = AutoOutfitController::default();
        let mut current = base.clone();

        // Game starts -> switch to Gaming look.
        let games = vec!["Elden Ring".to_owned()];
        let next = ctrl
            .evaluate(&current, &presets, false, &games)
            .expect("equip game");
        assert_eq!(next, game_look);
        current = next;

        // Focus Mode activates while gaming -> Focus overrides Game rule.
        let next = ctrl
            .evaluate(&current, &presets, true, &games)
            .expect("equip focus");
        assert_eq!(next, focus_look);
        current = next;

        // Focus Mode ends while still gaming -> falls back to Gaming rule.
        let next = ctrl
            .evaluate(&current, &presets, false, &games)
            .expect("back to game");
        assert_eq!(next, game_look);
        current = next;

        // Game closes -> restores original base outfit.
        let next = ctrl
            .evaluate(&current, &presets, false, &[])
            .expect("restore base");
        assert_eq!(next, base);
    }
}
