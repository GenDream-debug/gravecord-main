//! Cached lazy profile/presence data provider for the Focused Participant Showcase.
//!
//! Strictly reuses existing stores (`self.stores`, `self.fetched`, `self.local`, `self.context`,
//! `self.call`, `self.video_stream_of`, `self.noise_mode()`) and the existing
//! `Root::fetch_user_profile` + `profile_fetch::call_banner_route` pipeline.
//! Zero new Discord HTTP endpoints and zero blocking IO.

use super::Participant;
use super::Root;
use super::contract::{
    ActivityKind, ActivitySnapshot, AmbientPalette, AudioSnapshot, BadgeChip, CosmeticsSummary,
    FocusedParticipantData, RoleChip, StreamSnapshot, derive_ambient_palette,
};
use crate::plugins::local_cosmetics::UserCosmetics;
use dc_state::{Id, presence::Presence};
use dc_voice::{NoiseSuppressionMode, streams::Role};
use gpui::SharedString;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

use super::super::live_activity::asset_url;
use super::super::local_cosmetics::MediaHydration;
use super::super::plugin_hooks::user_volume_max;
use super::super::profile_fetch::call_banner_route;

/// Successful profile snapshots stay fresh for 5 minutes before lazy re-validation.
pub(super) const PROFILE_TTL_MS: u64 = 300_000;
/// Failed fetches back off for 60 seconds before another lazy retry is allowed.
const FAILED_RETRY_MS: u64 = 60_000;
/// Upper bound on cached ambient palettes to keep memory usage negligible across large calls.
const MAX_AMBIENT_CACHE_ENTRIES: usize = 128;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct FetchEntry {
    in_flight: bool,
    /// Epoch milliseconds when the last attempt finished (0 if never completed).
    ended_ms: u64,
    failed: bool,
}

/// Per-`(user, guild)` lazy profile fetcher with 5-minute TTL and in-flight deduplication.
#[derive(Debug, Default)]
pub(super) struct FocusedProfileFetcher {
    entries: HashMap<(Id, Option<Id>), FetchEntry>,
}

impl FocusedProfileFetcher {
    /// Returns `true` when a lazy profile fetch should be issued now and marks it in-flight.
    pub(super) fn should_fetch(
        &mut self,
        user: Id,
        guild: Option<Id>,
        now_ms: u64,
        has_cached_bio: bool,
    ) -> bool {
        if user == 0 {
            return false;
        }
        let key = (user, guild);
        if let Some(entry) = self.entries.get_mut(&key) {
            if entry.in_flight {
                return false;
            }
            if entry.ended_ms > 0 {
                let wait_ms = if entry.failed {
                    FAILED_RETRY_MS
                } else {
                    PROFILE_TTL_MS
                };
                if now_ms.saturating_sub(entry.ended_ms) < wait_ms {
                    return false;
                }
            }
            entry.in_flight = true;
            return true;
        }

        if has_cached_bio {
            // Seed the TTL clock from the already-cached bio so we skip a redundant immediate fetch.
            self.entries.insert(
                key,
                FetchEntry {
                    in_flight: false,
                    ended_ms: now_ms,
                    failed: false,
                },
            );
            return false;
        }

        self.entries.insert(
            key,
            FetchEntry {
                in_flight: true,
                ended_ms: 0,
                failed: false,
            },
        );
        true
    }

    /// Records completion of an in-flight profile fetch for `(user, guild)`.
    pub(super) fn mark_finished(&mut self, user: Id, guild: Option<Id>, now_ms: u64, failed: bool) {
        self.entries.insert(
            (user, guild),
            FetchEntry {
                in_flight: false,
                ended_ms: now_ms,
                failed,
            },
        );
    }

    /// Returns whether a fetch is currently marked in-flight for `(user, guild)`.
    pub(super) fn is_in_flight(&self, user: Id, guild: Option<Id>) -> bool {
        self.entries
            .get(&(user, guild))
            .is_some_and(|entry| entry.in_flight)
    }
}

type AmbientCacheKey = (Id, Option<[u32; 2]>, Option<u32>, Option<u32>);

/// Memoized cache for derived `AmbientPalette` values so focused renders never recompute per frame.
#[derive(Debug, Default)]
pub(super) struct FocusedDataCache {
    ambient: HashMap<AmbientCacheKey, AmbientPalette>,
    pub(super) cache_hits: u64,
    pub(super) cache_misses: u64,
}

impl FocusedDataCache {
    /// Returns the cached `AmbientPalette` for `(user_id, theme_colors, accent_color, fallback_rgb)`,
    /// computing and storing it only on cache misses.
    pub(super) fn ambient_for(
        &mut self,
        user_id: Id,
        theme_colors: Option<[u32; 2]>,
        accent_color: Option<u32>,
        fallback_rgb: Option<u32>,
    ) -> AmbientPalette {
        let key = (user_id, theme_colors, accent_color, fallback_rgb);
        if let Some(palette) = self.ambient.get(&key).copied() {
            self.cache_hits += 1;
            return palette;
        }
        self.cache_misses += 1;
        let palette = derive_ambient_palette(theme_colors, accent_color, fallback_rgb);
        if self.ambient.len() >= MAX_AMBIENT_CACHE_ENTRIES {
            self.ambient.clear();
        }
        self.ambient.insert(key, palette);
        palette
    }
}

fn guild_profile_matches(body: Option<&Value>, guild: Id) -> bool {
    body.and_then(|b| b["guild_member_profile"]["guild_id"].as_str())
        .and_then(|s| s.parse::<Id>().ok())
        == Some(guild)
}

fn non_empty_trimmed(raw: Option<&str>) -> Option<SharedString> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| SharedString::from(s.to_owned()))
}

fn non_empty_profile_field(
    body: Option<&Value>,
    section: &str,
    field: &str,
) -> Option<SharedString> {
    non_empty_trimmed(body.and_then(|b| b[section][field].as_str()))
}

/// Extracts bio from cached profile JSON, preferring matching `guild_member_profile.bio`
/// over `user_profile.bio`. Empty or whitespace-only values become `None`.
pub(super) fn extract_bio(body: Option<&Value>, guild: Option<Id>) -> Option<SharedString> {
    if let Some(g) = guild
        && guild_profile_matches(body, g)
        && let Some(bio) = non_empty_profile_field(body, "guild_member_profile", "bio")
    {
        return Some(bio);
    }
    non_empty_profile_field(body, "user_profile", "bio")
}

/// Extracts pronouns from cached profile JSON, preferring matching `guild_member_profile.pronouns`
/// over `user_profile.pronouns`. Empty or whitespace-only values become `None`.
pub(super) fn extract_pronouns(body: Option<&Value>, guild: Option<Id>) -> Option<SharedString> {
    if let Some(g) = guild
        && guild_profile_matches(body, g)
        && let Some(pronouns) = non_empty_profile_field(body, "guild_member_profile", "pronouns")
    {
        return Some(pronouns);
    }
    non_empty_profile_field(body, "user_profile", "pronouns")
}

fn extract_theme_colors(body: Option<&Value>, guild: Option<Id>) -> Option<[u32; 2]> {
    let parse = |section: &str| -> Option<[u32; 2]> {
        let colors = body?[section]["theme_colors"].as_array()?;
        let first = colors.first()?.as_u64()? as u32;
        let second = colors.get(1)?.as_u64()? as u32;
        Some([first, second])
    };
    if let Some(g) = guild
        && guild_profile_matches(body, g)
        && let Some(colors) = parse("guild_member_profile")
    {
        return Some(colors);
    }
    parse("user_profile")
}

fn extract_accent_color(body: Option<&Value>, guild: Option<Id>) -> Option<u32> {
    if let Some(g) = guild
        && guild_profile_matches(body, g)
        && let Some(accent) = body.and_then(|b| b["guild_member_profile"]["accent_color"].as_u64())
    {
        return Some(accent as u32);
    }
    body.and_then(|b| b["user_profile"]["accent_color"].as_u64())
        .or_else(|| body.and_then(|b| b["user"]["accent_color"].as_u64()))
        .map(|v| v as u32)
}

fn extract_banner_hash(body: Option<&Value>, guild: Option<Id>) -> Option<&str> {
    if let Some(g) = guild
        && guild_profile_matches(body, g)
        && let Some(hash) = body
            .and_then(|b| b["guild_member_profile"]["banner"].as_str())
            .filter(|s| !s.trim().is_empty())
    {
        return Some(hash);
    }
    body.and_then(|b| b["user_profile"]["banner"].as_str())
        .or_else(|| body.and_then(|b| b["user"]["banner"].as_str()))
        .filter(|s| !s.trim().is_empty())
}

const PUBLIC_FLAG_BADGES: &[(u64, &str, &str)] = &[
    (1 << 0, "staff", "Discord Staff"),
    (1 << 1, "partner", "Partnered Server Owner"),
    (1 << 2, "hypesquad", "HypeSquad Events"),
    (1 << 3, "bug_hunter_level_1", "Bug Hunter"),
    (1 << 6, "hypesquad_house_1", "HypeSquad Bravery"),
    (1 << 7, "hypesquad_house_2", "HypeSquad Brilliance"),
    (1 << 8, "hypesquad_house_3", "HypeSquad Balance"),
    (1 << 9, "early_supporter", "Early Supporter"),
    (1 << 14, "bug_hunter_level_2", "Bug Hunter Level 2"),
    (
        1 << 17,
        "verified_developer",
        "Early Verified Bot Developer",
    ),
    (1 << 18, "certified_moderator", "Moderator Programs Alumni"),
    (1 << 22, "active_developer", "Active Developer"),
];

fn humanize_badge_id(id: &str) -> String {
    id.split(['_', '-'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => {
                    let mut word = first.to_uppercase().collect::<String>();
                    word.push_str(chars.as_str());
                    word
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Extracts badge chips from profile JSON `badges` array when non-empty,
/// falling back to standard Discord `public_flags` bits.
pub(super) fn extract_badges(body: Option<&Value>, public_flags: u64) -> Arc<[BadgeChip]> {
    if let Some(items) = body
        .and_then(|b| b["badges"].as_array())
        .filter(|arr| !arr.is_empty())
    {
        let mut chips = Vec::with_capacity(items.len());
        for badge in items {
            let id = badge["id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let desc = badge["description"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if id.is_none() && desc.is_none() {
                continue;
            }
            let id_str = id.unwrap_or("badge");
            let label = desc
                .map(str::to_owned)
                .unwrap_or_else(|| humanize_badge_id(id_str));
            let icon_name = non_empty_trimmed(badge["icon"].as_str());
            chips.push(BadgeChip {
                id: SharedString::from(id_str.to_owned()),
                label: SharedString::from(label),
                icon_name,
            });
        }
        if !chips.is_empty() {
            return Arc::from(chips);
        }
    }

    let mut fallback = Vec::new();
    for &(bit, id, label) in PUBLIC_FLAG_BADGES {
        if public_flags & bit != 0 {
            fallback.push(BadgeChip {
                id: SharedString::from(id),
                label: SharedString::from(label),
                icon_name: None,
            });
        }
    }
    Arc::from(fallback)
}

/// Sorts roles descending by `position`, then ascending by `id` for deterministic ordering.
pub(super) fn sort_roles_desc(mut roles: Vec<RoleChip>) -> Arc<[RoleChip]> {
    roles.sort_by(|a, b| b.position.cmp(&a.position).then_with(|| a.id.cmp(&b.id)));
    Arc::from(roles)
}

/// Formats an ISO-8601 `joined_at` timestamp as a compact `YYYY-MM-DD` label without external crates.
pub(super) fn format_joined_at(iso: Option<&str>) -> Option<SharedString> {
    let trimmed = iso?.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() < 10 {
        return None;
    }
    let date = &bytes[..10];
    let valid = date[4] == b'-'
        && date[7] == b'-'
        && date[..4].iter().all(u8::is_ascii_digit)
        && date[5..7].iter().all(u8::is_ascii_digit)
        && date[8..10].iter().all(u8::is_ascii_digit);
    valid.then(|| SharedString::from(trimmed[..10].to_owned()))
}

fn is_spotify_activity(activity: &Value) -> bool {
    let kind = activity["type"].as_u64();
    let id = activity["id"].as_str().unwrap_or_default();
    let name = activity["name"].as_str().unwrap_or_default();
    let party_id = activity["party"]["id"].as_str().unwrap_or_default();
    kind == Some(2)
        && (id == "spotify:1"
            || party_id.starts_with("spotify:")
            || name.eq_ignore_ascii_case("spotify"))
}

fn activity_score(activity: &Value) -> u32 {
    let kind = activity["type"].as_u64().unwrap_or(0);
    let base = if is_spotify_activity(activity) {
        100
    } else {
        match kind {
            2 => 85, // Listening
            1 => 80, // Streaming
            0 => 75, // Playing
            5 => 65, // Competing
            3 => 60, // Watching
            _ => 10,
        }
    };
    let mut bonus = 0;
    if non_empty_trimmed(activity["details"].as_str()).is_some() {
        bonus += 4;
    }
    if non_empty_trimmed(activity["state"].as_str()).is_some() {
        bonus += 3;
    }
    if non_empty_trimmed(activity["assets"]["large_image"].as_str()).is_some() {
        bonus += 2;
    }
    if activity_started_ms(activity).is_some() {
        bonus += 1;
    }
    base + bonus
}

fn activity_started_ms(activity: &Value) -> Option<u64> {
    let parse_num = |val: &Value| -> Option<u64> {
        val.as_u64().or_else(|| {
            val.as_f64()
                .filter(|n| n.is_finite() && *n >= 0.0)
                .map(|n| n as u64)
        })
    };
    parse_num(&activity["timestamps"]["start"]).or_else(|| parse_num(&activity["created_at"]))
}

fn activity_kind_from_u64(raw: Option<u64>) -> ActivityKind {
    match raw {
        Some(1) => ActivityKind::Streaming,
        Some(2) => ActivityKind::Listening,
        Some(3) => ActivityKind::Watching,
        Some(4) => ActivityKind::Custom,
        Some(5) => ActivityKind::Competing,
        _ => ActivityKind::Playing,
    }
}

/// Extracts `(presence_status, custom_status_emoji, custom_status_text, richest_activity)` from a presence.
/// Custom status reads activity `type == 4`; the featured activity prioritizes Spotify/listening then
/// streaming/playing/competing/watching with richness tie-breakers.
pub(super) fn extract_presence_activity(
    presence: Option<&Presence>,
) -> (
    SharedString,
    Option<SharedString>,
    Option<SharedString>,
    Option<ActivitySnapshot>,
) {
    let Some(presence) = presence else {
        return (SharedString::from("offline"), None, None, None);
    };

    let status =
        non_empty_trimmed(Some(&presence.status)).unwrap_or_else(|| SharedString::from("offline"));

    let mut custom_emoji = None;
    let mut custom_text = None;
    for activity in &presence.activities {
        if activity["type"].as_u64() == Some(4) {
            custom_emoji = non_empty_trimmed(activity["emoji"]["name"].as_str());
            custom_text = non_empty_trimmed(activity["state"].as_str());
            break;
        }
    }

    let mut best: Option<(u32, &Value)> = None;
    for activity in presence.visible_activities() {
        if non_empty_trimmed(activity["name"].as_str()).is_none() {
            continue;
        }
        let score = activity_score(activity);
        if best.is_none_or(|(best_score, _)| score > best_score) {
            best = Some((score, activity));
        }
    }

    let featured = best.and_then(|(_, activity)| {
        let name = non_empty_trimmed(activity["name"].as_str())?;
        let is_spotify = is_spotify_activity(activity);
        let kind = activity_kind_from_u64(activity["type"].as_u64());
        let details = non_empty_trimmed(activity["details"].as_str());
        let state = non_empty_trimmed(activity["state"].as_str());
        let started_ms = activity_started_ms(activity);
        let artwork_url = asset_url(activity, "large_image").map(SharedString::from);
        Some(ActivitySnapshot {
            kind,
            name,
            details,
            state,
            started_ms,
            artwork_url,
            is_spotify,
        })
    });

    (status, custom_emoji, custom_text, featured)
}

/// Maps `dc_voice::NoiseSuppressionMode` to a concise DSP mode badge label (`None` when `Off`).
pub(super) fn noise_mode_label(mode: NoiseSuppressionMode) -> Option<SharedString> {
    match mode {
        NoiseSuppressionMode::Off => None,
        NoiseSuppressionMode::Standard => Some(SharedString::from("Standard")),
        NoiseSuppressionMode::RnNoise2Light => Some(SharedString::from("RNNoise Light")),
        NoiseSuppressionMode::RnNoise2Balanced => Some(SharedString::from("RNNoise Balanced")),
        NoiseSuppressionMode::RnNoise2Aggressive => Some(SharedString::from("RNNoise Aggressive")),
        NoiseSuppressionMode::KrispLight => Some(SharedString::from("Krisp Light")),
        NoiseSuppressionMode::KrispBalanced => Some(SharedString::from("Krisp Balanced")),
        NoiseSuppressionMode::KrispAggressive => Some(SharedString::from("Krisp Aggressive")),
        NoiseSuppressionMode::KrispStudio => Some(SharedString::from("Krisp Studio")),
        NoiseSuppressionMode::HybridAdaptive => Some(SharedString::from("Hybrid Adaptive")),
    }
}

/// Builds a compact `CosmeticsSummary` from already-loaded local cosmetics and profile metadata.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_cosmetics_summary(
    local: Option<&UserCosmetics>,
    local_media_banner: bool,
    local_banner_status: Option<&MediaHydration>,
    has_user_nameplate: bool,
    profile_banner_hash: Option<&str>,
    profile_theme_colors: Option<[u32; 2]>,
    editable: bool,
    muted: bool,
) -> CosmeticsSummary {
    let local_banner_url = local
        .and_then(|c| c.banner.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let profile_banner_hash = profile_banner_hash.map(str::trim).filter(|s| !s.is_empty());

    let has_banner =
        local_media_banner || local_banner_url.is_some() || profile_banner_hash.is_some();
    let banner_animated = matches!(
        local_banner_status,
        Some(MediaHydration::Ready { animated: true, .. })
    ) || local_banner_url
        .is_some_and(|b| b.to_ascii_lowercase().contains(".gif"))
        || profile_banner_hash.is_some_and(|h| h.starts_with("a_"));

    let has_nameplate = has_user_nameplate
        || local.is_some_and(|c| c.nameplate_picture.is_some() || c.nameplate_palette.is_some());
    let has_effect = local.is_some_and(|c| c.profile_effect_sku.is_some());
    let has_frame = local.is_some_and(|c| c.profile_frame_sku.is_some());
    let has_name_style = local.is_some_and(|c| c.name_style.is_some());
    let theme_colors = local.and_then(|c| c.theme_colors).or(profile_theme_colors);

    let synced_status = if muted {
        Some(SharedString::from("Hidden"))
    } else if matches!(local_banner_status, Some(MediaHydration::Loading)) {
        Some(SharedString::from("Downloading…"))
    } else if matches!(local_banner_status, Some(MediaHydration::Failed { .. })) {
        Some(SharedString::from("Failed"))
    } else if local.is_some() {
        Some(SharedString::from("Synced"))
    } else {
        None
    };

    CosmeticsSummary {
        has_banner,
        banner_animated,
        has_nameplate,
        has_effect,
        has_frame,
        has_name_style,
        theme_colors,
        synced_status,
        editable,
    }
}

impl Root {
    /// Lazily triggers a deduplicated, 5-minute TTL profile fetch for `(user, guild)`
    /// by reusing ONLY `Root::fetch_user_profile` + `profile_fetch::call_banner_route`.
    pub(super) fn ensure_focused_profile_fetched(&mut self, user: Id, guild: Option<Id>) {
        if user == 0 {
            return;
        }
        let now = now_ms();
        let key = format!("profile:{user}");
        let cached = self.fetched.get(&key);

        if self.vv.focused_fetcher.is_in_flight(user, guild) {
            if cached.is_some_and(|b| b["fetch_failed"] == true) {
                self.vv
                    .focused_fetcher
                    .mark_finished(user, guild, now, true);
            } else if let Some(body) = cached {
                let resolved_for_scope = match guild {
                    Some(g) => {
                        guild_profile_matches(Some(body), g)
                            || extract_bio(Some(body), guild).is_some()
                    }
                    None => true,
                };
                if resolved_for_scope {
                    self.vv
                        .focused_fetcher
                        .mark_finished(user, guild, now, false);
                }
            }
        }

        let has_cached_bio = extract_bio(cached, guild).is_some();
        if self
            .vv
            .focused_fetcher
            .should_fetch(user, guild, now, has_cached_bio)
        {
            let route = call_banner_route(user, guild);
            self.fetch_user_profile(user, route);
        }
    }

    /// Assembles a low-allocation `FocusedParticipantData` snapshot strictly from
    /// already-loaded stores and memoized `FocusedDataCache`.
    pub(super) fn focused_participant_data(
        &mut self,
        person: &Participant,
        guild: Option<Id>,
        channel: Id,
        fallback_rgb: Option<u32>,
    ) -> FocusedParticipantData {
        let user = &person.user;
        let user_id = user.id;
        let is_me = self
            .stores
            .current_user
            .as_ref()
            .is_some_and(|me| me.id == user_id);

        let cached_profile = self.fetched.get(&format!("profile:{user_id}"));
        let bio = extract_bio(cached_profile, guild);
        let bio_loading = bio.is_none() && self.vv.focused_fetcher.is_in_flight(user_id, guild);
        let pronouns = extract_pronouns(cached_profile, guild);
        let badges = extract_badges(cached_profile, user.public_flags);

        let member = guild.and_then(|gid| self.stores.members.get(gid, user_id));
        let display_name = member
            .and_then(|m| m.nick.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| user.display_name());
        let display_name = SharedString::from(display_name.to_owned());
        let username = SharedString::from(user.username.clone());
        let joined_at_label = format_joined_at(member.and_then(|m| m.joined_at.as_deref()));

        let roles = match (guild.and_then(|gid| self.stores.guild(gid)), member) {
            (Some(g), Some(m)) => {
                let mut collected = Vec::with_capacity(m.roles.len());
                for &role_id in &m.roles {
                    let Some(name) = g.roles.get(&role_id) else {
                        continue;
                    };
                    let info = g.role_info.get(&role_id).copied().unwrap_or_default();
                    let color = (info.color != 0).then_some(info.color);
                    let position = info.position.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
                    collected.push(RoleChip {
                        id: role_id,
                        name: SharedString::from(name.clone()),
                        color,
                        position,
                    });
                }
                sort_roles_desc(collected)
            }
            _ => Arc::from([]),
        };

        let guild_tag = user.tag.as_ref().map(|t| SharedString::from(t.tag.clone()));
        let guild_tag_badge_url = user
            .tag
            .as_ref()
            .and_then(|t| t.badge_url())
            .map(SharedString::from);

        let presence = self
            .stores
            .presence
            .get(user_id, guild)
            .or_else(|| guild.and_then(|_| self.stores.presence.get(user_id, None)));
        let (presence_status, custom_status_emoji, custom_status_text, activity) =
            extract_presence_activity(presence);

        let voice_state = self
            .stores
            .voice_states
            .get(&guild.unwrap_or(0))
            .and_then(|list| list.iter().find(|s| s.user_id == user_id));
        let stream_info = self.video_stream_of(user_id);
        let stream = StreamSnapshot {
            active: person.tile.going_live || stream_info.is_some(),
            watching: stream_info
                .as_ref()
                .is_some_and(|info| info.role == Role::Watch),
            ended: person.ended,
            hidden: person.hidden,
            quality_label: stream_info
                .as_ref()
                .and_then(|info| info.label.clone())
                .map(SharedString::from),
            app_name: stream_info
                .as_ref()
                .and_then(|info| info.name.clone())
                .map(SharedString::from),
            viewer_count: stream_info.as_ref().map_or(0, |info| info.viewer_ids.len()),
        };

        let (volume_factor, mix_muted) = self
            .context
            .mix
            .get(&user_id)
            .copied()
            .unwrap_or((1.0, false));
        let call_duration_secs = self
            .call
            .as_ref()
            .filter(|call| call.channel == channel)
            .and_then(|call| call.connected_at)
            .map(|since| since.elapsed().as_secs());
        let audio = AudioSnapshot {
            is_me,
            muted: person.marks.mute,
            deafened: person.marks.deaf,
            self_mute: if is_me {
                self.self_mute
            } else {
                voice_state.is_some_and(|s| s.self_mute)
            },
            self_deaf: if is_me {
                self.self_deaf
            } else {
                voice_state.is_some_and(|s| s.self_deaf)
            },
            local_mute: mix_muted || person.marks.local_mute,
            speaking: person.speaking,
            playing_soundboard: person.playing_soundboard,
            camera_on: person.tile.video || voice_state.is_some_and(|s| s.self_video),
            volume_factor,
            volume_max_percent: user_volume_max(),
            auto_level: self.context.auto_level.contains(&user_id),
            dsp_mode_label: if is_me {
                noise_mode_label(self.noise_mode())
            } else {
                None
            },
            call_duration_secs,
        };

        let local_cosmetics = self.local_cosmetics_for(user_id);
        let shared_entry = self.local.shared.entries.get(&user_id);
        let local_media_banner = self.local_media(user_id, "banner").is_some();
        let local_banner_status = self.local.media_status.get(&(user_id, "banner"));
        let profile_banner_hash = extract_banner_hash(cached_profile, guild);
        let profile_theme_colors = extract_theme_colors(cached_profile, guild);
        let accent_color = extract_accent_color(cached_profile, guild);

        let cosmetics = build_cosmetics_summary(
            local_cosmetics,
            local_media_banner,
            local_banner_status,
            self.local_plate(user).is_some(),
            profile_banner_hash,
            profile_theme_colors,
            is_me || shared_entry.is_some_and(|e| e.editable),
            shared_entry.is_some_and(|e| e.muted),
        );

        let ambient = self.vv.focused_cache.ambient_for(
            user_id,
            cosmetics.theme_colors,
            accent_color,
            fallback_rgb,
        );

        FocusedParticipantData {
            user_id,
            guild_id: guild,
            channel_id: channel,
            is_me,
            display_name,
            username,
            pronouns,
            guild_tag,
            guild_tag_badge_url,
            presence_status,
            custom_status_text,
            custom_status_emoji,
            bio,
            bio_loading,
            joined_at_label,
            roles,
            badges,
            activity,
            stream,
            audio,
            cosmetics,
            ambient,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::contract::{StripMode, format_custom_status, strip_mode_for, truncate_roles};
    use super::*;
    use dc_state::presence::PresenceStore;
    use serde_json::json;

    #[test]
    fn bio_and_pronouns_prefer_matching_guild_profile() {
        let body = json!({
            "user_profile": {
                "bio": "  Global bio  ",
                "pronouns": "they/them"
            },
            "guild_member_profile": {
                "guild_id": "42",
                "bio": "Guild bio",
                "pronouns": "   "
            }
        });

        assert_eq!(
            extract_bio(Some(&body), Some(42)).as_deref(),
            Some("Guild bio")
        );
        // Empty/whitespace guild pronouns fall back to global pronouns.
        assert_eq!(
            extract_pronouns(Some(&body), Some(42)).as_deref(),
            Some("they/them")
        );
        // Mismatched guild ignores guild_member_profile.
        assert_eq!(
            extract_bio(Some(&body), Some(99)).as_deref(),
            Some("Global bio")
        );
        assert_eq!(
            extract_bio(Some(&body), None).as_deref(),
            Some("Global bio")
        );

        let empty = json!({
            "user_profile": { "bio": "   ", "pronouns": "" }
        });
        assert_eq!(extract_bio(Some(&empty), None), None);
        assert_eq!(extract_pronouns(Some(&empty), None), None);
        assert_eq!(extract_bio(None, Some(42)), None);
    }

    #[test]
    fn roles_sort_desc_by_position_with_deterministic_id_tiebreak_and_truncate() {
        let input = vec![
            RoleChip {
                id: 30,
                name: "C".into(),
                color: Some(0x00FF00),
                position: 5,
            },
            RoleChip {
                id: 10,
                name: "A".into(),
                color: None,
                position: 10,
            },
            RoleChip {
                id: 20,
                name: "B".into(),
                color: Some(0xFF0000),
                position: 5,
            },
            RoleChip {
                id: 5,
                name: "Top".into(),
                color: None,
                position: 20,
            },
        ];
        let sorted = sort_roles_desc(input);
        let ids: Vec<Id> = sorted.iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![5, 10, 20, 30]);

        let (visible, overflow) = truncate_roles(&sorted, 2);
        assert_eq!(visible.len(), 2);
        assert_eq!(visible[0].id, 5);
        assert_eq!(visible[1].id, 10);
        assert_eq!(overflow, 2);
    }

    #[test]
    fn badges_prefer_profile_json_and_fallback_to_public_flags() {
        let body = json!({
            "badges": [
                { "id": "nitro", "description": "Subscriber since 2020", "icon": "abc123" },
                { "id": "early_supporter", "icon": "def456" }
            ]
        });
        let from_json = extract_badges(Some(&body), (1 << 0) | (1 << 22));
        assert_eq!(from_json.len(), 2);
        assert_eq!(from_json[0].id.as_ref(), "nitro");
        assert_eq!(from_json[0].label.as_ref(), "Subscriber since 2020");
        assert_eq!(from_json[0].icon_name.as_deref(), Some("abc123"));
        assert_eq!(from_json[1].label.as_ref(), "Early Supporter");

        let flags = (1 << 0) | (1 << 6) | (1 << 9) | (1 << 17) | (1 << 22);
        let from_flags = extract_badges(None, flags);
        let flag_ids: Vec<&str> = from_flags.iter().map(|b| b.id.as_ref()).collect();
        assert_eq!(
            flag_ids,
            vec![
                "staff",
                "hypesquad_house_1",
                "early_supporter",
                "verified_developer",
                "active_developer"
            ]
        );
        assert!(from_flags.iter().all(|b| b.icon_name.is_none()));
    }

    #[test]
    fn format_joined_at_extracts_clean_date() {
        assert_eq!(
            format_joined_at(Some("2023-07-14T18:22:11.123456+00:00")).as_deref(),
            Some("2023-07-14")
        );
        assert_eq!(
            format_joined_at(Some("2021-01-09")).as_deref(),
            Some("2021-01-09")
        );
        assert_eq!(format_joined_at(Some("   ")), None);
        assert_eq!(format_joined_at(Some("not-a-date")), None);
        assert_eq!(format_joined_at(None), None);
    }

    #[test]
    fn fetcher_enforces_ttl_inflight_dedup_failure_backoff_and_guild_scope() {
        let mut fetcher = FocusedProfileFetcher::default();
        assert!(!fetcher.should_fetch(0, None, 1_000, false));

        // First fetch for (user=1, guild=Some(10)) fires and marks in-flight.
        assert!(fetcher.should_fetch(1, Some(10), 1_000, false));
        assert!(fetcher.is_in_flight(1, Some(10)));
        // Deduplicated while in-flight.
        assert!(!fetcher.should_fetch(1, Some(10), 2_000, false));
        // Distinct guild key is tracked independently.
        assert!(fetcher.should_fetch(1, Some(20), 2_000, false));

        // Complete guild 10 successfully: stays fresh until 5-minute TTL elapses.
        fetcher.mark_finished(1, Some(10), 5_000, false);
        assert!(!fetcher.is_in_flight(1, Some(10)));
        assert!(!fetcher.should_fetch(1, Some(10), 5_000 + PROFILE_TTL_MS - 1, true));
        assert!(fetcher.should_fetch(1, Some(10), 5_000 + PROFILE_TTL_MS, true));

        // Failed fetch backs off for FAILED_RETRY_MS (60s), then retries.
        fetcher.mark_finished(1, Some(20), 10_000, true);
        assert!(!fetcher.should_fetch(1, Some(20), 10_000 + FAILED_RETRY_MS - 1, false));
        assert!(fetcher.should_fetch(1, Some(20), 10_000 + FAILED_RETRY_MS, false));

        // Pre-cached bio seeds TTL without immediate fetch.
        assert!(!fetcher.should_fetch(2, None, 20_000, true));
        assert!(!fetcher.should_fetch(2, None, 20_000 + PROFILE_TTL_MS - 1, true));
        assert!(fetcher.should_fetch(2, None, 20_000 + PROFILE_TTL_MS, true));
    }

    #[test]
    fn ambient_cache_tracks_hits_misses_and_theme_invalidation() {
        let mut cache = FocusedDataCache::default();
        let a = cache.ambient_for(7, Some([0xFF0000, 0x0000FF]), None, None);
        assert_eq!(cache.cache_misses, 1);
        assert_eq!(cache.cache_hits, 0);

        let b = cache.ambient_for(7, Some([0xFF0000, 0x0000FF]), None, None);
        assert_eq!(a, b);
        assert_eq!(cache.cache_misses, 1);
        assert_eq!(cache.cache_hits, 1);

        let c = cache.ambient_for(7, Some([0x00FF00, 0x112233]), None, None);
        assert_ne!(a, c);
        assert_eq!(cache.cache_misses, 2);
        assert_eq!(cache.cache_hits, 1);
    }

    #[test]
    fn presence_activity_extracts_custom_status_and_prioritizes_spotify() {
        let mut store = PresenceStore::default();
        store.dispatch(
            "PRESENCE_UPDATE",
            &json!({
                "guild_id": "50",
                "user": { "id": "99" },
                "status": "dnd",
                "activities": [
                    {
                        "type": 4,
                        "state": "In voice",
                        "emoji": { "name": "🎧" }
                    },
                    {
                        "type": 0,
                        "name": "Elden Ring",
                        "details": "Boss fight",
                        "timestamps": { "start": 1000 }
                    },
                    {
                        "type": 2,
                        "id": "spotify:1",
                        "name": "Spotify",
                        "details": "Midnight City",
                        "state": "M83",
                        "assets": { "large_image": "spotify:ab67616d00001e0290e9adff5f77dd1ff6d24e47" },
                        "timestamps": { "start": 2000 }
                    }
                ]
            }),
        );
        let presence = store.get(99, Some(50));
        let (status, emoji, text, activity) = extract_presence_activity(presence);
        assert_eq!(status.as_ref(), "dnd");
        assert_eq!(emoji.as_deref(), Some("🎧"));
        assert_eq!(text.as_deref(), Some("In voice"));
        assert_eq!(
            format_custom_status(emoji.as_deref(), text.as_deref()).as_deref(),
            Some("🎧 In voice")
        );

        let act = activity.expect("expected featured spotify activity");
        assert!(act.is_spotify);
        assert_eq!(act.kind, ActivityKind::Listening);
        assert_eq!(act.name.as_ref(), "Spotify");
        assert_eq!(act.details.as_deref(), Some("Midnight City"));
        assert_eq!(act.state.as_deref(), Some("M83"));
        assert_eq!(act.started_ms, Some(2000));
        assert!(
            act.artwork_url
                .as_deref()
                .is_some_and(|u| u.contains("i.scdn.co/image/"))
        );
    }

    #[test]
    fn strip_mode_and_noise_mode_labels_integrate_cleanly() {
        assert_eq!(strip_mode_for(1), StripMode::CompactActionBar);
        assert_eq!(strip_mode_for(2), StripMode::ParticipantDock);
        assert_eq!(noise_mode_label(NoiseSuppressionMode::Off), None);
        assert_eq!(
            noise_mode_label(NoiseSuppressionMode::KrispBalanced).as_deref(),
            Some("Krisp Balanced")
        );
        assert_eq!(
            noise_mode_label(NoiseSuppressionMode::HybridAdaptive).as_deref(),
            Some("Hybrid Adaptive")
        );
    }

    #[test]
    fn cosmetics_summary_reflects_animated_banner_and_sync_status() {
        let cosmetics = UserCosmetics {
            banner: Some("https://cdn.example.com/banner.gif".to_owned()),
            profile_effect_sku: Some(123),
            theme_colors: Some([0x112233, 0x445566]),
            ..Default::default()
        };
        let summary = build_cosmetics_summary(
            Some(&cosmetics),
            true,
            Some(&MediaHydration::Loading),
            true,
            None,
            None,
            true,
            false,
        );
        assert!(summary.has_banner);
        assert!(summary.banner_animated);
        assert!(summary.has_nameplate);
        assert!(summary.has_effect);
        assert!(!summary.has_frame);
        assert!(!summary.has_name_style);
        assert_eq!(summary.theme_colors, Some([0x112233, 0x445566]));
        assert_eq!(summary.synced_status.as_deref(), Some("Downloading…"));
        assert!(summary.editable);

        let muted = build_cosmetics_summary(
            Some(&cosmetics),
            false,
            None,
            false,
            None,
            None,
            false,
            true,
        );
        assert_eq!(muted.synced_status.as_deref(), Some("Hidden"));
    }
}
