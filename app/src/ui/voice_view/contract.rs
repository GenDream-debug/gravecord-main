//! Shared read-only view-model contract for Focused Participant Showcase, Unified Smart Strip,
//! and Cached Lazy Profile/Presence Data Provider.
//!
//! Pure types and deterministic helpers live here so `showcase`, `chrome`, and `data_provider`
//! can compile independently against the same contract without circular dependencies.

use dc_state::Id;
use gpui::{Rgba, SharedString, rgb, rgba};
use std::sync::Arc;

/// Ambient backdrop colors derived strictly from theme/accent/fallback colors.
/// Never sampled from animated banner pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct AmbientPalette {
    pub(super) top: Rgba,
    pub(super) bottom: Rgba,
    pub(super) accent: Rgba,
    pub(super) rim: Rgba,
}

impl Default for AmbientPalette {
    fn default() -> Self {
        Self {
            top: rgb(0x0E1015),
            bottom: rgb(0x13161F),
            accent: rgb(0x5865F2),
            rim: rgba(0xFFFFFF1F),
        }
    }
}

fn unpack_rgb(hex: u32) -> (f32, f32, f32) {
    (
        ((hex >> 16) & 0xFF) as f32 / 255.0,
        ((hex >> 8) & 0xFF) as f32 / 255.0,
        (hex & 0xFF) as f32 / 255.0,
    )
}

fn mix_rgb(base: u32, tint: u32, weight: f32) -> Rgba {
    let w = weight.clamp(0.0, 1.0);
    let (br, bg, bb) = unpack_rgb(base);
    let (tr, tg, tb) = unpack_rgb(tint);
    Rgba {
        r: br + (tr - br) * w,
        g: bg + (tg - bg) * w,
        b: bb + (tb - bb) * w,
        a: 1.0,
    }
}

fn with_alpha(hex: u32, alpha: f32) -> Rgba {
    let (r, g, b) = unpack_rgb(hex);
    Rgba {
        r,
        g,
        b,
        a: alpha.clamp(0.0, 1.0),
    }
}

/// Derives a dark, high-contrast ambient palette strictly from static theme/accent/fallback RGBs.
/// Falls back to deep slate `#0E1015` -> `#13161F` when no theme or accent is available.
pub(super) fn derive_ambient_palette(
    theme_colors: Option<[u32; 2]>,
    accent_color: Option<u32>,
    fallback_rgb: Option<u32>,
) -> AmbientPalette {
    const BASE_TOP: u32 = 0x0E1015;
    const BASE_BOTTOM: u32 = 0x13161F;
    const DEFAULT_ACCENT: u32 = 0x5865F2;

    match (theme_colors, accent_color, fallback_rgb) {
        (Some([primary, secondary]), _, _) => AmbientPalette {
            top: mix_rgb(BASE_TOP, primary, 0.24),
            bottom: mix_rgb(BASE_BOTTOM, secondary, 0.28),
            accent: with_alpha(primary, 1.0),
            rim: with_alpha(primary, 0.30),
        },
        (None, Some(accent), _) => AmbientPalette {
            top: mix_rgb(BASE_TOP, accent, 0.20),
            bottom: mix_rgb(BASE_BOTTOM, accent, 0.14),
            accent: with_alpha(accent, 1.0),
            rim: with_alpha(accent, 0.28),
        },
        (None, None, Some(fallback)) => AmbientPalette {
            top: mix_rgb(BASE_TOP, fallback, 0.16),
            bottom: mix_rgb(BASE_BOTTOM, fallback, 0.10),
            accent: with_alpha(fallback, 1.0),
            rim: rgba(0xFFFFFF22),
        },
        (None, None, None) => AmbientPalette {
            top: rgb(BASE_TOP),
            bottom: rgb(BASE_BOTTOM),
            accent: with_alpha(DEFAULT_ACCENT, 1.0),
            rim: rgba(0xFFFFFF1F),
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RoleChip {
    pub(super) id: Id,
    pub(super) name: SharedString,
    pub(super) color: Option<u32>,
    pub(super) position: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BadgeChip {
    pub(super) id: SharedString,
    pub(super) label: SharedString,
    pub(super) icon_name: Option<SharedString>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ActivityKind {
    Playing,
    Listening,
    Streaming,
    Watching,
    Competing,
    Custom,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ActivitySnapshot {
    pub(super) kind: ActivityKind,
    pub(super) name: SharedString,
    pub(super) details: Option<SharedString>,
    pub(super) state: Option<SharedString>,
    pub(super) started_ms: Option<u64>,
    pub(super) artwork_url: Option<SharedString>,
    pub(super) is_spotify: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct StreamSnapshot {
    pub(super) active: bool,
    pub(super) watching: bool,
    pub(super) ended: bool,
    pub(super) hidden: bool,
    pub(super) quality_label: Option<SharedString>,
    pub(super) app_name: Option<SharedString>,
    pub(super) viewer_count: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct AudioSnapshot {
    pub(super) is_me: bool,
    pub(super) muted: bool,
    pub(super) deafened: bool,
    pub(super) self_mute: bool,
    pub(super) self_deaf: bool,
    pub(super) local_mute: bool,
    pub(super) speaking: bool,
    pub(super) playing_soundboard: bool,
    pub(super) camera_on: bool,
    pub(super) volume_factor: f32,
    pub(super) volume_max_percent: u32,
    pub(super) auto_level: bool,
    pub(super) dsp_mode_label: Option<SharedString>,
    pub(super) call_duration_secs: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct CosmeticsSummary {
    pub(super) has_banner: bool,
    pub(super) banner_animated: bool,
    pub(super) has_nameplate: bool,
    pub(super) has_effect: bool,
    pub(super) has_frame: bool,
    pub(super) has_name_style: bool,
    pub(super) theme_colors: Option<[u32; 2]>,
    pub(super) synced_status: Option<SharedString>,
    pub(super) editable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VoiceActivityState {
    Idle,
    Speaking,
    Soundboard,
    SpeakingAndSoundboard,
    Muted,
    LocallyMuted,
    Deafened,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ReceivedVoiceQuality {
    pub(super) jitter_ms: f32,
    pub(super) packets_lost: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MediaStreamStats {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) fps: u32,
    pub(super) outbound: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ParticipantLiveStats {
    pub(super) time_in_channel_secs: Option<u64>,
    pub(super) voice_activity: VoiceActivityState,
    pub(super) received_voice: Option<ReceivedVoiceQuality>,
    pub(super) camera: Option<MediaStreamStats>,
    pub(super) screen_share: Option<MediaStreamStats>,
}

impl Default for ParticipantLiveStats {
    fn default() -> Self {
        Self {
            time_in_channel_secs: None,
            voice_activity: VoiceActivityState::Idle,
            received_voice: None,
            camera: None,
            screen_share: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct FocusedParticipantData {
    pub(super) user_id: Id,
    pub(super) guild_id: Option<Id>,
    pub(super) channel_id: Id,
    pub(super) is_me: bool,
    pub(super) display_name: SharedString,
    pub(super) username: SharedString,
    pub(super) pronouns: Option<SharedString>,
    pub(super) guild_tag: Option<SharedString>,
    pub(super) guild_tag_badge_url: Option<SharedString>,
    pub(super) presence_status: SharedString,
    pub(super) custom_status_text: Option<SharedString>,
    pub(super) custom_status_emoji: Option<SharedString>,
    pub(super) bio: Option<SharedString>,
    pub(super) bio_loading: bool,
    pub(super) joined_at_label: Option<SharedString>,
    pub(super) roles: Arc<[RoleChip]>,
    pub(super) badges: Arc<[BadgeChip]>,
    pub(super) activity: Option<ActivitySnapshot>,
    pub(super) stream: StreamSnapshot,
    pub(super) audio: AudioSnapshot,
    pub(super) live_stats: ParticipantLiveStats,
    pub(super) cosmetics: CosmeticsSummary,
    pub(super) ambient: AmbientPalette,
}

/// Determines which bottom strip variant renders under a focused view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StripMode {
    /// Alone in voice (`<= 1` user): render a compact Invite/Activity bar instead of a duplicate self-chip.
    CompactActionBar,
    /// `2+` users: render the horizontal participant switcher dock.
    ParticipantDock,
}

pub(super) fn strip_mode_for(user_count: usize) -> StripMode {
    if user_count <= 1 {
        StripMode::CompactActionBar
    } else {
        StripMode::ParticipantDock
    }
}

/// Splits a sorted role list into `(visible, overflow_count)`.
pub(super) fn truncate_roles(roles: &[RoleChip], max_visible: usize) -> (&[RoleChip], usize) {
    let take = roles.len().min(max_visible);
    (&roles[..take], roles.len() - take)
}

/// Formats an elapsed duration in seconds as `MM:SS` or `H:MM:SS`.
pub(super) fn format_elapsed(secs: u64) -> String {
    let hours = secs / 3600;
    let minutes = (secs % 3600) / 60;
    let seconds = secs % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

/// Derives the participant's voice activity state, keeping soundboard playback distinct from speech.
pub(super) fn voice_activity_state(audio: &AudioSnapshot) -> VoiceActivityState {
    match (audio.speaking, audio.playing_soundboard) {
        (true, true) => VoiceActivityState::SpeakingAndSoundboard,
        (true, false) => VoiceActivityState::Speaking,
        (false, true) => VoiceActivityState::Soundboard,
        (false, false) => {
            if audio.deafened || audio.self_deaf {
                VoiceActivityState::Deafened
            } else if audio.local_mute {
                VoiceActivityState::LocallyMuted
            } else if audio.muted || audio.self_mute {
                VoiceActivityState::Muted
            } else {
                VoiceActivityState::Idle
            }
        }
    }
}

/// Computes elapsed time in channel from a member's own `VoiceState.connected_at` (Unix seconds).
/// Rejects unset/zero or invalid future timestamps (> now + 5s) and preserves a measured `0`.
pub(super) fn member_time_in_channel_secs(
    connected_at_unix_secs: Option<u64>,
    now_unix_secs: u64,
    permitted: bool,
) -> Option<u64> {
    if !permitted {
        return None;
    }
    let connected = connected_at_unix_secs?;
    if connected == 0 || connected > now_unix_secs.saturating_add(5) {
        return None;
    }
    Some(now_unix_secs.saturating_sub(connected))
}

/// Formats measured audio jitter in milliseconds, preserving `0.0 ms`.
pub(super) fn format_jitter_ms(jitter_ms: f32) -> String {
    let clamped = if jitter_ms.is_finite() && jitter_ms >= 0. {
        jitter_ms
    } else {
        0.
    };
    format!("{clamped:.1} ms")
}

/// Formats measured video resolution and FPS, preserving a measured `0 fps`.
pub(super) fn format_resolution_fps_measured(width: u32, height: u32, fps: u32) -> String {
    format!("{width}×{height} · {fps} fps")
}

/// Formats an optional custom status emoji + text cleanly.
pub(super) fn format_custom_status(emoji: Option<&str>, text: Option<&str>) -> Option<String> {
    let emoji = emoji.map(str::trim).filter(|s| !s.is_empty());
    let text = text.map(str::trim).filter(|s| !s.is_empty());
    match (emoji, text) {
        (Some(e), Some(t)) => Some(format!("{e} {t}")),
        (Some(e), None) => Some(e.to_owned()),
        (None, Some(t)) => Some(t.to_owned()),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambient_palette_defaults_to_deep_slate() {
        let p = derive_ambient_palette(None, None, None);
        assert_eq!(p.top, rgb(0x0E1015));
        assert_eq!(p.bottom, rgb(0x13161F));
    }

    #[test]
    fn ambient_palette_prefers_theme_over_accent_and_fallback() {
        let from_theme =
            derive_ambient_palette(Some([0xFF0000, 0x0000FF]), Some(0x00FF00), Some(0x112233));
        let from_accent = derive_ambient_palette(None, Some(0x00FF00), Some(0x112233));
        let from_fallback = derive_ambient_palette(None, None, Some(0x112233));
        assert_ne!(from_theme.top, from_accent.top);
        assert_ne!(from_accent.top, from_fallback.top);
        assert_eq!(from_theme.accent.r, 1.0);
        assert_eq!(from_theme.accent.g, 0.0);
    }

    #[test]
    fn strip_mode_suppresses_duplicate_self_chip() {
        assert_eq!(strip_mode_for(0), StripMode::CompactActionBar);
        assert_eq!(strip_mode_for(1), StripMode::CompactActionBar);
        assert_eq!(strip_mode_for(2), StripMode::ParticipantDock);
        assert_eq!(strip_mode_for(10), StripMode::ParticipantDock);
    }

    #[test]
    fn truncate_roles_returns_overflow_count() {
        let roles: Vec<RoleChip> = (0..5)
            .map(|i| RoleChip {
                id: i,
                name: SharedString::from(format!("Role {i}")),
                color: None,
                position: i as i32,
            })
            .collect();
        let (vis, extra) = truncate_roles(&roles, 3);
        assert_eq!(vis.len(), 3);
        assert_eq!(extra, 2);
        let (vis_all, extra_none) = truncate_roles(&roles, 10);
        assert_eq!(vis_all.len(), 5);
        assert_eq!(extra_none, 0);
    }

    #[test]
    fn format_elapsed_and_custom_status() {
        assert_eq!(format_elapsed(5), "00:05");
        assert_eq!(format_elapsed(125), "02:05");
        assert_eq!(format_elapsed(3661), "1:01:01");
        assert_eq!(
            format_custom_status(Some("🔥"), Some("Chilling")).as_deref(),
            Some("🔥 Chilling")
        );
        assert_eq!(
            format_custom_status(Some("  "), Some("Busy")).as_deref(),
            Some("Busy")
        );
        assert_eq!(
            format_custom_status(Some("🎧"), None).as_deref(),
            Some("🎧")
        );
        assert_eq!(format_custom_status(Some(""), Some("   ")), None);
    }

    #[test]
    fn live_stat_helpers_preserve_zeroes_and_separate_soundboard_from_speech() {
        let base = AudioSnapshot {
            is_me: false,
            muted: false,
            deafened: false,
            self_mute: false,
            self_deaf: false,
            local_mute: false,
            speaking: false,
            playing_soundboard: false,
            camera_on: false,
            volume_factor: 1.0,
            volume_max_percent: 200,
            auto_level: false,
            dsp_mode_label: None,
            call_duration_secs: None,
        };
        assert_eq!(voice_activity_state(&base), VoiceActivityState::Idle);
        assert_eq!(
            voice_activity_state(&AudioSnapshot {
                speaking: true,
                ..base.clone()
            }),
            VoiceActivityState::Speaking
        );
        assert_eq!(
            voice_activity_state(&AudioSnapshot {
                playing_soundboard: true,
                ..base.clone()
            }),
            VoiceActivityState::Soundboard
        );
        assert_eq!(
            voice_activity_state(&AudioSnapshot {
                speaking: true,
                playing_soundboard: true,
                ..base.clone()
            }),
            VoiceActivityState::SpeakingAndSoundboard
        );
        assert_eq!(
            voice_activity_state(&AudioSnapshot {
                local_mute: true,
                ..base.clone()
            }),
            VoiceActivityState::LocallyMuted
        );
        assert_eq!(
            voice_activity_state(&AudioSnapshot {
                self_mute: true,
                ..base.clone()
            }),
            VoiceActivityState::Muted
        );
        assert_eq!(
            voice_activity_state(&AudioSnapshot {
                self_deaf: true,
                ..base
            }),
            VoiceActivityState::Deafened
        );

        assert_eq!(member_time_in_channel_secs(Some(1000), 1000, true), Some(0));
        assert_eq!(
            member_time_in_channel_secs(Some(1000), 1065, true),
            Some(65)
        );
        assert_eq!(member_time_in_channel_secs(Some(1000), 1065, false), None);
        assert_eq!(member_time_in_channel_secs(Some(0), 1065, true), None);
        assert_eq!(member_time_in_channel_secs(Some(2000), 1065, true), None);
        assert_eq!(format_jitter_ms(0.0), "0.0 ms");
        assert_eq!(format_jitter_ms(4.25), "4.2 ms");
        assert_eq!(format_jitter_ms(f32::NAN), "0.0 ms");
        assert_eq!(
            format_resolution_fps_measured(1280, 720, 0),
            "1280×720 · 0 fps"
        );
    }
}
