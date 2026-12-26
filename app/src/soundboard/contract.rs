//! Shared pure-data contract for the Unlimited Private Soundboard, 1-click friend sharing,
//! and GPUI studio UI. Zero dependencies on `Root`, GPUI, or OS APIs so all modules share
//! identical types and backward-compatible `#[serde(default)]` schemas.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// `storage.json` key holding the persisted [`PrivateSoundLibrary`].
pub const PRIVATE_SOUNDBOARD_STORAGE_KEY: &str = "soundboard.private_library";

/// Subdirectory under `%LOCALAPPDATA%\gravecord\` storing private sound audio files.
pub const PRIVATE_SOUNDBOARD_DIR_NAME: &str = "private_soundboard";

/// Subdirectory inside `private_soundboard/` holding independent Join/Leave Call audio snapshots.
pub const CALL_EVENTS_DIR_NAME: &str = "call_events";

/// Maximum duration of a preloaded call-event sound held in memory (60 s at 48 kHz mono).
pub const MAX_CALL_EVENT_PCM_SAMPLES: usize = 48_000 * 60;

/// Canonical stable identity for a local My Sounds entry in call-event slots.
pub fn local_sound_identity(id: &str) -> String {
    format!("local:{id}")
}

/// Which independent call-event sound slot is targeted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CallEventSlotKind {
    Join,
    Leave,
}

impl CallEventSlotKind {
    pub const ALL: [Self; 2] = [Self::Join, Self::Leave];

    pub const fn index(self) -> usize {
        match self {
            Self::Join => 0,
            Self::Leave => 1,
        }
    }

    pub const fn key(self) -> &'static str {
        match self {
            Self::Join => "join",
            Self::Leave => "leave",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Join => "Join Call",
            Self::Leave => "Leave Call",
        }
    }

    pub const fn badge(self) -> &'static str {
        match self {
            Self::Join => "JOIN",
            Self::Leave => "LEAVE",
        }
    }
}

/// Persists only stable public HTTPS URLs (never signed URLs, secrets, credentials, or local paths).
pub fn sanitize_public_source_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = super::online::validate_safe_https_url(trimmed).ok()?;
    let has_temp_param = parsed.query_pairs().any(|(k, _)| {
        let lower = k.to_ascii_lowercase();
        matches!(
            lower.as_str(),
            "sig"
                | "signature"
                | "expires"
                | "expire"
                | "exp"
                | "token"
                | "auth"
                | "key"
                | "x-amz-signature"
                | "x-amz-credential"
                | "x-amz-security-token"
                | "x-goog-signature"
                | "x-goog-credential"
        )
    });
    if has_temp_param {
        return None;
    }
    Some(parsed.to_string())
}

/// Configuration for one independent call-event sound slot (`join` or `leave`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CallEventSoundSlot {
    pub enabled: bool,
    pub sound_id: Option<String>,
    pub title: String,
    pub source_url: Option<String>,
    pub cached_file: Option<String>,
    pub duration_ms: u32,
    #[serde(default = "default_gain")]
    pub gain: f32,
}

impl Default for CallEventSoundSlot {
    fn default() -> Self {
        Self {
            enabled: false,
            sound_id: None,
            title: String::new(),
            source_url: None,
            cached_file: None,
            duration_ms: 0,
            gain: 1.0,
        }
    }
}

impl CallEventSoundSlot {
    /// True when the slot has both a stable identity and a validated cached filename.
    pub fn is_assigned(&self) -> bool {
        self.sound_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            && self
                .cached_file
                .as_deref()
                .is_some_and(super::store::is_safe_rel_filename)
    }

    /// True when this slot matches `identity` (e.g. `OnlineSoundItem::fingerprint()` or `local:<id>`).
    pub fn matches_identity(&self, identity: &str) -> bool {
        self.sound_id.as_deref() == Some(identity)
    }

    /// Clamps numeric fields, validates relative filenames and public URLs, and prevents empty slots from being enabled.
    pub fn sanitized(&mut self) {
        self.sound_id = self
            .sound_id
            .take()
            .map(|s| s.trim().chars().take(160).collect::<String>())
            .filter(|s| !s.is_empty());
        self.title = self.title.trim().chars().take(64).collect();
        self.source_url = self
            .source_url
            .take()
            .and_then(|u| sanitize_public_source_url(&u));
        self.cached_file = self
            .cached_file
            .take()
            .map(|f| f.trim().to_owned())
            .filter(|f| super::store::is_safe_rel_filename(f));
        self.gain = clean_f32(self.gain, 0.0, 2.0, 1.0);
        if !self.is_assigned() {
            self.enabled = false;
        }
    }
}

/// Per-friend custom local-monitor-only Join/Leave Call sound slots.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FriendCallEventSounds {
    #[serde(default, deserialize_with = "deserialize_resilient_call_event_slot")]
    pub join: CallEventSoundSlot,
    #[serde(default, deserialize_with = "deserialize_resilient_call_event_slot")]
    pub leave: CallEventSoundSlot,
    #[serde(default)]
    pub display_name: String,
}

impl FriendCallEventSounds {
    pub fn slot(&self, kind: CallEventSlotKind) -> &CallEventSoundSlot {
        match kind {
            CallEventSlotKind::Join => &self.join,
            CallEventSlotKind::Leave => &self.leave,
        }
    }

    pub fn slot_mut(&mut self, kind: CallEventSlotKind) -> &mut CallEventSoundSlot {
        match kind {
            CallEventSlotKind::Join => &mut self.join,
            CallEventSlotKind::Leave => &mut self.leave,
        }
    }

    pub fn sanitized(&mut self) {
        self.join.sanitized();
        self.leave.sanitized();
        self.display_name = self.display_name.trim().chars().take(64).collect();
    }

    pub fn is_empty(&self) -> bool {
        !self.join.is_assigned() && !self.leave.is_assigned()
    }
}

/// Independent Join Call and Leave Call sound slots stored under `soundboard.private_library`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CallEventSounds {
    #[serde(default, deserialize_with = "deserialize_resilient_call_event_slot")]
    pub join: CallEventSoundSlot,
    #[serde(default, deserialize_with = "deserialize_resilient_call_event_slot")]
    pub leave: CallEventSoundSlot,
    #[serde(default)]
    pub friend_overrides: std::collections::BTreeMap<String, FriendCallEventSounds>,
}

/// Alias kept for clarity across call-event configuration code.
#[allow(dead_code)]
pub type CallEventSoundsConfig = CallEventSounds;

impl CallEventSounds {
    pub fn slot(&self, kind: CallEventSlotKind) -> &CallEventSoundSlot {
        match kind {
            CallEventSlotKind::Join => &self.join,
            CallEventSlotKind::Leave => &self.leave,
        }
    }

    pub fn slot_mut(&mut self, kind: CallEventSlotKind) -> &mut CallEventSoundSlot {
        match kind {
            CallEventSlotKind::Join => &mut self.join,
            CallEventSlotKind::Leave => &mut self.leave,
        }
    }

    pub fn friend_slot(
        &self,
        user_id: u64,
        kind: CallEventSlotKind,
    ) -> Option<&CallEventSoundSlot> {
        let entry = self.friend_overrides.get(&user_id.to_string())?;
        let slot = entry.slot(kind);
        slot.is_assigned().then_some(slot)
    }

    pub fn set_friend_slot(
        &mut self,
        user_id: u64,
        display_name: String,
        kind: CallEventSlotKind,
        mut slot: CallEventSoundSlot,
    ) {
        slot.sanitized();
        let key = user_id.to_string();
        let entry = self.friend_overrides.entry(key).or_default();
        if !display_name.trim().is_empty() {
            entry.display_name = display_name.trim().chars().take(64).collect();
        }
        *entry.slot_mut(kind) = slot;
        if entry.is_empty() {
            self.friend_overrides.remove(&user_id.to_string());
        }
    }

    pub fn clear_friend_slot(&mut self, user_id: u64, kind: CallEventSlotKind) {
        let key = user_id.to_string();
        if let Some(entry) = self.friend_overrides.get_mut(&key) {
            *entry.slot_mut(kind) = CallEventSoundSlot::default();
            if entry.is_empty() {
                self.friend_overrides.remove(&key);
            }
        }
    }

    pub fn clear_friend(&mut self, user_id: u64) {
        self.friend_overrides.remove(&user_id.to_string());
    }

    pub fn sanitized(&mut self) {
        self.join.sanitized();
        self.leave.sanitized();
        self.friend_overrides.retain(|uid, entry| {
            let valid_uid = !uid.is_empty() && uid.bytes().all(|b| b.is_ascii_digit());
            if !valid_uid {
                return false;
            }
            entry.sanitized();
            !entry.is_empty()
        });
    }

    /// True when either self slot or any friend override references `filename` (case-insensitive).
    pub fn references_file(&self, filename: &str) -> bool {
        let target = filename.trim();
        if target.is_empty() {
            return false;
        }
        let slot_matches = |s: &CallEventSoundSlot| {
            s.cached_file
                .as_deref()
                .is_some_and(|f| f.eq_ignore_ascii_case(target))
        };
        slot_matches(&self.join)
            || slot_matches(&self.leave)
            || self
                .friend_overrides
                .values()
                .any(|f| slot_matches(&f.join) || slot_matches(&f.leave))
    }

    /// Returns `(join_badge, leave_badge)` where `Some(true)` = assigned & On, `Some(false)` = assigned & Off.
    pub fn badges_for_identity(&self, identity: &str) -> (Option<bool>, Option<bool>) {
        let join = self
            .join
            .matches_identity(identity)
            .then_some(self.join.enabled);
        let leave = self
            .leave
            .matches_identity(identity)
            .then_some(self.leave.enabled);
        (join, leave)
    }

    /// Returns `(join_badge, leave_badge)` matching either `local:<id>` or an optional online fingerprint.
    pub fn badges_for_private(
        &self,
        id: &str,
        fingerprint: Option<&str>,
    ) -> (Option<bool>, Option<bool>) {
        let local = local_sound_identity(id);
        let matches = |slot: &CallEventSoundSlot| {
            slot.matches_identity(&local) || fingerprint.is_some_and(|fp| slot.matches_identity(fp))
        };
        (
            matches(&self.join).then_some(self.join.enabled),
            matches(&self.leave).then_some(self.leave.enabled),
        )
    }
}

fn parse_resilient_call_event_slot(value: &serde_json::Value) -> CallEventSoundSlot {
    let Some(obj) = value.as_object() else {
        return CallEventSoundSlot::default();
    };
    let mut slot = CallEventSoundSlot::default();
    if let Some(v) = obj.get("enabled").and_then(serde_json::Value::as_bool) {
        slot.enabled = v;
    }
    if let Some(v) = obj.get("sound_id").and_then(serde_json::Value::as_str) {
        slot.sound_id = Some(v.to_owned());
    }
    if let Some(v) = obj.get("title").and_then(serde_json::Value::as_str) {
        slot.title = v.to_owned();
    }
    if let Some(v) = obj.get("source_url").and_then(serde_json::Value::as_str) {
        slot.source_url = Some(v.to_owned());
    }
    if let Some(v) = obj.get("cached_file").and_then(serde_json::Value::as_str) {
        slot.cached_file = Some(v.to_owned());
    }
    if let Some(v) = obj.get("duration_ms").and_then(serde_json::Value::as_u64) {
        slot.duration_ms = v.min(u32::MAX as u64) as u32;
    }
    if let Some(v) = obj.get("gain").and_then(serde_json::Value::as_f64) {
        slot.gain = clean_f32(v as f32, 0.0, 2.0, 1.0);
    }
    slot.sanitized();
    slot
}

fn deserialize_resilient_call_event_slot<'de, D>(
    deserializer: D,
) -> Result<CallEventSoundSlot, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer).unwrap_or(serde_json::Value::Null);
    Ok(parse_resilient_call_event_slot(&value))
}

fn parse_resilient_friend_overrides(
    value: Option<&serde_json::Value>,
) -> std::collections::BTreeMap<String, FriendCallEventSounds> {
    let mut out = std::collections::BTreeMap::new();
    let Some(map) = value.and_then(serde_json::Value::as_object) else {
        return out;
    };
    for (uid, raw) in map {
        if uid.is_empty() || !uid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Some(obj) = raw.as_object() else {
            continue;
        };
        let mut entry = FriendCallEventSounds {
            join: obj
                .get("join")
                .map(parse_resilient_call_event_slot)
                .unwrap_or_default(),
            leave: obj
                .get("leave")
                .map(parse_resilient_call_event_slot)
                .unwrap_or_default(),
            display_name: obj
                .get("display_name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        };
        entry.sanitized();
        if !entry.is_empty() {
            out.insert(uid.clone(), entry);
        }
    }
    out
}

fn deserialize_resilient_call_event_sounds<'de, D>(
    deserializer: D,
) -> Result<CallEventSounds, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer).unwrap_or(serde_json::Value::Null);
    let Some(obj) = value.as_object() else {
        return Ok(CallEventSounds::default());
    };
    let join = obj
        .get("join")
        .map(parse_resilient_call_event_slot)
        .unwrap_or_default();
    let leave = obj
        .get("leave")
        .map(parse_resilient_call_event_slot)
        .unwrap_or_default();
    let friend_overrides = parse_resilient_friend_overrides(obj.get("friend_overrides"));
    Ok(CallEventSounds {
        join,
        leave,
        friend_overrides,
    })
}

/// Sanitizes a raw `soundboard.private_library` JSON value so malformed `call_event_sounds`
/// fields never cause `get_typed_or_default` to discard the whole library.
pub fn isolate_library_json(mut value: serde_json::Value) -> serde_json::Value {
    let Some(obj) = value.as_object_mut() else {
        return value;
    };
    if let Some(raw_call_events) = obj.get("call_event_sounds") {
        let clean = match raw_call_events.as_object() {
            Some(ce) => CallEventSounds {
                join: ce
                    .get("join")
                    .map(parse_resilient_call_event_slot)
                    .unwrap_or_default(),
                leave: ce
                    .get("leave")
                    .map(parse_resilient_call_event_slot)
                    .unwrap_or_default(),
                friend_overrides: parse_resilient_friend_overrides(ce.get("friend_overrides")),
            },
            None => CallEventSounds::default(),
        };
        if let Ok(encoded) = serde_json::to_value(clean) {
            obj.insert("call_event_sounds".to_owned(), encoded);
        } else {
            obj.remove("call_event_sounds");
        }
    }
    value
}

/// Inline share token prefix embedded in Discord message content.
pub const SOUND_SHARE_PREFIX: &str = "gravecord-sound:v1:";

/// Maximum number of concurrent layered sounds in Overlap / Mix mode.
pub const MAX_CONCURRENT_SOUNDS: usize = 4;

/// Number of quantized waveform bars stored per private sound entry.
pub const WAVEFORM_BINS: usize = 64;

/// Number of quantized waveform bars embedded inside a compact share payload.
pub const SHARE_WAVEFORM_BINS: usize = 32;

/// Target upload ceiling (bytes) to stay safely under Discord's non-Nitro limit (~8 MiB).
pub const MAX_DISCORD_UPLOAD_BYTES: usize = 7_500_000;

/// Maximum downloaded shared audio size (bytes).
pub const MAX_SHARE_DOWNLOAD_BYTES: usize = 16 * 1024 * 1024;

/// Maximum downloaded online soundboard audio size (bytes).
pub const MAX_ONLINE_DOWNLOAD_BYTES: usize = 10 * 1024 * 1024;

/// Built-in quick category pills for the GIF-style Online Soundboard tab.
pub const ONLINE_CATEGORIES: &[&str] = &[
    "Trending",
    "New",
    "Italia",
    "Memes",
    "Games",
    "Anime",
    "Reactions",
    "SFX",
];

/// Default built-in categories shown in the Private Soundboard popout.
pub const DEFAULT_CATEGORIES: &[&str] = &["Memes", "Reactions", "Clips"];

/// Returns true for built-in protected categories (`"All"` and [`DEFAULT_CATEGORIES`]).
pub fn is_builtin_category(name: &str) -> bool {
    let clean = name.trim();
    clean.eq_ignore_ascii_case("All")
        || DEFAULT_CATEGORIES
            .iter()
            .any(|c| c.eq_ignore_ascii_case(clean))
}

/// Supported audio and video-clip file extensions for import, drag-and-drop, and sharing.
pub const SUPPORTED_AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "wav", "ogg", "opus", "flac", "m4a", "aac", "webm", "mp4", "m4v", "mov", "mkv",
];

/// Ten harmonious Discord-palette accent colors (`0xRRGGBB`).
pub const ACCENT_PALETTE: &[u32] = &[
    0x5865F2, // Blurple
    0x57F287, // Green
    0xFEE75C, // Yellow
    0xEB459E, // Fuchsia
    0xED4245, // Red
    0x3BA55D, // Emerald
    0xFAA61A, // Amber
    0x00B0F4, // Cyan
    0x9B59B6, // Purple
    0xE67E22, // Orange
];

/// Quick-pick emojis for the Sound Editor modal.
pub const QUICK_EMOJIS: &[&str] = &[
    "🔊", "😂", "🔥", "💀", "🎺", "🎉", "👏", "💥", "😱", "🚨", "🎵", "⚡", "🤣", "👀", "💎", "🎮",
];

/// Stable unique identifier for a private sound (UUID v4 string).
pub type PrivateSoundId = String;

/// Global hotkey combo matching `dc_hotkey::Part` (`[deviceType, code, platform]`).
pub type HotkeyCombo = Vec<[u32; 3]>;

/// Playback mixing mode for triggering private sounds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SoundboardMixMode {
    /// Smoothly fade-replace any active sound (~5 ms ramp).
    #[default]
    Replace,
    /// Layer up to [`MAX_CONCURRENT_SOUNDS`] sounds simultaneously.
    Overlap,
}

/// Active tab inside the unified Soundboard popout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SoundboardPopoutTab {
    #[default]
    MySounds,
    Online,
    Favorites,
    ServerSounds,
}

/// Concrete provider that supplied an [`OnlineSoundItem`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OnlineProviderKind {
    MyInstants,
    MyInstantsItaly,
    VoicemodTuna,
    SoundButtons,
    OnlineSoundboard,
    Guys,
    Guy,
}

impl OnlineProviderKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::MyInstants => "MyInstants",
            Self::MyInstantsItaly => "MyInstants IT",
            Self::VoicemodTuna => "Voicemod Tuna",
            Self::SoundButtons => "SoundButtons",
            Self::Guys => "SoundboardGuys",
            Self::Guy => "SoundboardGuy",
            Self::OnlineSoundboard => "Online-Soundboard",
        }
    }
}

/// Single sound entry returned by the isolated Online Soundboard search/trending engine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnlineSoundItem {
    /// Stable provider-prefixed identifier (e.g. `mi:vine-boom-sound-70972`, `tuna:...`, `sb:...`, `osb:1`).
    pub id: String,
    pub provider: OnlineProviderKind,
    pub title: String,
    pub category: String,
    pub author: Option<String>,
    pub accent_color: u32,
    /// Direct HTTPS audio URL (populated for direct-audio providers; empty for OSB signed-URL items).
    pub audio_url: String,
    /// Optional HTTPS POST endpoint used to resolve a short-lived signed audio URL (OSB).
    pub signed_url_endpoint: Option<String>,
    pub plays: Option<u64>,
    #[serde(default)]
    pub duration_ms: Option<u32>,
}

impl OnlineSoundItem {
    /// Canonical deduplication fingerprint saved in `PrivateSoundEntry::source_fingerprint`.
    pub fn fingerprint(&self) -> String {
        format!("online:{}", self.id)
    }
}

/// Paginated response returned by `crate::soundboard::online::fetch_online_sounds`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OnlineSearchResult {
    pub items: Vec<OnlineSoundItem>,
    pub page: u32,
    pub has_more: bool,
}

fn default_accent_color() -> u32 {
    ACCENT_PALETTE[0]
}

fn default_category() -> String {
    DEFAULT_CATEGORIES[0].to_owned()
}

fn default_gain() -> f32 {
    1.0
}

fn default_true() -> bool {
    true
}

fn default_categories() -> Vec<String> {
    DEFAULT_CATEGORIES.iter().map(|s| (*s).to_owned()).collect()
}

fn default_share_version() -> u8 {
    1
}

/// Formats milliseconds cleanly: `"--"` for `0`, `"0.Xs"` for sub-second clips,
/// and `M:SS` for `>= 1000 ms` (e.g. `720 -> "0.7s"`, `4200 -> "0:04"`, `65000 -> "1:05"`).
pub fn format_duration_ms(ms: u32) -> String {
    if ms == 0 {
        return "--".to_owned();
    }
    if ms < 1000 {
        let tenths = ((ms as f32) / 100.0).round() as u32;
        if tenths >= 10 {
            return "0:01".to_owned();
        }
        return format!("0.{}s", tenths.max(1));
    }
    let total_secs = ms / 1000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins}:{secs:02}")
}

/// Clamps a float to `[min, max]`, replacing non-finite values with `fallback`.
pub fn clean_f32(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

/// Persisted metadata for a single local Private Soundboard clip.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrivateSoundEntry {
    pub id: PrivateSoundId,
    pub name: String,
    pub emoji: Option<String>,
    #[serde(default = "default_accent_color")]
    pub accent_color: u32,
    #[serde(default = "default_category")]
    pub category: String,
    /// Relative filename inside `%LOCALAPPDATA%\gravecord\private_soundboard\` (no directory segments).
    pub file_rel_path: String,
    pub duration_ms: u32,
    pub trim_start_ms: u32,
    pub trim_end_ms: Option<u32>,
    pub fade_in_ms: u16,
    pub fade_out_ms: u16,
    #[serde(default = "default_gain")]
    pub gain: f32,
    #[serde(default = "default_true")]
    pub auto_normalize: bool,
    #[serde(default = "default_gain")]
    pub norm_gain: f32,
    pub loop_enabled: bool,
    pub favorite: bool,
    pub hotkey: Option<HotkeyCombo>,
    pub waveform_peaks: Vec<u8>,
    pub shared_by: Option<String>,
    pub source_fingerprint: Option<String>,
    pub created_at: u64,
}

impl Default for PrivateSoundEntry {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: "Untitled Sound".to_owned(),
            emoji: Some("🔊".to_owned()),
            accent_color: default_accent_color(),
            category: default_category(),
            file_rel_path: String::new(),
            duration_ms: 0,
            trim_start_ms: 0,
            trim_end_ms: None,
            fade_in_ms: 0,
            fade_out_ms: 0,
            gain: 1.0,
            auto_normalize: true,
            norm_gain: 1.0,
            loop_enabled: false,
            favorite: false,
            hotkey: None,
            waveform_peaks: Vec::new(),
            shared_by: None,
            source_fingerprint: None,
            created_at: 0,
        }
    }
}

impl PrivateSoundEntry {
    /// Returns `(start_ms, end_ms)` clamped to `duration_ms`.
    pub fn effective_trim_bounds(&self) -> (u32, u32) {
        let total = self.duration_ms;
        if total == 0 {
            return (0, 0);
        }
        let start = self.trim_start_ms.min(total.saturating_sub(1));
        let end = self
            .trim_end_ms
            .unwrap_or(total)
            .clamp(start.saturating_add(1).min(total), total);
        (start, end)
    }

    /// Playable duration in milliseconds after applying trim bounds.
    pub fn effective_duration_ms(&self) -> u32 {
        let (start, end) = self.effective_trim_bounds();
        end.saturating_sub(start)
    }

    /// Combined playback gain (`user gain * auto-norm gain`), clamped to `[0.0, 2.0]`.
    pub fn effective_gain(&self) -> f32 {
        let user = clean_f32(self.gain, 0.0, 2.0, 1.0);
        let norm = if self.auto_normalize {
            clean_f32(self.norm_gain, 0.25, 2.0, 1.0)
        } else {
            1.0
        };
        (user * norm).clamp(0.0, 2.0)
    }

    /// Normalizes all numeric fields and strings in place after deserialization or edit.
    pub fn sanitized(&mut self) {
        self.name = self.name.trim().chars().take(64).collect();
        if self.name.is_empty() {
            self.name = "Untitled Sound".to_owned();
        }
        self.category = self.category.trim().chars().take(32).collect();
        if self.category.is_empty()
            || self.category.eq_ignore_ascii_case("Search")
            || self.category.eq_ignore_ascii_case("Trending")
            || self.category.eq_ignore_ascii_case("All")
        {
            self.category = default_category();
        }
        self.accent_color &= 0x00FF_FFFF;
        if self.accent_color == 0 {
            self.accent_color = default_accent_color();
        }
        self.gain = clean_f32(self.gain, 0.0, 2.0, 1.0);
        self.norm_gain = clean_f32(self.norm_gain, 0.25, 2.0, 1.0);
        self.fade_in_ms = self.fade_in_ms.min(500);
        self.fade_out_ms = self.fade_out_ms.min(500);
        if self.duration_ms > 0 {
            let (start, end) = self.effective_trim_bounds();
            self.trim_start_ms = start;
            self.trim_end_ms = if end >= self.duration_ms {
                None
            } else {
                Some(end)
            };
        }
        if self.waveform_peaks.len() > WAVEFORM_BINS {
            self.waveform_peaks.truncate(WAVEFORM_BINS);
        }
        if let Some(emoji) = self.emoji.as_mut() {
            let trimmed: String = emoji.trim().chars().take(8).collect();
            if trimmed.is_empty() {
                self.emoji = None;
            } else {
                *emoji = trimmed;
            }
        }
    }
}

/// Persisted Private Soundboard library stored in `storage.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrivateSoundLibrary {
    #[serde(default = "default_categories")]
    pub categories: Vec<String>,
    pub mix_mode: SoundboardMixMode,
    #[serde(default = "default_true")]
    pub global_hotkeys_enabled: bool,
    pub stop_all_hotkey: Option<HotkeyCombo>,
    #[serde(default = "default_gain")]
    pub tx_volume: f32,
    #[serde(default = "default_gain")]
    pub monitor_volume: f32,
    pub monitor_muted: bool,
    pub last_tab: SoundboardPopoutTab,
    pub sounds: Vec<PrivateSoundEntry>,
    #[serde(default, deserialize_with = "deserialize_resilient_call_event_sounds")]
    pub call_event_sounds: CallEventSounds,
}

impl Default for PrivateSoundLibrary {
    fn default() -> Self {
        Self {
            categories: default_categories(),
            mix_mode: SoundboardMixMode::Replace,
            global_hotkeys_enabled: true,
            stop_all_hotkey: None,
            tx_volume: 1.0,
            monitor_volume: 1.0,
            monitor_muted: false,
            last_tab: SoundboardPopoutTab::MySounds,
            sounds: Vec::new(),
            call_event_sounds: CallEventSounds::default(),
        }
    }
}

impl PrivateSoundLibrary {
    /// Ensures default categories exist, clamps mixer volumes, and sanitizes all entries.
    pub fn sanitized(&mut self) {
        self.tx_volume = clean_f32(self.tx_volume, 0.0, 1.0, 1.0);
        self.monitor_volume = clean_f32(self.monitor_volume, 0.0, 1.0, 1.0);
        if self.categories.is_empty() {
            self.categories = default_categories();
        } else {
            let mut deduped = Vec::with_capacity(self.categories.len());
            for raw in self.categories.drain(..) {
                let clean: String = raw.trim().chars().take(32).collect();
                if !clean.is_empty()
                    && !clean.eq_ignore_ascii_case("All")
                    && !clean.eq_ignore_ascii_case("Search")
                    && !deduped
                        .iter()
                        .any(|c: &String| c.eq_ignore_ascii_case(&clean))
                {
                    deduped.push(clean);
                }
            }
            if deduped.is_empty() {
                deduped = default_categories();
            }
            self.categories = deduped;
        }
        for sound in &mut self.sounds {
            sound.sanitized();
        }
        self.call_event_sounds.sanitized();
    }

    /// Finds a sound entry by its id.
    pub fn find(&self, id: &str) -> Option<&PrivateSoundEntry> {
        self.sounds.iter().find(|s| s.id == id)
    }

    /// Finds a mutable sound entry by its id.
    pub fn find_mut(&mut self, id: &str) -> Option<&mut PrivateSoundEntry> {
        self.sounds.iter_mut().find(|s| s.id == id)
    }
}

/// Telemetry for one actively playing sound layer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ActiveSoundTelemetry {
    pub sound_id: PrivateSoundId,
    pub name: String,
    /// Normalized playback progress in `0.0..=1.0`.
    pub progress: f32,
    pub looping: bool,
    pub is_tx: bool,
    pub is_loading: bool,
}

/// Lightweight playback snapshot passed to GPUI tiles, mixer bar, and voice panel pill.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SoundboardPlaybackSnapshot {
    pub active: Vec<ActiveSoundTelemetry>,
    pub preview_active: bool,
    pub preview_sound_id: Option<PrivateSoundId>,
    pub preview_name: Option<String>,
    pub preview_progress: f32,
}

impl SoundboardPlaybackSnapshot {
    /// Returns true if `id` is currently transmitting in call or previewing locally.
    pub fn is_playing(&self, id: &str) -> bool {
        self.active.iter().any(|a| a.sound_id == id)
            || (self.preview_active && self.preview_sound_id.as_deref() == Some(id))
    }

    /// Returns true if `id` is currently decoding or downloading before playback begins.
    pub fn is_loading(&self, id: &str) -> bool {
        self.active.iter().any(|a| a.sound_id == id && a.is_loading)
    }

    /// Returns normalized progress (`0.0..=1.0`) for `id` if active or previewing.
    pub fn progress_of(&self, id: &str) -> Option<f32> {
        if let Some(a) = self.active.iter().find(|a| a.sound_id == id) {
            return Some(a.progress.clamp(0.0, 1.0));
        }
        if self.preview_active && self.preview_sound_id.as_deref() == Some(id) {
            return Some(self.preview_progress.clamp(0.0, 1.0));
        }
        None
    }

    /// Returns normalized progress (`0.0..=1.0`) for the primary active sound or preview.
    pub fn primary_progress(&self) -> f32 {
        if let Some(first) = self.active.first() {
            first.progress.clamp(0.0, 1.0)
        } else if self.preview_active {
            self.preview_progress.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// Returns true if any call sound or local preview is currently playing.
    pub fn any_active(&self) -> bool {
        !self.active.is_empty() || self.preview_active
    }

    /// Returns true if any in-call TX sound is currently playing.
    pub fn any_tx_active(&self) -> bool {
        self.active.iter().any(|a| a.is_tx)
    }

    /// Human-readable short label for the Now Playing ticker / Stop pill.
    pub fn now_playing_label(&self) -> Option<String> {
        if self.active.len() > 1 {
            let first_name = self.active[0].name.trim();
            if first_name.is_empty() {
                Some(format!("{} sounds", self.active.len()))
            } else {
                Some(format!("{} (+{} more)", first_name, self.active.len() - 1))
            }
        } else if let Some(first) = self.active.first() {
            let trimmed = first.name.trim();
            Some(if trimmed.is_empty() {
                "Sound".to_owned()
            } else {
                trimmed.to_owned()
            })
        } else if self.preview_active {
            Some(
                self.preview_name
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "Preview".to_owned()),
            )
        } else {
            None
        }
    }
}

/// Compact share payload encoded inside `gravecord-sound:v1:<base64url-json>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundSharePayload {
    #[serde(default = "default_share_version")]
    pub v: u8,
    pub name: String,
    pub emoji: Option<String>,
    #[serde(default = "default_accent_color")]
    pub accent_color: u32,
    #[serde(default = "default_category")]
    pub category: String,
    pub duration_ms: u32,
    pub trim_start_ms: u32,
    pub trim_end_ms: Option<u32>,
    pub fade_in_ms: u16,
    pub fade_out_ms: u16,
    #[serde(default = "default_gain")]
    pub gain: f32,
    #[serde(default = "default_true")]
    pub auto_normalize: bool,
    #[serde(default = "default_gain")]
    pub norm_gain: f32,
    pub waveform_peaks: Vec<u8>,
    #[serde(default = "default_true")]
    pub audio_from_attachment: bool,
    pub fingerprint: Option<String>,
}

impl Default for SoundSharePayload {
    fn default() -> Self {
        Self {
            v: 1,
            name: "Shared Sound".to_owned(),
            emoji: Some("🔊".to_owned()),
            accent_color: default_accent_color(),
            category: default_category(),
            duration_ms: 0,
            trim_start_ms: 0,
            trim_end_ms: None,
            fade_in_ms: 0,
            fade_out_ms: 0,
            gain: 1.0,
            auto_normalize: true,
            norm_gain: 1.0,
            waveform_peaks: Vec::new(),
            audio_from_attachment: true,
            fingerprint: None,
        }
    }
}

/// Editable fields emitted by the Sound Editor & Waveform Trimmer modal on Save.
#[derive(Clone, Debug, PartialEq)]
pub struct PrivateSoundEditDraft {
    pub id: PrivateSoundId,
    pub name: String,
    pub emoji: Option<String>,
    pub accent_color: u32,
    pub category: String,
    pub trim_start_ms: u32,
    pub trim_end_ms: Option<u32>,
    pub fade_in_ms: u16,
    pub fade_out_ms: u16,
    pub gain: f32,
    pub auto_normalize: bool,
    pub loop_enabled: bool,
    pub hotkey: Option<HotkeyCombo>,
}

/// Active drag target for reusable Soundboard sliders and waveform trim handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SoundboardDragTarget {
    TxVolume,
    MonitorVolume,
    EditorGain,
    EditorFadeIn,
    EditorFadeOut,
    TrimmerStart,
    TrimmerEnd,
}

/// Unified action enum emitted by all Private Soundboard GPUI components.
#[derive(Clone, Debug, PartialEq)]
pub enum SoundboardUiAction {
    PlayInCall(PrivateSoundId),
    PreviewLocal(PrivateSoundId),
    PreviewSelection {
        id: PrivateSoundId,
        trim_start_ms: u32,
        trim_end_ms: Option<u32>,
        fade_in_ms: u16,
        fade_out_ms: u16,
        gain: f32,
        auto_normalize: bool,
    },
    TestInCallSelection {
        id: PrivateSoundId,
        trim_start_ms: u32,
        trim_end_ms: Option<u32>,
        fade_in_ms: u16,
        fade_out_ms: u16,
        gain: f32,
        auto_normalize: bool,
    },
    StopPreview,
    BeginDrag {
        target: SoundboardDragTarget,
        ratio: f32,
    },
    StopSound(PrivateSoundId),
    StopAll,
    OnlineSetCategory(String),
    OnlineLoadMore,
    OnlineRetry,
    OnlineClearSearch,
    ClearPrivateSearch,
    OnlinePlayInCall(OnlineSoundItem),
    OnlinePreviewLocal(OnlineSoundItem),
    OnlineSaveToLibrary(OnlineSoundItem),
    OpenEditor(PrivateSoundId),
    CloseEditor,
    ShareToCurrentChat(PrivateSoundId),
    OpenSharePicker(PrivateSoundId),
    ShareToChannel {
        sound_id: PrivateSoundId,
        channel_id: u64,
    },
    CloseSharePicker,
    ToggleFavorite(PrivateSoundId),
    ImportFiles(Vec<PathBuf>),
    OpenImportDialog,
    CleanOrphans,
    Delete(PrivateSoundId),
    Duplicate(PrivateSoundId),
    MoveCategory {
        id: PrivateSoundId,
        category: String,
    },
    SelectCategory(String),
    StartAddCategory,
    AddCategory(String),
    CancelAddCategory,
    DeleteCategory(String),
    StartRenameCategory(String),
    RenameCategory {
        old_name: String,
        new_name: String,
    },
    CancelRenameCategory,
    ToggleCallSoundsExpanded,
    ToggleOnlineCallSoundsExpanded,
    ToggleFriendSoundsExpanded,
    OpenFriendSoundPicker {
        user_id: u64,
        display_name: String,
    },
    PreviewFriendCallEvent {
        user_id: u64,
        slot: CallEventSlotKind,
    },
    ClearFriendCallEvent {
        user_id: u64,
        slot: Option<CallEventSlotKind>,
    },
    ImportPackDialog,
    ExportFile(PrivateSoundId),
    SaveEdit(PrivateSoundEditDraft),
    SetMixMode(SoundboardMixMode),
    SetGlobalHotkeysEnabled(bool),
    SetTxVolume(f32),
    SetMonitorVolume(f32),
    ToggleMonitorMute,
    SelectTab(SoundboardPopoutTab),
    OpenContextMenu {
        id: PrivateSoundId,
        position: (f32, f32),
    },
    SetCallEventFromOnline {
        slot: CallEventSlotKind,
        item: OnlineSoundItem,
    },
    SetCallEventFromPrivate {
        slot: CallEventSlotKind,
        sound_id: PrivateSoundId,
    },
    ToggleCallEvent {
        slot: CallEventSlotKind,
    },
    PreviewCallEvent {
        slot: CallEventSlotKind,
    },
    ClearCallEvent {
        slot: CallEventSlotKind,
    },
    ToggleMicRecord,
    ShareCategoryPack(String),
    ExportCategoryPack(String),
    ToggleDuckFriends,
    ToggleDuckSbOnMic,
}

#[cfg(test)]
mod call_event_contract_tests {
    use super::*;

    #[test]
    fn legacy_library_json_defaults_call_event_slots_with_gain_one() {
        let raw = serde_json::json!({
            "schema_version": 1,
            "categories": ["Memes", "SFX"],
            "tx_volume": 0.72,
            "monitor_volume": 0.45,
            "sounds": []
        });
        let lib: PrivateSoundLibrary =
            serde_json::from_value(isolate_library_json(raw)).expect("valid legacy library json");
        assert_eq!(lib.categories, vec!["Memes", "SFX"]);
        assert!((lib.tx_volume - 0.72).abs() < 1e-4);
        assert!((lib.monitor_volume - 0.45).abs() < 1e-4);
        assert!(!lib.call_event_sounds.join.enabled);
        assert_eq!(lib.call_event_sounds.join.sound_id, None);
        assert_eq!(lib.call_event_sounds.join.gain, 1.0);
        assert!(!lib.call_event_sounds.leave.enabled);
        assert_eq!(lib.call_event_sounds.leave.gain, 1.0);
    }

    #[test]
    fn malformed_join_slot_preserves_leave_slot_and_library_settings() {
        let raw = serde_json::json!({
            "categories": ["Custom"],
            "tx_volume": 0.8,
            "monitor_muted": true,
            "call_event_sounds": {
                "join": {
                    "enabled": "not-a-bool",
                    "gain": "loud",
                    "duration_ms": -5
                },
                "leave": {
                    "enabled": true,
                    "sound_id": "online:abc",
                    "title": "Bye",
                    "source_url": "https://example.com/bye.mp3",
                    "cached_file": "leave-123.wav",
                    "duration_ms": 1200,
                    "gain": 0.65
                }
            }
        });
        let lib: PrivateSoundLibrary = serde_json::from_value(isolate_library_json(raw))
            .expect("valid library json with malformed join slot");
        assert_eq!(lib.categories, vec!["Custom"]);
        assert!((lib.tx_volume - 0.8).abs() < 1e-4);
        assert!(lib.monitor_muted);
        assert!(!lib.call_event_sounds.join.enabled);
        assert_eq!(lib.call_event_sounds.join.gain, 1.0);
        assert!(lib.call_event_sounds.leave.enabled);
        assert_eq!(
            lib.call_event_sounds.leave.sound_id.as_deref(),
            Some("online:abc")
        );
        assert_eq!(lib.call_event_sounds.leave.title, "Bye");
        assert_eq!(lib.call_event_sounds.leave.duration_ms, 1200);
        assert!((lib.call_event_sounds.leave.gain - 0.65).abs() < 1e-4);
    }

    #[test]
    fn sanitize_public_source_url_rejects_http_local_and_signed_urls() {
        assert_eq!(
            sanitize_public_source_url("https://cdn.example.com/a.mp3"),
            Some("https://cdn.example.com/a.mp3".to_owned())
        );
        assert_eq!(
            sanitize_public_source_url("http://cdn.example.com/a.mp3"),
            None
        );
        assert_eq!(
            sanitize_public_source_url("C:\\Users\\test\\sound.wav"),
            None
        );
        assert_eq!(
            sanitize_public_source_url("https://cdn.example.com/a.mp3?X-Amz-Signature=deadbeef"),
            None
        );
        assert_eq!(
            sanitize_public_source_url("https://cdn.example.com/a.mp3?token=secret"),
            None
        );
        assert_eq!(
            sanitize_public_source_url("https://cdn.example.com/a.mp3?Expires=12345"),
            None
        );
    }

    #[test]
    fn call_event_badges_match_shared_and_local_identities() {
        let mut sounds = CallEventSounds::default();
        sounds.join.sound_id = Some(local_sound_identity("abc"));
        sounds.join.enabled = true;
        sounds.leave.sound_id = Some(local_sound_identity("abc"));
        sounds.leave.enabled = false;
        assert_eq!(
            sounds.badges_for_identity(&local_sound_identity("abc")),
            (Some(true), Some(false))
        );
        assert_eq!(sounds.badges_for_identity("online:xyz"), (None, None));
    }
}
