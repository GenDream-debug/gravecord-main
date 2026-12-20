//! Shared pure-data contract for the Unlimited Private Soundboard, 1-click friend sharing,
//! and GPUI studio UI. Zero dependencies on `Root`, GPUI, or OS APIs so all modules share
//! identical types and backward-compatible `#[serde(default)]` schemas.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// `storage.json` key holding the persisted [`PrivateSoundLibrary`].
pub const PRIVATE_SOUNDBOARD_STORAGE_KEY: &str = "soundboard.private_library";

/// Subdirectory under `%LOCALAPPDATA%\gravecord\` storing private sound audio files.
pub const PRIVATE_SOUNDBOARD_DIR_NAME: &str = "private_soundboard";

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

/// Supported audio file extensions for import, drag-and-drop, and sharing.
pub const SUPPORTED_AUDIO_EXTENSIONS: &[&str] =
    &["mp3", "wav", "ogg", "opus", "flac", "m4a", "aac", "webm"];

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
}
