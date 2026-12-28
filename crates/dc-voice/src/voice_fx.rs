//! Zero-allocation, 100% safe-Rust real-time post-DSP Voice FX engine (48 kHz mono `f32`).
//!
//! Pipeline placement:
//! - Strictly AFTER noise suppression (RNNoise 2.0 / DeepFilterNet 3 / HybridAdaptive /
//!   Total Isolation), AGC2, and voice gate.
//! - Strictly BEFORE `SoundboardTx` mixing so soundboard clips are never distorted.
//!
//! All transitions (including to/from Off and rapid reselection mid-fade) crossfade smoothly
//! over 720 samples (15 ms) across block boundaries and clear retiring tails. In steady Off
//! bypass, `process` returns immediately with bit-identical input and zero safety limiting.

use serde::{Deserialize, Deserializer, Serialize};
use std::f32::consts::PI;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub const SAMPLE_RATE: f32 = 48_000.0;
pub const FRAME_LEN: usize = 960;
/// 15 ms crossfade at 48 kHz mono.
pub const CROSSFADE_SAMPLES: usize = 720;
pub const VOICE_FX_RECIPE_VERSION: u32 = 1;

const PITCH_BUF_LEN: usize = 4096;
const PITCH_WINDOW: usize = 1920; // 40 ms dual-tap Hann OLA
const ROBOT_BUF_LEN: usize = 2048; // covers 40..320 Hz (150..1200 samples)
const MOD_BUF_LEN: usize = 2048; // covers up to ~42 ms chorus/flanger
const ECHO_BUF_LEN: usize = 24_576; // > 450 ms (21,600 samples)
const COMB_LENS: [usize; 4] = [1687, 1811, 1933, 2081];
const ALLPASS_LENS: [usize; 2] = [347, 113];
const MAX_COMB_LEN: usize = 2081;
const MAX_ALLPASS_LEN: usize = 347;

/// Categories for the built-in bank and online catalog.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VoiceFxCategory {
    #[default]
    Bypass,
    CharacterFun,
    SciFiRobot,
    BroadcastRetro,
    SpaceStudio,
    Custom,
}

impl VoiceFxCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::Bypass => "Bypass",
            Self::CharacterFun => "Character & Fun",
            Self::SciFiRobot => "Sci-Fi & Robot",
            Self::BroadcastRetro => "Broadcast & Retro",
            Self::SpaceStudio => "Space & Studio",
            Self::Custom => "Custom",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        let s = raw.trim().to_ascii_lowercase();
        if s.contains("bypass") || s == "off" {
            Self::Bypass
        } else if s.contains("character") || s.contains("fun") {
            Self::CharacterFun
        } else if s.contains("sci") || s.contains("robot") {
            Self::SciFiRobot
        } else if s.contains("broadcast") || s.contains("retro") {
            Self::BroadcastRetro
        } else if s.contains("space") || s.contains("studio") {
            Self::SpaceStudio
        } else {
            Self::Custom
        }
    }
}

/// Built-in Voice FX presets (27 total: Off + 26 distinct effects).
///
/// Legacy numeric mappings (`Off=0`, `StudioWarmth=1`, `Radio=2`, `Megaphone=3`, `CaveEcho=4`)
/// and serialized wire names are preserved for backward compatibility and backup imports.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceFxPreset {
    // Bypass (1)
    #[default]
    Off = 0,
    // Legacy preserved discriminants (1..=4)
    StudioWarmth = 1,
    Radio = 2,
    Megaphone = 3,
    CaveEcho = 4,
    // Character & Fun (8)
    Chipmunk = 5,
    Helium = 6,
    Baby = 7,
    DeepDemon = 8,
    Titan = 9,
    Giant = 10,
    Monster = 11,
    CartoonVillain = 12,
    // Sci-Fi & Robot (7)
    Robot = 13,
    Cyborg = 14,
    Alien = 15,
    Dalek = 16,
    SpaceHelmet = 17,
    EightBitRetro = 18,
    Glitch = 19,
    // Broadcast & Retro (4 more + Radio + Megaphone = 6)
    OldTelephone = 20,
    Broadcast1940s = 21,
    PaIntercom = 22,
    Underwater = 23,
    // Space & Studio (3 more + StudioWarmth + CaveEcho = 5)
    BroadcastBass = 24,
    Cathedral = 25,
    GhostWhisper = 26,
}

impl VoiceFxPreset {
    pub const ALL: [Self; 27] = [
        // Bypass (1)
        Self::Off,
        // Character & Fun (8)
        Self::Chipmunk,
        Self::Helium,
        Self::Baby,
        Self::DeepDemon,
        Self::Titan,
        Self::Giant,
        Self::Monster,
        Self::CartoonVillain,
        // Sci-Fi & Robot (7)
        Self::Robot,
        Self::Cyborg,
        Self::Alien,
        Self::Dalek,
        Self::SpaceHelmet,
        Self::EightBitRetro,
        Self::Glitch,
        // Broadcast & Retro (6)
        Self::Radio,
        Self::Megaphone,
        Self::OldTelephone,
        Self::Broadcast1940s,
        Self::PaIntercom,
        Self::Underwater,
        // Space & Studio (5)
        Self::StudioWarmth,
        Self::BroadcastBass,
        Self::Cathedral,
        Self::CaveEcho,
        Self::GhostWhisper,
    ];

    pub fn from_u8(raw: u8) -> Self {
        match raw {
            0 => Self::Off,
            1 => Self::StudioWarmth,
            2 => Self::Radio,
            3 => Self::Megaphone,
            4 => Self::CaveEcho,
            5 => Self::Chipmunk,
            6 => Self::Helium,
            7 => Self::Baby,
            8 => Self::DeepDemon,
            9 => Self::Titan,
            10 => Self::Giant,
            11 => Self::Monster,
            12 => Self::CartoonVillain,
            13 => Self::Robot,
            14 => Self::Cyborg,
            15 => Self::Alien,
            16 => Self::Dalek,
            17 => Self::SpaceHelmet,
            18 => Self::EightBitRetro,
            19 => Self::Glitch,
            20 => Self::OldTelephone,
            21 => Self::Broadcast1940s,
            22 => Self::PaIntercom,
            23 => Self::Underwater,
            24 => Self::BroadcastBass,
            25 => Self::Cathedral,
            26 => Self::GhostWhisper,
            _ => Self::Off,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::StudioWarmth => "studio_warmth",
            Self::Radio => "radio",
            Self::Megaphone => "megaphone",
            Self::CaveEcho => "cave_echo",
            Self::Chipmunk => "chipmunk",
            Self::Helium => "helium",
            Self::Baby => "baby",
            Self::DeepDemon => "deep_demon",
            Self::Titan => "titan",
            Self::Giant => "giant",
            Self::Monster => "monster",
            Self::CartoonVillain => "cartoon_villain",
            Self::Robot => "robot",
            Self::Cyborg => "cyborg",
            Self::Alien => "alien",
            Self::Dalek => "dalek",
            Self::SpaceHelmet => "space_helmet",
            Self::EightBitRetro => "eight_bit_retro",
            Self::Glitch => "glitch",
            Self::OldTelephone => "old_telephone",
            Self::Broadcast1940s => "broadcast_1940s",
            Self::PaIntercom => "pa_intercom",
            Self::Underwater => "underwater",
            Self::BroadcastBass => "broadcast_bass",
            Self::Cathedral => "cathedral",
            Self::GhostWhisper => "ghost_whisper",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off (Natural)",
            Self::StudioWarmth => "Studio Warmth",
            Self::Radio => "Radio Walkie-Talkie",
            Self::Megaphone => "Megaphone",
            Self::CaveEcho => "Cave Echo",
            Self::Chipmunk => "Chipmunk",
            Self::Helium => "Helium",
            Self::Baby => "Baby",
            Self::DeepDemon => "Deep Demon",
            Self::Titan => "Titan",
            Self::Giant => "Giant",
            Self::Monster => "Monster",
            Self::CartoonVillain => "Cartoon Villain",
            Self::Robot => "Robot",
            Self::Cyborg => "Cyborg",
            Self::Alien => "Alien",
            Self::Dalek => "Dalek",
            Self::SpaceHelmet => "Space Helmet",
            Self::EightBitRetro => "8-Bit Retro",
            Self::Glitch => "Glitch",
            Self::OldTelephone => "Old Telephone",
            Self::Broadcast1940s => "1940s Broadcast",
            Self::PaIntercom => "PA Intercom",
            Self::Underwater => "Underwater",
            Self::BroadcastBass => "Broadcast Bass",
            Self::Cathedral => "Cathedral",
            Self::GhostWhisper => "Ghost Whisper",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::StudioWarmth => "Warmth",
            Self::Radio => "Radio",
            Self::Megaphone => "Megaphone",
            Self::CaveEcho => "Cave Echo",
            Self::Chipmunk => "Chipmunk",
            Self::Helium => "Helium",
            Self::Baby => "Baby",
            Self::DeepDemon => "Demon",
            Self::Titan => "Titan",
            Self::Giant => "Giant",
            Self::Monster => "Monster",
            Self::CartoonVillain => "Villain",
            Self::Robot => "Robot",
            Self::Cyborg => "Cyborg",
            Self::Alien => "Alien",
            Self::Dalek => "Dalek",
            Self::SpaceHelmet => "Helmet",
            Self::EightBitRetro => "8-Bit",
            Self::Glitch => "Glitch",
            Self::OldTelephone => "Phone",
            Self::Broadcast1940s => "1940s",
            Self::PaIntercom => "Intercom",
            Self::Underwater => "Underwater",
            Self::BroadcastBass => "Bass",
            Self::Cathedral => "Cathedral",
            Self::GhostWhisper => "Ghost",
        }
    }

    pub fn emoji(self) -> &'static str {
        match self {
            Self::Off => "🎙️",
            Self::StudioWarmth => "🔥",
            Self::Radio => "📻",
            Self::Megaphone => "📣",
            Self::CaveEcho => "🦇",
            Self::Chipmunk => "🐿️",
            Self::Helium => "🎈",
            Self::Baby => "👶",
            Self::DeepDemon => "😈",
            Self::Titan => "🗿",
            Self::Giant => "🧌",
            Self::Monster => "👹",
            Self::CartoonVillain => "🦹",
            Self::Robot => "🤖",
            Self::Cyborg => "🦾",
            Self::Alien => "👽",
            Self::Dalek => "🛸",
            Self::SpaceHelmet => "🧑‍🚀",
            Self::EightBitRetro => "👾",
            Self::Glitch => "⚡",
            Self::OldTelephone => "☎️",
            Self::Broadcast1940s => "🎤",
            Self::PaIntercom => "📢",
            Self::Underwater => "🌊",
            Self::BroadcastBass => "🎧",
            Self::Cathedral => "⛪",
            Self::GhostWhisper => "👻",
        }
    }

    pub fn category(self) -> VoiceFxCategory {
        match self {
            Self::Off => VoiceFxCategory::Bypass,
            Self::Chipmunk
            | Self::Helium
            | Self::Baby
            | Self::DeepDemon
            | Self::Titan
            | Self::Giant
            | Self::Monster
            | Self::CartoonVillain => VoiceFxCategory::CharacterFun,
            Self::Robot
            | Self::Cyborg
            | Self::Alien
            | Self::Dalek
            | Self::SpaceHelmet
            | Self::EightBitRetro
            | Self::Glitch => VoiceFxCategory::SciFiRobot,
            Self::Radio
            | Self::Megaphone
            | Self::OldTelephone
            | Self::Broadcast1940s
            | Self::PaIntercom
            | Self::Underwater => VoiceFxCategory::BroadcastRetro,
            Self::StudioWarmth
            | Self::BroadcastBass
            | Self::Cathedral
            | Self::CaveEcho
            | Self::GhostWhisper => VoiceFxCategory::SpaceStudio,
        }
    }

    pub fn accent_color(self) -> &'static str {
        match self.category() {
            VoiceFxCategory::Bypass => "#6b7280",
            VoiceFxCategory::CharacterFun => "#f59e0b",
            VoiceFxCategory::SciFiRobot => "#38bdf8",
            VoiceFxCategory::BroadcastRetro => "#fb7185",
            VoiceFxCategory::SpaceStudio => "#a78bfa",
            VoiceFxCategory::Custom => "#34d399",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Off => "Natural unprocessed voice (bit-identical bypass).",
            Self::StudioWarmth => "Gentle 110 Hz warmth, 3.5 kHz presence, subtle saturation.",
            Self::Radio => "380-3100 Hz walkie-talkie bandpass with light drive.",
            Self::Megaphone => "Resonant 600-2800 Hz mid-focus with crisp overdrive.",
            Self::CaveEcho => "Damped mono echo with deep cavern tail.",
            Self::Chipmunk => "Playful high pitch shift with bright nasal tilt.",
            Self::Helium => "Airy upper shift with silky high shelf.",
            Self::Baby => "Soft upward pitch shift with gentle rounded highs.",
            Self::DeepDemon => "Low octave-like pitch drop with dark rumble & drive.",
            Self::Titan => "Massive low resonance with wide cathedral decay.",
            Self::Giant => "Deep slow-moving voice with heavy low shelf.",
            Self::Monster => "Growling low pitch with grit and short modulation.",
            Self::CartoonVillain => "Theatrical mid-forward edge with sneaky echo.",
            Self::Robot => "Tuned metallic comb resonator at 120 Hz.",
            Self::Cyborg => "Pitch-shifted metallic comb with subtle chorus.",
            Self::Alien => "Unworldly ring modulation with shimmer delay.",
            Self::Dalek => "Classic 30 Hz ring modulator with crisp drive.",
            Self::SpaceHelmet => "Enclosed resonant helmet with short radio echo.",
            Self::EightBitRetro => "Vintage 6-bit lo-fi quantization and decimation.",
            Self::Glitch => "Choppy smoothed stutter with digital bitcrush.",
            Self::OldTelephone => "Narrow 450-2400 Hz analog telephone bandpass.",
            Self::Broadcast1940s => "Vintage ribbon mic tone with gentle saturation.",
            Self::PaIntercom => "Hallway public-address horn with slapback echo.",
            Self::Underwater => "Submerged low-pass filter with dreamy modulation.",
            Self::BroadcastBass => "Punchy radio host low end with smooth compression drive.",
            Self::Cathedral => "Long lush Schroeder reverb with bright air.",
            Self::GhostWhisper => "Breathy high-pass whisper with haunting reverb tail.",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        let key = raw.trim().to_ascii_lowercase().replace(['-', ' '], "_");
        match key.as_str() {
            "off" | "natural" | "bypass" => Self::Off,
            "studio_warmth" | "studiowarmth" | "warmth" => Self::StudioWarmth,
            "radio" | "walkie_talkie" | "radio_walkie_talkie" => Self::Radio,
            "megaphone" => Self::Megaphone,
            "cave_echo" | "caveecho" | "echo" => Self::CaveEcho,
            "chipmunk" => Self::Chipmunk,
            "helium" => Self::Helium,
            "baby" => Self::Baby,
            "deep_demon" | "demon" => Self::DeepDemon,
            "titan" => Self::Titan,
            "giant" => Self::Giant,
            "monster" => Self::Monster,
            "cartoon_villain" | "villain" => Self::CartoonVillain,
            "robot" => Self::Robot,
            "cyborg" => Self::Cyborg,
            "alien" => Self::Alien,
            "dalek" => Self::Dalek,
            "space_helmet" => Self::SpaceHelmet,
            "eight_bit_retro" | "8_bit_retro" | "8bit" => Self::EightBitRetro,
            "glitch" => Self::Glitch,
            "old_telephone" | "telephone" => Self::OldTelephone,
            "broadcast_1940s" | "1940s_broadcast" => Self::Broadcast1940s,
            "pa_intercom" | "intercom" => Self::PaIntercom,
            "underwater" => Self::Underwater,
            "broadcast_bass" => Self::BroadcastBass,
            "cathedral" => Self::Cathedral,
            "ghost_whisper" | "ghost" => Self::GhostWhisper,
            _ => Self::Off,
        }
    }

    /// Returns the tuned DSP parameters for this built-in preset.
    pub fn params(self) -> VoiceFxParams {
        let mut p = VoiceFxParams::default();
        match self {
            Self::Off => return p,
            Self::StudioWarmth => {
                p.tone_enabled = true;
                p.low_shelf_db = 3.2;
                p.low_shelf_hz = 110.0;
                p.mid_peak_db = 2.0;
                p.mid_peak_hz = 3400.0;
                p.mid_peak_q = 1.0;
                p.drive_enabled = true;
                p.drive_amount = 0.14;
                p.drive_hardness = 0.15;
                p.drive_mix = 0.35;
                p.output_gain_db = -0.5;
            }
            Self::Radio => {
                p.tone_enabled = true;
                p.hpf_hz = 380.0;
                p.lpf_hz = 3100.0;
                p.mid_peak_db = 4.0;
                p.mid_peak_hz = 1600.0;
                p.mid_peak_q = 1.4;
                p.drive_enabled = true;
                p.drive_amount = 0.36;
                p.drive_hardness = 0.50;
                p.drive_mix = 0.70;
                p.output_gain_db = -1.0;
            }
            Self::Megaphone => {
                p.tone_enabled = true;
                p.hpf_hz = 600.0;
                p.lpf_hz = 2800.0;
                p.mid_peak_db = 6.5;
                p.mid_peak_hz = 1500.0;
                p.mid_peak_q = 1.8;
                p.drive_enabled = true;
                p.drive_amount = 0.55;
                p.drive_hardness = 0.65;
                p.drive_mix = 0.85;
                p.output_gain_db = -2.0;
            }
            Self::CaveEcho => {
                p.echo_enabled = true;
                p.echo_delay_ms = 160.0;
                p.echo_feedback = 0.35;
                p.echo_damping = 0.35;
                p.echo_mix = 0.35;
                p.reverb_enabled = true;
                p.reverb_size = 0.75;
                p.reverb_decay = 0.52;
                p.reverb_damping = 0.45;
                p.reverb_mix = 0.25;
            }
            Self::Chipmunk => {
                p.pitch_enabled = true;
                p.pitch_semitones = 7.5;
                p.tone_enabled = true;
                p.spectral_tilt_db = 3.5;
                p.mid_peak_db = 3.0;
                p.mid_peak_hz = 2200.0;
                p.mid_peak_q = 1.2;
            }
            Self::Helium => {
                p.pitch_enabled = true;
                p.pitch_semitones = 10.0;
                p.tone_enabled = true;
                p.high_shelf_db = 4.0;
                p.high_shelf_hz = 4000.0;
                p.hpf_hz = 180.0;
            }
            Self::Baby => {
                p.pitch_enabled = true;
                p.pitch_semitones = 4.8;
                p.tone_enabled = true;
                p.low_shelf_db = -2.5;
                p.low_shelf_hz = 180.0;
                p.high_shelf_db = 2.0;
                p.high_shelf_hz = 3800.0;
            }
            Self::DeepDemon => {
                p.pitch_enabled = true;
                p.pitch_semitones = -7.5;
                p.tone_enabled = true;
                p.low_shelf_db = 6.0;
                p.low_shelf_hz = 120.0;
                p.high_shelf_db = -3.0;
                p.drive_enabled = true;
                p.drive_amount = 0.42;
                p.drive_hardness = 0.55;
                p.drive_mix = 0.60;
                p.reverb_enabled = true;
                p.reverb_size = 0.68;
                p.reverb_decay = 0.48;
                p.reverb_damping = 0.60;
                p.reverb_mix = 0.22;
            }
            Self::Titan => {
                p.pitch_enabled = true;
                p.pitch_semitones = -5.5;
                p.tone_enabled = true;
                p.low_shelf_db = 5.5;
                p.low_shelf_hz = 100.0;
                p.mid_peak_db = 2.5;
                p.mid_peak_hz = 500.0;
                p.reverb_enabled = true;
                p.reverb_size = 0.92;
                p.reverb_decay = 0.64;
                p.reverb_damping = 0.50;
                p.reverb_mix = 0.34;
            }
            Self::Giant => {
                p.pitch_enabled = true;
                p.pitch_semitones = -4.2;
                p.tone_enabled = true;
                p.low_shelf_db = 6.5;
                p.low_shelf_hz = 95.0;
                p.lpf_hz = 4800.0;
                p.echo_enabled = true;
                p.echo_delay_ms = 85.0;
                p.echo_feedback = 0.20;
                p.echo_mix = 0.16;
            }
            Self::Monster => {
                p.pitch_enabled = true;
                p.pitch_semitones = -6.0;
                p.drive_enabled = true;
                p.drive_amount = 0.60;
                p.drive_hardness = 0.72;
                p.drive_mix = 0.75;
                p.mod_enabled = true;
                p.mod_rate_hz = 2.4;
                p.mod_depth_ms = 3.2;
                p.mod_base_delay_ms = 7.0;
                p.mod_feedback = 0.25;
                p.mod_mix = 0.38;
                p.tone_enabled = true;
                p.low_shelf_db = 4.5;
                p.output_gain_db = -1.5;
            }
            Self::CartoonVillain => {
                p.pitch_enabled = true;
                p.pitch_semitones = -2.2;
                p.tone_enabled = true;
                p.mid_peak_db = 5.0;
                p.mid_peak_hz = 1900.0;
                p.mid_peak_q = 1.6;
                p.drive_enabled = true;
                p.drive_amount = 0.28;
                p.drive_mix = 0.45;
                p.echo_enabled = true;
                p.echo_delay_ms = 135.0;
                p.echo_feedback = 0.28;
                p.echo_mix = 0.22;
            }
            Self::Robot => {
                p.robot_enabled = true;
                p.robot_freq_hz = 120.0;
                p.robot_resonance = 0.80;
                p.robot_damping = 0.28;
                p.robot_mix = 0.82;
                p.tone_enabled = true;
                p.hpf_hz = 140.0;
                p.lpf_hz = 6500.0;
            }
            Self::Cyborg => {
                p.pitch_enabled = true;
                p.pitch_semitones = -2.0;
                p.robot_enabled = true;
                p.robot_freq_hz = 95.0;
                p.robot_resonance = 0.72;
                p.robot_damping = 0.32;
                p.robot_mix = 0.65;
                p.mod_enabled = true;
                p.mod_rate_hz = 1.5;
                p.mod_depth_ms = 2.6;
                p.mod_base_delay_ms = 6.0;
                p.mod_feedback = 0.35;
                p.mod_mix = 0.42;
            }
            Self::Alien => {
                p.ring_enabled = true;
                p.ring_freq_hz = 210.0;
                p.ring_mix = 0.72;
                p.pitch_enabled = true;
                p.pitch_semitones = 3.0;
                p.echo_enabled = true;
                p.echo_delay_ms = 190.0;
                p.echo_feedback = 0.44;
                p.echo_mix = 0.30;
            }
            Self::Dalek => {
                p.ring_enabled = true;
                p.ring_freq_hz = 32.0;
                p.ring_mix = 0.92;
                p.drive_enabled = true;
                p.drive_amount = 0.45;
                p.drive_hardness = 0.60;
                p.drive_mix = 0.55;
                p.tone_enabled = true;
                p.hpf_hz = 280.0;
                p.lpf_hz = 4200.0;
            }
            Self::SpaceHelmet => {
                p.tone_enabled = true;
                p.hpf_hz = 260.0;
                p.lpf_hz = 3800.0;
                p.mid_peak_db = 4.2;
                p.mid_peak_hz = 1350.0;
                p.mid_peak_q = 2.2;
                p.echo_enabled = true;
                p.echo_delay_ms = 68.0;
                p.echo_feedback = 0.38;
                p.echo_damping = 0.42;
                p.echo_mix = 0.34;
                p.reverb_enabled = true;
                p.reverb_size = 0.38;
                p.reverb_decay = 0.36;
                p.reverb_mix = 0.24;
            }
            Self::EightBitRetro => {
                p.crush_enabled = true;
                p.crush_bits = 5.5;
                p.crush_downsample = 6;
                p.crush_mix = 0.90;
                p.tone_enabled = true;
                p.hpf_hz = 180.0;
                p.lpf_hz = 5200.0;
            }
            Self::Glitch => {
                p.crush_enabled = true;
                p.crush_bits = 7.0;
                p.crush_downsample = 4;
                p.crush_mix = 0.68;
                p.rhythm_enabled = true;
                p.stutter_rate_hz = 12.0;
                p.stutter_duty = 0.52;
                p.stutter_depth = 0.82;
                p.ring_enabled = true;
                p.ring_freq_hz = 140.0;
                p.ring_mix = 0.22;
            }
            Self::OldTelephone => {
                p.tone_enabled = true;
                p.hpf_hz = 450.0;
                p.lpf_hz = 2400.0;
                p.mid_peak_db = 3.5;
                p.mid_peak_hz = 1250.0;
                p.mid_peak_q = 1.6;
                p.drive_enabled = true;
                p.drive_amount = 0.24;
                p.drive_hardness = 0.35;
                p.drive_mix = 0.55;
            }
            Self::Broadcast1940s => {
                p.tone_enabled = true;
                p.hpf_hz = 240.0;
                p.lpf_hz = 4400.0;
                p.mid_peak_db = 3.8;
                p.mid_peak_hz = 980.0;
                p.mid_peak_q = 1.1;
                p.drive_enabled = true;
                p.drive_amount = 0.30;
                p.drive_hardness = 0.25;
                p.drive_mix = 0.50;
            }
            Self::PaIntercom => {
                p.tone_enabled = true;
                p.hpf_hz = 420.0;
                p.lpf_hz = 3400.0;
                p.mid_peak_db = 5.0;
                p.mid_peak_hz = 1800.0;
                p.mid_peak_q = 1.5;
                p.echo_enabled = true;
                p.echo_delay_ms = 120.0;
                p.echo_feedback = 0.30;
                p.echo_mix = 0.32;
                p.reverb_enabled = true;
                p.reverb_size = 0.58;
                p.reverb_decay = 0.44;
                p.reverb_mix = 0.24;
            }
            Self::Underwater => {
                p.tone_enabled = true;
                p.lpf_hz = 1250.0;
                p.low_shelf_db = 4.0;
                p.low_shelf_hz = 140.0;
                p.mod_enabled = true;
                p.mod_rate_hz = 0.65;
                p.mod_depth_ms = 4.5;
                p.mod_base_delay_ms = 9.0;
                p.mod_feedback = 0.22;
                p.mod_mix = 0.58;
                p.reverb_enabled = true;
                p.reverb_size = 0.60;
                p.reverb_decay = 0.48;
                p.reverb_damping = 0.80;
                p.reverb_mix = 0.30;
            }
            Self::BroadcastBass => {
                p.tone_enabled = true;
                p.low_shelf_db = 6.2;
                p.low_shelf_hz = 125.0;
                p.mid_peak_db = -2.0;
                p.mid_peak_hz = 420.0;
                p.high_shelf_db = 2.6;
                p.high_shelf_hz = 4200.0;
                p.drive_enabled = true;
                p.drive_amount = 0.20;
                p.drive_hardness = 0.15;
                p.drive_mix = 0.35;
                p.output_gain_db = -0.8;
            }
            Self::Cathedral => {
                p.reverb_enabled = true;
                p.reverb_size = 1.0;
                p.reverb_decay = 0.80;
                p.reverb_damping = 0.32;
                p.reverb_mix = 0.56;
                p.tone_enabled = true;
                p.high_shelf_db = 2.0;
                p.high_shelf_hz = 4500.0;
                p.output_gain_db = -1.2;
            }
            Self::GhostWhisper => {
                p.tone_enabled = true;
                p.hpf_hz = 520.0;
                p.high_shelf_db = 4.8;
                p.high_shelf_hz = 3600.0;
                p.rhythm_enabled = true;
                p.tremolo_rate_hz = 3.2;
                p.tremolo_depth = 0.36;
                p.reverb_enabled = true;
                p.reverb_size = 0.90;
                p.reverb_decay = 0.72;
                p.reverb_damping = 0.40;
                p.reverb_mix = 0.52;
                p.echo_enabled = true;
                p.echo_delay_ms = 240.0;
                p.echo_feedback = 0.42;
                p.echo_mix = 0.28;
            }
        }
        p.sanitized()
    }

    pub fn recipe(self) -> VoiceFxRecipe {
        VoiceFxRecipe {
            schema_version: VOICE_FX_RECIPE_VERSION,
            meta: VoiceFxMeta {
                id: self.id().to_owned(),
                name: self.label().to_owned(),
                category: self.category().label().to_owned(),
                emoji: self.emoji().to_owned(),
                accent_color: self.accent_color().to_owned(),
                author: "Gravecord".to_owned(),
                tags: vec![self.category().label().to_owned()],
            },
            params: self.params(),
        }
    }
}

impl<'de> Deserialize<'de> for VoiceFxPreset {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(match value {
            serde_json::Value::String(s) => Self::from_str_lossy(&s),
            serde_json::Value::Number(n) => n
                .as_u64()
                .and_then(|v| u8::try_from(v).ok())
                .map_or(Self::Off, Self::from_u8),
            _ => Self::Off,
        })
    }
}

/// UI metadata separated cleanly from DSP parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceFxMeta {
    pub id: String,
    pub name: String,
    pub category: String,
    pub emoji: String,
    pub accent_color: String,
    pub author: String,
    pub tags: Vec<String>,
}

/// Versioned serializable recipe combining metadata and validated DSP parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceFxRecipe {
    pub schema_version: u32,
    pub meta: VoiceFxMeta,
    pub params: VoiceFxParams,
}

impl Default for VoiceFxRecipe {
    fn default() -> Self {
        VoiceFxPreset::Off.recipe()
    }
}

impl VoiceFxRecipe {
    pub fn sanitized(mut self) -> Self {
        self.schema_version = VOICE_FX_RECIPE_VERSION;
        self.params = self.params.sanitized();
        if self.meta.name.trim().is_empty() {
            self.meta.name = "Custom Voice".to_owned();
        }
        if self.meta.category.trim().is_empty() {
            self.meta.category = VoiceFxCategory::Custom.label().to_owned();
        }
        if self.meta.emoji.trim().is_empty() {
            self.meta.emoji = "🎛️".to_owned();
        }
        if !self.meta.accent_color.starts_with('#') || self.meta.accent_color.len() != 7 {
            self.meta.accent_color = "#34d399".to_owned();
        }
        self
    }

    pub fn parameter_pills(&self) -> Vec<String> {
        let p = &self.params;
        let mut pills = Vec::new();
        if p.pitch_enabled && p.pitch_semitones.abs() > 0.05 {
            pills.push(format!("{:+.1} st", p.pitch_semitones));
        }
        if p.robot_enabled && p.robot_mix > 0.01 {
            pills.push(format!("Robot {:.0} Hz", p.robot_freq_hz));
        }
        if p.ring_enabled && p.ring_mix > 0.01 {
            pills.push(format!("Ring {:.0} Hz", p.ring_freq_hz));
        }
        if p.drive_enabled && p.drive_mix > 0.01 {
            pills.push(format!("Drive {:.0}%", p.drive_amount * 100.0));
        }
        if p.crush_enabled && p.crush_mix > 0.01 {
            pills.push(format!("{:.0}-bit", p.crush_bits));
        }
        if p.mod_enabled && p.mod_mix > 0.01 {
            pills.push(format!("Mod {:.1} Hz", p.mod_rate_hz));
        }
        if p.echo_enabled && p.echo_mix > 0.01 {
            pills.push(format!("Echo {:.0} ms", p.echo_delay_ms));
        }
        if p.reverb_enabled && p.reverb_mix > 0.01 {
            pills.push(format!("Reverb {:.0}%", p.reverb_mix * 100.0));
        }
        if p.rhythm_enabled && (p.stutter_depth > 0.05 && p.stutter_rate_hz > 0.1) {
            pills.push(format!("Stutter {:.0} Hz", p.stutter_rate_hz));
        }
        pills.truncate(4);
        pills
    }
}

/// Complete validated DSP parameter set for all 10 Voice FX modules.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceFxParams {
    // 1. Pitch (dual-tap Hann OLA delay shifter)
    pub pitch_enabled: bool,
    pub pitch_semitones: f32,

    // 2. Tone & formant character (spectral tilt + biquads + optional HPF/LPF)
    pub tone_enabled: bool,
    pub low_shelf_db: f32,
    pub low_shelf_hz: f32,
    pub mid_peak_db: f32,
    pub mid_peak_hz: f32,
    pub mid_peak_q: f32,
    pub high_shelf_db: f32,
    pub high_shelf_hz: f32,
    pub hpf_hz: f32,
    pub lpf_hz: f32,
    pub spectral_tilt_db: f32,

    // 3. Ring modulation
    pub ring_enabled: bool,
    pub ring_freq_hz: f32,
    pub ring_mix: f32,

    // 4. Robot resonance (tuned feedback comb)
    pub robot_enabled: bool,
    pub robot_freq_hz: f32,
    pub robot_resonance: f32,
    pub robot_damping: f32,
    pub robot_mix: f32,

    // 5. Drive
    pub drive_enabled: bool,
    pub drive_amount: f32,
    pub drive_hardness: f32,
    pub drive_mix: f32,

    // 6. Bitcrusher
    pub crush_enabled: bool,
    pub crush_bits: f32,
    pub crush_downsample: u8,
    pub crush_mix: f32,

    // 7. Chorus / Flanger
    pub mod_enabled: bool,
    pub mod_rate_hz: f32,
    pub mod_depth_ms: f32,
    pub mod_base_delay_ms: f32,
    pub mod_feedback: f32,
    pub mod_mix: f32,

    // 8. Echo / Slapback (up to 450 ms)
    pub echo_enabled: bool,
    pub echo_delay_ms: f32,
    pub echo_feedback: f32,
    pub echo_damping: f32,
    pub echo_mix: f32,

    // 9. Reverb (Schroeder: 4 parallel combs + 2 serial all-pass)
    pub reverb_enabled: bool,
    pub reverb_size: f32,
    pub reverb_decay: f32,
    pub reverb_damping: f32,
    pub reverb_mix: f32,

    // 10. Rhythm & output
    pub rhythm_enabled: bool,
    pub tremolo_rate_hz: f32,
    pub tremolo_depth: f32,
    pub stutter_rate_hz: f32,
    pub stutter_duty: f32,
    pub stutter_depth: f32,
    pub output_gain_db: f32,
    pub dry_wet: f32,
}

impl Default for VoiceFxParams {
    fn default() -> Self {
        Self {
            pitch_enabled: false,
            pitch_semitones: 0.0,
            tone_enabled: false,
            low_shelf_db: 0.0,
            low_shelf_hz: 120.0,
            mid_peak_db: 0.0,
            mid_peak_hz: 1500.0,
            mid_peak_q: 1.0,
            high_shelf_db: 0.0,
            high_shelf_hz: 4000.0,
            hpf_hz: 0.0,
            lpf_hz: 0.0,
            spectral_tilt_db: 0.0,
            ring_enabled: false,
            ring_freq_hz: 120.0,
            ring_mix: 0.0,
            robot_enabled: false,
            robot_freq_hz: 120.0,
            robot_resonance: 0.70,
            robot_damping: 0.30,
            robot_mix: 0.0,
            drive_enabled: false,
            drive_amount: 0.0,
            drive_hardness: 0.25,
            drive_mix: 0.0,
            crush_enabled: false,
            crush_bits: 16.0,
            crush_downsample: 1,
            crush_mix: 0.0,
            mod_enabled: false,
            mod_rate_hz: 1.0,
            mod_depth_ms: 2.0,
            mod_base_delay_ms: 6.0,
            mod_feedback: 0.0,
            mod_mix: 0.0,
            echo_enabled: false,
            echo_delay_ms: 160.0,
            echo_feedback: 0.35,
            echo_damping: 0.35,
            echo_mix: 0.0,
            reverb_enabled: false,
            reverb_size: 0.6,
            reverb_decay: 0.45,
            reverb_damping: 0.45,
            reverb_mix: 0.0,
            rhythm_enabled: false,
            tremolo_rate_hz: 4.0,
            tremolo_depth: 0.0,
            stutter_rate_hz: 0.0,
            stutter_duty: 0.5,
            stutter_depth: 0.0,
            output_gain_db: 0.0,
            dry_wet: 1.0,
        }
    }
}

fn clamp_finite(val: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if val.is_finite() {
        val.clamp(min, max)
    } else {
        fallback
    }
}

impl VoiceFxParams {
    pub fn sanitized(mut self) -> Self {
        self.pitch_semitones = clamp_finite(self.pitch_semitones, -12.0, 12.0, 0.0);
        self.low_shelf_db = clamp_finite(self.low_shelf_db, -18.0, 18.0, 0.0);
        self.low_shelf_hz = clamp_finite(self.low_shelf_hz, 60.0, 400.0, 120.0);
        self.mid_peak_db = clamp_finite(self.mid_peak_db, -18.0, 18.0, 0.0);
        self.mid_peak_hz = clamp_finite(self.mid_peak_hz, 300.0, 4500.0, 1500.0);
        self.mid_peak_q = clamp_finite(self.mid_peak_q, 0.4, 6.0, 1.0);
        self.high_shelf_db = clamp_finite(self.high_shelf_db, -18.0, 18.0, 0.0);
        self.high_shelf_hz = clamp_finite(self.high_shelf_hz, 2500.0, 12_000.0, 4000.0);
        self.hpf_hz = if self.hpf_hz.is_finite() && self.hpf_hz > 1.0 {
            self.hpf_hz.clamp(40.0, 1200.0)
        } else {
            0.0
        };
        self.lpf_hz = if self.lpf_hz.is_finite() && self.lpf_hz > 1.0 {
            self.lpf_hz.clamp(1200.0, 18_000.0)
        } else {
            0.0
        };
        self.spectral_tilt_db = clamp_finite(self.spectral_tilt_db, -12.0, 12.0, 0.0);
        self.ring_freq_hz = clamp_finite(self.ring_freq_hz, 20.0, 900.0, 120.0);
        self.ring_mix = clamp_finite(self.ring_mix, 0.0, 1.0, 0.0);
        self.robot_freq_hz = clamp_finite(self.robot_freq_hz, 40.0, 320.0, 120.0);
        self.robot_resonance = clamp_finite(self.robot_resonance, 0.0, 0.92, 0.70);
        self.robot_damping = clamp_finite(self.robot_damping, 0.0, 0.95, 0.30);
        self.robot_mix = clamp_finite(self.robot_mix, 0.0, 1.0, 0.0);
        self.drive_amount = clamp_finite(self.drive_amount, 0.0, 1.0, 0.0);
        self.drive_hardness = clamp_finite(self.drive_hardness, 0.0, 1.0, 0.25);
        self.drive_mix = clamp_finite(self.drive_mix, 0.0, 1.0, 0.0);
        self.crush_bits = clamp_finite(self.crush_bits, 3.0, 16.0, 16.0);
        self.crush_downsample = self.crush_downsample.clamp(1, 24);
        self.crush_mix = clamp_finite(self.crush_mix, 0.0, 1.0, 0.0);
        self.mod_rate_hz = clamp_finite(self.mod_rate_hz, 0.1, 8.0, 1.0);
        self.mod_depth_ms = clamp_finite(self.mod_depth_ms, 0.2, 12.0, 2.0);
        self.mod_base_delay_ms = clamp_finite(self.mod_base_delay_ms, 1.0, 25.0, 6.0);
        self.mod_feedback = clamp_finite(self.mod_feedback, -0.80, 0.80, 0.0);
        self.mod_mix = clamp_finite(self.mod_mix, 0.0, 1.0, 0.0);
        self.echo_delay_ms = clamp_finite(self.echo_delay_ms, 10.0, 450.0, 160.0);
        self.echo_feedback = clamp_finite(self.echo_feedback, 0.0, 0.82, 0.35);
        self.echo_damping = clamp_finite(self.echo_damping, 0.0, 0.95, 0.35);
        self.echo_mix = clamp_finite(self.echo_mix, 0.0, 1.0, 0.0);
        self.reverb_size = clamp_finite(self.reverb_size, 0.2, 1.0, 0.6);
        self.reverb_decay = clamp_finite(self.reverb_decay, 0.0, 0.88, 0.45);
        self.reverb_damping = clamp_finite(self.reverb_damping, 0.0, 0.95, 0.45);
        self.reverb_mix = clamp_finite(self.reverb_mix, 0.0, 1.0, 0.0);
        self.tremolo_rate_hz = clamp_finite(self.tremolo_rate_hz, 0.5, 20.0, 4.0);
        self.tremolo_depth = clamp_finite(self.tremolo_depth, 0.0, 1.0, 0.0);
        self.stutter_rate_hz = clamp_finite(self.stutter_rate_hz, 0.0, 24.0, 0.0);
        self.stutter_duty = clamp_finite(self.stutter_duty, 0.15, 0.90, 0.50);
        self.stutter_depth = clamp_finite(self.stutter_depth, 0.0, 1.0, 0.0);
        self.output_gain_db = clamp_finite(self.output_gain_db, -18.0, 12.0, 0.0);
        self.dry_wet = clamp_finite(self.dry_wet, 0.0, 1.0, 1.0);
        self
    }

    pub fn is_bypass(self) -> bool {
        if self.dry_wet <= 1e-4 {
            return true;
        }
        let any_module = (self.pitch_enabled && self.pitch_semitones.abs() > 1e-3)
            || self.tone_enabled
            || (self.ring_enabled && self.ring_mix > 1e-4)
            || (self.robot_enabled && self.robot_mix > 1e-4)
            || (self.drive_enabled && self.drive_mix > 1e-4 && self.drive_amount > 1e-4)
            || (self.crush_enabled && self.crush_mix > 1e-4)
            || (self.mod_enabled && self.mod_mix > 1e-4)
            || (self.echo_enabled && self.echo_mix > 1e-4)
            || (self.reverb_enabled && self.reverb_mix > 1e-4)
            || (self.rhythm_enabled && (self.tremolo_depth > 1e-4 || self.stutter_depth > 1e-4));
        !any_module && self.output_gain_db.abs() < 1e-3
    }

    /// Quantized parameter fingerprint used to reject renamed clones in the online catalog.
    pub fn canonical_signature(&self) -> String {
        let p = self.sanitized();
        let q = |v: f32| (v * 100.0).round() as i32;
        format!(
            "p{}:{}|t{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}|r{}:{}:{}|rb{}:{}:{}:{}|d{}:{}:{}:{}|c{}:{}:{}:{}|m{}:{}:{}:{}:{}:{}|e{}:{}:{}:{}:{}|rv{}:{}:{}:{}|ry{}:{}:{}:{}:{}:{}:{}|w{}",
            p.pitch_enabled as u8,
            q(p.pitch_semitones),
            p.tone_enabled as u8,
            q(p.low_shelf_db),
            q(p.low_shelf_hz),
            q(p.mid_peak_db),
            q(p.mid_peak_hz),
            q(p.mid_peak_q),
            q(p.high_shelf_db),
            q(p.high_shelf_hz),
            q(p.hpf_hz),
            q(p.lpf_hz),
            q(p.spectral_tilt_db),
            p.ring_enabled as u8,
            q(p.ring_freq_hz),
            q(p.ring_mix),
            p.robot_enabled as u8,
            q(p.robot_freq_hz),
            q(p.robot_resonance),
            q(p.robot_mix),
            p.drive_enabled as u8,
            q(p.drive_amount),
            q(p.drive_hardness),
            q(p.drive_mix),
            p.crush_enabled as u8,
            q(p.crush_bits),
            p.crush_downsample,
            q(p.crush_mix),
            p.mod_enabled as u8,
            q(p.mod_rate_hz),
            q(p.mod_depth_ms),
            q(p.mod_base_delay_ms),
            q(p.mod_feedback),
            q(p.mod_mix),
            p.echo_enabled as u8,
            q(p.echo_delay_ms),
            q(p.echo_feedback),
            q(p.echo_damping),
            q(p.echo_mix),
            p.reverb_enabled as u8,
            q(p.reverb_size),
            q(p.reverb_decay),
            q(p.reverb_mix),
            p.rhythm_enabled as u8,
            q(p.tremolo_rate_hz),
            q(p.tremolo_depth),
            q(p.stutter_rate_hz),
            q(p.stutter_duty),
            q(p.stutter_depth),
            q(p.output_gain_db),
            q(p.dry_wet),
        )
    }
}

/// Precomputed biquad filter coefficients (`Copy`, zero allocations).
#[derive(Clone, Copy, Debug, PartialEq)]
struct BiquadCoeffs {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

impl BiquadCoeffs {
    const fn unity() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
        }
    }

    fn normalize(b0: f32, b1: f32, b2: f32, a0: f32, a1: f32, a2: f32) -> Self {
        let inv = if a0.abs() > 1e-12 { 1.0 / a0 } else { 1.0 };
        Self {
            b0: b0 * inv,
            b1: b1 * inv,
            b2: b2 * inv,
            a1: a1 * inv,
            a2: a2 * inv,
        }
    }

    fn low_shelf(freq_hz: f32, gain_db: f32, q: f32) -> Self {
        if gain_db.abs() < 1e-3 {
            return Self::unity();
        }
        let a = 10.0_f32.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * freq_hz / SAMPLE_RATE;
        let cos_w = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
        Self::normalize(
            a * ((a + 1.0) - (a - 1.0) * cos_w + two_sqrt_a_alpha),
            2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w),
            a * ((a + 1.0) - (a - 1.0) * cos_w - two_sqrt_a_alpha),
            (a + 1.0) + (a - 1.0) * cos_w + two_sqrt_a_alpha,
            -2.0 * ((a - 1.0) + (a + 1.0) * cos_w),
            (a + 1.0) + (a - 1.0) * cos_w - two_sqrt_a_alpha,
        )
    }

    fn high_shelf(freq_hz: f32, gain_db: f32, q: f32) -> Self {
        if gain_db.abs() < 1e-3 {
            return Self::unity();
        }
        let a = 10.0_f32.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * freq_hz / SAMPLE_RATE;
        let cos_w = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
        Self::normalize(
            a * ((a + 1.0) + (a - 1.0) * cos_w + two_sqrt_a_alpha),
            -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w),
            a * ((a + 1.0) + (a - 1.0) * cos_w - two_sqrt_a_alpha),
            (a + 1.0) - (a - 1.0) * cos_w + two_sqrt_a_alpha,
            2.0 * ((a - 1.0) - (a + 1.0) * cos_w),
            (a + 1.0) - (a - 1.0) * cos_w - two_sqrt_a_alpha,
        )
    }

    fn peaking(freq_hz: f32, gain_db: f32, q: f32) -> Self {
        if gain_db.abs() < 1e-3 {
            return Self::unity();
        }
        let a = 10.0_f32.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * freq_hz / SAMPLE_RATE;
        let cos_w = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        Self::normalize(
            1.0 + alpha * a,
            -2.0 * cos_w,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * cos_w,
            1.0 - alpha / a,
        )
    }

    fn high_pass(freq_hz: f32, q: f32) -> Self {
        if freq_hz <= 1.0 {
            return Self::unity();
        }
        let w0 = 2.0 * PI * freq_hz / SAMPLE_RATE;
        let cos_w = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        Self::normalize(
            (1.0 + cos_w) * 0.5,
            -(1.0 + cos_w),
            (1.0 + cos_w) * 0.5,
            1.0 + alpha,
            -2.0 * cos_w,
            1.0 - alpha,
        )
    }

    fn low_pass(freq_hz: f32, q: f32) -> Self {
        if freq_hz <= 1.0 {
            return Self::unity();
        }
        let w0 = 2.0 * PI * freq_hz / SAMPLE_RATE;
        let cos_w = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        Self::normalize(
            (1.0 - cos_w) * 0.5,
            1.0 - cos_w,
            (1.0 - cos_w) * 0.5,
            1.0 + alpha,
            -2.0 * cos_w,
            1.0 - alpha,
        )
    }
}

/// Precomputed real-time DSP snapshot (no trig/powf/allocations on the audio thread).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompiledVoiceFx {
    pub bypass: bool,
    pub pitch_active: bool,
    pub pitch_ratio: f32,
    pub tone_active: bool,
    hpf: BiquadCoeffs,
    low_shelf: BiquadCoeffs,
    mid_peak: BiquadCoeffs,
    high_shelf: BiquadCoeffs,
    lpf: BiquadCoeffs,
    ring_active: bool,
    ring_inc: f32,
    ring_mix: f32,
    robot_active: bool,
    robot_delay: f32,
    robot_res: f32,
    robot_damp: f32,
    robot_mix: f32,
    drive_active: bool,
    drive_gain: f32,
    drive_hardness: f32,
    drive_comp: f32,
    drive_mix: f32,
    crush_active: bool,
    crush_levels: f32,
    crush_downsample: u32,
    crush_mix: f32,
    mod_active: bool,
    mod_inc: f32,
    mod_depth_samples: f32,
    mod_base_samples: f32,
    mod_feedback: f32,
    mod_mix: f32,
    echo_active: bool,
    echo_delay_samples: u32,
    echo_feedback: f32,
    echo_damp: f32,
    echo_mix: f32,
    reverb_active: bool,
    reverb_size: f32,
    reverb_decay: f32,
    reverb_damp: f32,
    reverb_mix: f32,
    rhythm_active: bool,
    trem_inc: f32,
    trem_depth: f32,
    stutter_inc: f32,
    stutter_duty: f32,
    stutter_depth: f32,
    output_gain: f32,
    dry_wet: f32,
}

impl CompiledVoiceFx {
    pub const fn bypass() -> Self {
        Self {
            bypass: true,
            pitch_active: false,
            pitch_ratio: 1.0,
            tone_active: false,
            hpf: BiquadCoeffs::unity(),
            low_shelf: BiquadCoeffs::unity(),
            mid_peak: BiquadCoeffs::unity(),
            high_shelf: BiquadCoeffs::unity(),
            lpf: BiquadCoeffs::unity(),
            ring_active: false,
            ring_inc: 0.0,
            ring_mix: 0.0,
            robot_active: false,
            robot_delay: 400.0,
            robot_res: 0.0,
            robot_damp: 0.3,
            robot_mix: 0.0,
            drive_active: false,
            drive_gain: 1.0,
            drive_hardness: 0.0,
            drive_comp: 1.0,
            drive_mix: 0.0,
            crush_active: false,
            crush_levels: 32768.0,
            crush_downsample: 1,
            crush_mix: 0.0,
            mod_active: false,
            mod_inc: 0.0,
            mod_depth_samples: 0.0,
            mod_base_samples: 288.0,
            mod_feedback: 0.0,
            mod_mix: 0.0,
            echo_active: false,
            echo_delay_samples: 7680,
            echo_feedback: 0.0,
            echo_damp: 0.35,
            echo_mix: 0.0,
            reverb_active: false,
            reverb_size: 0.6,
            reverb_decay: 0.0,
            reverb_damp: 0.45,
            reverb_mix: 0.0,
            rhythm_active: false,
            trem_inc: 0.0,
            trem_depth: 0.0,
            stutter_inc: 0.0,
            stutter_duty: 0.5,
            stutter_depth: 0.0,
            output_gain: 1.0,
            dry_wet: 0.0,
        }
    }

    pub fn from_preset(preset: VoiceFxPreset) -> Self {
        Self::compile(&preset.params())
    }

    pub fn compile(raw: &VoiceFxParams) -> Self {
        let p = raw.sanitized();
        if p.is_bypass() {
            return Self::bypass();
        }
        let pitch_active = p.pitch_enabled && p.pitch_semitones.abs() > 1e-3;
        let pitch_ratio = 2.0_f32.powf(p.pitch_semitones / 12.0);
        let low_db = (p.low_shelf_db - p.spectral_tilt_db * 0.5).clamp(-20.0, 20.0);
        let high_db = (p.high_shelf_db + p.spectral_tilt_db * 0.5).clamp(-20.0, 20.0);
        let drive_gain = 1.0 + p.drive_amount * 7.0;
        let drive_comp = 1.0 / (1.0 + p.drive_amount * 1.15);
        Self {
            bypass: false,
            pitch_active,
            pitch_ratio,
            tone_active: p.tone_enabled,
            hpf: BiquadCoeffs::high_pass(p.hpf_hz, 0.707),
            low_shelf: BiquadCoeffs::low_shelf(p.low_shelf_hz, low_db, 0.707),
            mid_peak: BiquadCoeffs::peaking(p.mid_peak_hz, p.mid_peak_db, p.mid_peak_q),
            high_shelf: BiquadCoeffs::high_shelf(p.high_shelf_hz, high_db, 0.707),
            lpf: BiquadCoeffs::low_pass(p.lpf_hz, 0.707),
            ring_active: p.ring_enabled && p.ring_mix > 1e-4,
            ring_inc: 2.0 * PI * p.ring_freq_hz / SAMPLE_RATE,
            ring_mix: p.ring_mix,
            robot_active: p.robot_enabled && p.robot_mix > 1e-4,
            robot_delay: (SAMPLE_RATE / p.robot_freq_hz).clamp(120.0, (ROBOT_BUF_LEN - 4) as f32),
            robot_res: p.robot_resonance,
            robot_damp: p.robot_damping,
            robot_mix: p.robot_mix,
            drive_active: p.drive_enabled && p.drive_mix > 1e-4 && p.drive_amount > 1e-4,
            drive_gain,
            drive_hardness: p.drive_hardness,
            drive_comp,
            drive_mix: p.drive_mix,
            crush_active: p.crush_enabled && p.crush_mix > 1e-4,
            crush_levels: 2.0_f32.powf((p.crush_bits - 1.0).clamp(2.0, 15.0)),
            crush_downsample: u32::from(p.crush_downsample.max(1)),
            crush_mix: p.crush_mix,
            mod_active: p.mod_enabled && p.mod_mix > 1e-4,
            mod_inc: 2.0 * PI * p.mod_rate_hz / SAMPLE_RATE,
            mod_depth_samples: p.mod_depth_ms * 48.0,
            mod_base_samples: p.mod_base_delay_ms * 48.0,
            mod_feedback: p.mod_feedback,
            mod_mix: p.mod_mix,
            echo_active: p.echo_enabled && p.echo_mix > 1e-4,
            echo_delay_samples: ((p.echo_delay_ms * 48.0).round() as u32)
                .clamp(48, (ECHO_BUF_LEN - 1) as u32),
            echo_feedback: p.echo_feedback,
            echo_damp: p.echo_damping,
            echo_mix: p.echo_mix,
            reverb_active: p.reverb_enabled && p.reverb_mix > 1e-4,
            reverb_size: p.reverb_size,
            reverb_decay: p.reverb_decay,
            reverb_damp: p.reverb_damping,
            reverb_mix: p.reverb_mix,
            rhythm_active: p.rhythm_enabled && (p.tremolo_depth > 1e-4 || p.stutter_depth > 1e-4),
            trem_inc: 2.0 * PI * p.tremolo_rate_hz / SAMPLE_RATE,
            trem_depth: p.tremolo_depth,
            stutter_inc: p.stutter_rate_hz / SAMPLE_RATE,
            stutter_duty: p.stutter_duty,
            stutter_depth: p.stutter_depth,
            output_gain: 10.0_f32.powf(p.output_gain_db / 20.0),
            dry_wet: p.dry_wet,
        }
    }
}

/// 100% safe-Rust lock-free seqlock slot transferring [`CompiledVoiceFx`] to the audio thread.
///
/// The audio thread never blocks, never allocates, never executes trig/powf, and always gets a
/// consistent snapshot (falling back to the previous cached value if a UI write is in progress).
pub struct CompiledFxSlot {
    generation: AtomicU64,
    flags: AtomicU32,
    floats: [AtomicU32; 57],
    ints: [AtomicU32; 2],
}

impl Default for CompiledFxSlot {
    fn default() -> Self {
        Self::new_bypass()
    }
}

impl CompiledFxSlot {
    pub const fn new_bypass() -> Self {
        const ZERO: AtomicU32 = AtomicU32::new(0);
        Self {
            generation: AtomicU64::new(0),
            flags: AtomicU32::new(1), // bit 0 = bypass
            floats: [ZERO; 57],
            ints: [AtomicU32::new(1), AtomicU32::new(7680)],
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire) & !1
    }

    pub fn store(&self, fx: &CompiledVoiceFx) {
        let mut cur = self.generation.load(Ordering::Relaxed);
        // If another UI writer happens to overlap, bump safely.
        if cur & 1 != 0 {
            cur = cur.wrapping_add(1);
        }
        self.generation
            .store(cur.wrapping_add(1), Ordering::Release);

        let mut flags = 0u32;
        if fx.bypass {
            flags |= 1 << 0;
        }
        if fx.pitch_active {
            flags |= 1 << 1;
        }
        if fx.tone_active {
            flags |= 1 << 2;
        }
        if fx.ring_active {
            flags |= 1 << 3;
        }
        if fx.robot_active {
            flags |= 1 << 4;
        }
        if fx.drive_active {
            flags |= 1 << 5;
        }
        if fx.crush_active {
            flags |= 1 << 6;
        }
        if fx.mod_active {
            flags |= 1 << 7;
        }
        if fx.echo_active {
            flags |= 1 << 8;
        }
        if fx.reverb_active {
            flags |= 1 << 9;
        }
        if fx.rhythm_active {
            flags |= 1 << 10;
        }
        self.flags.store(flags, Ordering::Relaxed);

        let vals: [f32; 57] = [
            fx.pitch_ratio,
            fx.hpf.b0,
            fx.hpf.b1,
            fx.hpf.b2,
            fx.hpf.a1,
            fx.hpf.a2,
            fx.low_shelf.b0,
            fx.low_shelf.b1,
            fx.low_shelf.b2,
            fx.low_shelf.a1,
            fx.low_shelf.a2,
            fx.mid_peak.b0,
            fx.mid_peak.b1,
            fx.mid_peak.b2,
            fx.mid_peak.a1,
            fx.mid_peak.a2,
            fx.high_shelf.b0,
            fx.high_shelf.b1,
            fx.high_shelf.b2,
            fx.high_shelf.a1,
            fx.high_shelf.a2,
            fx.lpf.b0,
            fx.lpf.b1,
            fx.lpf.b2,
            fx.lpf.a1,
            fx.lpf.a2,
            fx.ring_inc,
            fx.ring_mix,
            fx.robot_delay,
            fx.robot_res,
            fx.robot_damp,
            fx.robot_mix,
            fx.drive_gain,
            fx.drive_hardness,
            fx.drive_comp,
            fx.drive_mix,
            fx.crush_levels,
            fx.crush_mix,
            fx.mod_inc,
            fx.mod_depth_samples,
            fx.mod_base_samples,
            fx.mod_feedback,
            fx.mod_mix,
            fx.echo_feedback,
            fx.echo_damp,
            fx.echo_mix,
            fx.reverb_size,
            fx.reverb_decay,
            fx.reverb_damp,
            fx.reverb_mix,
            fx.trem_inc,
            fx.trem_depth,
            fx.stutter_inc,
            fx.stutter_duty,
            fx.stutter_depth,
            fx.output_gain,
            fx.dry_wet,
        ];
        for (slot, val) in self.floats.iter().zip(vals) {
            slot.store(val.to_bits(), Ordering::Relaxed);
        }
        self.ints[0].store(fx.crush_downsample, Ordering::Relaxed);
        self.ints[1].store(fx.echo_delay_samples, Ordering::Relaxed);
        self.generation
            .store(cur.wrapping_add(2), Ordering::Release);
    }

    pub fn load_if_changed(&self, last_gen: &mut u64, cache: &mut CompiledVoiceFx) {
        let g1 = self.generation.load(Ordering::Acquire);
        if (g1 & 1) != 0 || g1 == *last_gen {
            return;
        }
        let flags = self.flags.load(Ordering::Relaxed);
        let f = |i: usize| f32::from_bits(self.floats[i].load(Ordering::Relaxed));
        let crush_downsample = self.ints[0].load(Ordering::Relaxed).clamp(1, 24);
        let echo_delay_samples = self.ints[1]
            .load(Ordering::Relaxed)
            .clamp(48, (ECHO_BUF_LEN - 1) as u32);
        let g2 = self.generation.load(Ordering::Acquire);
        if g1 != g2 {
            return;
        }
        *last_gen = g2;
        if flags & 1 != 0 {
            *cache = CompiledVoiceFx::bypass();
            return;
        }
        *cache = CompiledVoiceFx {
            bypass: false,
            pitch_active: flags & (1 << 1) != 0,
            pitch_ratio: f(0),
            tone_active: flags & (1 << 2) != 0,
            hpf: BiquadCoeffs {
                b0: f(1),
                b1: f(2),
                b2: f(3),
                a1: f(4),
                a2: f(5),
            },
            low_shelf: BiquadCoeffs {
                b0: f(6),
                b1: f(7),
                b2: f(8),
                a1: f(9),
                a2: f(10),
            },
            mid_peak: BiquadCoeffs {
                b0: f(11),
                b1: f(12),
                b2: f(13),
                a1: f(14),
                a2: f(15),
            },
            high_shelf: BiquadCoeffs {
                b0: f(16),
                b1: f(17),
                b2: f(18),
                a1: f(19),
                a2: f(20),
            },
            lpf: BiquadCoeffs {
                b0: f(21),
                b1: f(22),
                b2: f(23),
                a1: f(24),
                a2: f(25),
            },
            ring_active: flags & (1 << 3) != 0,
            ring_inc: f(26),
            ring_mix: f(27),
            robot_active: flags & (1 << 4) != 0,
            robot_delay: f(28),
            robot_res: f(29),
            robot_damp: f(30),
            robot_mix: f(31),
            drive_active: flags & (1 << 5) != 0,
            drive_gain: f(32),
            drive_hardness: f(33),
            drive_comp: f(34),
            drive_mix: f(35),
            crush_active: flags & (1 << 6) != 0,
            crush_levels: f(36),
            crush_downsample,
            crush_mix: f(37),
            mod_active: flags & (1 << 7) != 0,
            mod_inc: f(38),
            mod_depth_samples: f(39),
            mod_base_samples: f(40),
            mod_feedback: f(41),
            mod_mix: f(42),
            echo_active: flags & (1 << 8) != 0,
            echo_delay_samples,
            echo_feedback: f(43),
            echo_damp: f(44),
            echo_mix: f(45),
            reverb_active: flags & (1 << 9) != 0,
            reverb_size: f(46),
            reverb_decay: f(47),
            reverb_damp: f(48),
            reverb_mix: f(49),
            rhythm_active: flags & (1 << 10) != 0,
            trem_inc: f(50),
            trem_depth: f(51),
            stutter_inc: f(52),
            stutter_duty: f(53),
            stutter_depth: f(54),
            output_gain: f(55),
            dry_wet: f(56),
        };
    }
}

#[derive(Clone, Copy, Default)]
struct BiquadState {
    z1: f32,
    z2: f32,
}

impl BiquadState {
    #[inline]
    fn process(&mut self, c: BiquadCoeffs, x: f32) -> f32 {
        let y = c.b0 * x + self.z1;
        self.z1 = c.b1 * x - c.a1 * y + self.z2;
        self.z2 = c.b2 * x - c.a2 * y;
        if y.is_finite() {
            y
        } else {
            self.z1 = 0.0;
            self.z2 = 0.0;
            0.0
        }
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

struct EngineSlot {
    // 1. Pitch (dual-tap Hann OLA)
    pitch_buf: Box<[f32; PITCH_BUF_LEN]>,
    pitch_write: usize,
    pitch_phase: f32,
    // 2. Tone
    hpf: BiquadState,
    low_shelf: BiquadState,
    mid_peak: BiquadState,
    high_shelf: BiquadState,
    lpf: BiquadState,
    // 3. Ring mod
    ring_phase: f32,
    // 4. Robot comb
    robot_buf: Box<[f32; ROBOT_BUF_LEN]>,
    robot_write: usize,
    robot_lp: f32,
    // 6. Bitcrusher
    crush_hold: f32,
    crush_count: u32,
    // 7. Chorus / Flanger
    mod_buf: Box<[f32; MOD_BUF_LEN]>,
    mod_write: usize,
    mod_phase: f32,
    // 8. Echo / Slapback
    echo_buf: Box<[f32; ECHO_BUF_LEN]>,
    echo_write: usize,
    echo_lp: f32,
    // 9. Schroeder reverb (4 parallel combs + 2 serial all-pass)
    comb_bufs: Box<[[f32; MAX_COMB_LEN]; 4]>,
    comb_pos: [usize; 4],
    comb_lp: [f32; 4],
    ap_bufs: Box<[[f32; MAX_ALLPASS_LEN]; 2]>,
    ap_pos: [usize; 2],
    // 10. Rhythm
    trem_phase: f32,
    stutter_phase: f32,
    stutter_env: f32,
}

impl EngineSlot {
    fn new() -> Self {
        Self {
            pitch_buf: Box::new([0.0; PITCH_BUF_LEN]),
            pitch_write: 0,
            pitch_phase: 0.0,
            hpf: BiquadState::default(),
            low_shelf: BiquadState::default(),
            mid_peak: BiquadState::default(),
            high_shelf: BiquadState::default(),
            lpf: BiquadState::default(),
            ring_phase: 0.0,
            robot_buf: Box::new([0.0; ROBOT_BUF_LEN]),
            robot_write: 0,
            robot_lp: 0.0,
            crush_hold: 0.0,
            crush_count: 0,
            mod_buf: Box::new([0.0; MOD_BUF_LEN]),
            mod_write: 0,
            mod_phase: 0.0,
            echo_buf: Box::new([0.0; ECHO_BUF_LEN]),
            echo_write: 0,
            echo_lp: 0.0,
            comb_bufs: Box::new([[0.0; MAX_COMB_LEN]; 4]),
            comb_pos: [0; 4],
            comb_lp: [0.0; 4],
            ap_bufs: Box::new([[0.0; MAX_ALLPASS_LEN]; 2]),
            ap_pos: [0; 2],
            trem_phase: 0.0,
            stutter_phase: 0.0,
            stutter_env: 1.0,
        }
    }

    fn reset(&mut self) {
        self.pitch_buf.fill(0.0);
        self.pitch_write = 0;
        self.pitch_phase = 0.0;
        self.hpf.reset();
        self.low_shelf.reset();
        self.mid_peak.reset();
        self.high_shelf.reset();
        self.lpf.reset();
        self.ring_phase = 0.0;
        self.robot_buf.fill(0.0);
        self.robot_write = 0;
        self.robot_lp = 0.0;
        self.crush_hold = 0.0;
        self.crush_count = 0;
        self.mod_buf.fill(0.0);
        self.mod_write = 0;
        self.mod_phase = 0.0;
        self.echo_buf.fill(0.0);
        self.echo_write = 0;
        self.echo_lp = 0.0;
        for b in self.comb_bufs.iter_mut() {
            b.fill(0.0);
        }
        self.comb_pos = [0; 4];
        self.comb_lp = [0.0; 4];
        for b in self.ap_bufs.iter_mut() {
            b.fill(0.0);
        }
        self.ap_pos = [0; 2];
        self.trem_phase = 0.0;
        self.stutter_phase = 0.0;
        self.stutter_env = 1.0;
    }

    #[inline]
    fn read_frac<const N: usize>(buf: &[f32; N], write: usize, delay: f32) -> f32 {
        let d = delay.clamp(1.0, (N - 2) as f32);
        let d_int = d as usize;
        let frac = d - d_int as f32;
        let i0 = (write + N - d_int) % N;
        let i1 = (i0 + N - 1) % N;
        buf[i0] + frac * (buf[i1] - buf[i0])
    }

    #[inline]
    fn process_sample(&mut self, dry: f32, fx: &CompiledVoiceFx) -> f32 {
        if fx.bypass {
            return dry;
        }
        let mut x = if dry.is_finite() { dry } else { 0.0 };

        // 1. Dual-tap Hann OLA pitch shifter (unity at ratio == 1.0).
        if fx.pitch_active {
            self.pitch_buf[self.pitch_write] = x;
            let rate = (1.0 - fx.pitch_ratio) / PITCH_WINDOW as f32;
            self.pitch_phase = (self.pitch_phase + rate).rem_euclid(1.0);
            let p0 = self.pitch_phase;
            let p1 = (p0 + 0.5).rem_euclid(1.0);
            let w0 = 0.5 - 0.5 * (2.0 * PI * p0).cos();
            let w1 = 0.5 - 0.5 * (2.0 * PI * p1).cos();
            let d0 = 48.0 + p0 * PITCH_WINDOW as f32;
            let d1 = 48.0 + p1 * PITCH_WINDOW as f32;
            let s0 = Self::read_frac(&self.pitch_buf, self.pitch_write, d0);
            let s1 = Self::read_frac(&self.pitch_buf, self.pitch_write, d1);
            x = s0 * w0 + s1 * w1;
            self.pitch_write = (self.pitch_write + 1) % PITCH_BUF_LEN;
        }

        // 2. Tone & spectral tilt biquad chain.
        if fx.tone_active {
            x = self.hpf.process(fx.hpf, x);
            x = self.low_shelf.process(fx.low_shelf, x);
            x = self.mid_peak.process(fx.mid_peak, x);
            x = self.high_shelf.process(fx.high_shelf, x);
            x = self.lpf.process(fx.lpf, x);
        }

        // 3. Ring modulation.
        if fx.ring_active {
            let carrier = self.ring_phase.sin();
            self.ring_phase += fx.ring_inc;
            if self.ring_phase >= 2.0 * PI {
                self.ring_phase -= 2.0 * PI;
            }
            let wet = x * carrier;
            x += fx.ring_mix * (wet - x);
        }

        // 4. Robot resonance (tuned damped feedback comb).
        if fx.robot_active {
            let delayed = Self::read_frac(&self.robot_buf, self.robot_write, fx.robot_delay);
            self.robot_lp += (1.0 - fx.robot_damp) * (delayed - self.robot_lp);
            let next = (x + fx.robot_res * self.robot_lp).clamp(-2.0, 2.0);
            self.robot_buf[self.robot_write] = if next.is_finite() { next } else { 0.0 };
            self.robot_write = (self.robot_write + 1) % ROBOT_BUF_LEN;
            x += fx.robot_mix * (delayed - x);
        }

        // 5. Drive (smooth tanh → harder saturation with gain comp).
        if fx.drive_active {
            let driven = x * fx.drive_gain;
            let soft = driven.tanh();
            let hard = driven.clamp(-1.0, 1.0);
            let wet = (soft + fx.drive_hardness * (hard - soft)) * fx.drive_comp;
            x += fx.drive_mix * (wet - x);
        }

        // 6. Bitcrusher (stable across frame boundaries).
        if fx.crush_active {
            if self.crush_count == 0 {
                self.crush_hold = (x * fx.crush_levels).round() / fx.crush_levels;
            }
            self.crush_count = (self.crush_count + 1) % fx.crush_downsample;
            x += fx.crush_mix * (self.crush_hold - x);
        }

        // 7. Chorus / Flanger.
        if fx.mod_active {
            let lfo = self.mod_phase.sin();
            self.mod_phase += fx.mod_inc;
            if self.mod_phase >= 2.0 * PI {
                self.mod_phase -= 2.0 * PI;
            }
            let delay = fx.mod_base_samples + lfo * fx.mod_depth_samples;
            let delayed = Self::read_frac(&self.mod_buf, self.mod_write, delay);
            let fb = (x + fx.mod_feedback * delayed).clamp(-2.0, 2.0);
            self.mod_buf[self.mod_write] = if fb.is_finite() { fb } else { 0.0 };
            self.mod_write = (self.mod_write + 1) % MOD_BUF_LEN;
            x += fx.mod_mix * (delayed - x);
        }

        // 8. Echo / Slapback (up to 450 ms damped mono delay).
        if fx.echo_active {
            let read_idx =
                (self.echo_write + ECHO_BUF_LEN - fx.echo_delay_samples as usize) % ECHO_BUF_LEN;
            let delayed = self.echo_buf[read_idx];
            self.echo_lp += (1.0 - fx.echo_damp) * (delayed - self.echo_lp);
            let fb = (x + fx.echo_feedback * self.echo_lp).clamp(-2.0, 2.0);
            self.echo_buf[self.echo_write] = if fb.is_finite() { fb } else { 0.0 };
            self.echo_write = (self.echo_write + 1) % ECHO_BUF_LEN;
            x += fx.echo_mix * delayed;
        }

        // 9. Schroeder reverb (4 parallel damped combs + 2 serial all-pass).
        if fx.reverb_active {
            let mut sum = 0.0;
            for i in 0..4 {
                let len =
                    ((COMB_LENS[i] as f32 * fx.reverb_size) as usize).clamp(128, COMB_LENS[i]);
                let pos = self.comb_pos[i];
                let out = self.comb_bufs[i][pos];
                self.comb_lp[i] += (1.0 - fx.reverb_damp) * (out - self.comb_lp[i]);
                let next = (x + fx.reverb_decay * self.comb_lp[i]).clamp(-2.0, 2.0);
                self.comb_bufs[i][pos] = if next.is_finite() { next } else { 0.0 };
                self.comb_pos[i] = (pos + 1) % len;
                sum += out;
            }
            let mut rev = sum * 0.25;
            for i in 0..2 {
                let len = ALLPASS_LENS[i];
                let pos = self.ap_pos[i];
                let buf_out = self.ap_bufs[i][pos];
                let next = (rev + 0.5 * buf_out).clamp(-2.0, 2.0);
                self.ap_bufs[i][pos] = if next.is_finite() { next } else { 0.0 };
                self.ap_pos[i] = (pos + 1) % len;
                rev = buf_out - 0.5 * next;
            }
            x += fx.reverb_mix * (rev - x);
        }

        // 10. Rhythm (tremolo + smoothed stutter) & output gain / dry-wet.
        if fx.rhythm_active {
            if fx.trem_depth > 1e-4 {
                let lfo = 0.5 + 0.5 * self.trem_phase.sin();
                self.trem_phase += fx.trem_inc;
                if self.trem_phase >= 2.0 * PI {
                    self.trem_phase -= 2.0 * PI;
                }
                x *= 1.0 - fx.trem_depth * lfo;
            }
            if fx.stutter_depth > 1e-4 && fx.stutter_inc > 0.0 {
                self.stutter_phase = (self.stutter_phase + fx.stutter_inc).rem_euclid(1.0);
                let target = if self.stutter_phase < fx.stutter_duty {
                    1.0
                } else {
                    1.0 - fx.stutter_depth
                };
                // Smooth envelope (~3 ms) to avoid harsh clicks.
                self.stutter_env += 0.03 * (target - self.stutter_env);
                x *= self.stutter_env;
            }
        }

        let out = (dry + fx.dry_wet * (x - dry)) * fx.output_gain;
        if out.is_finite() {
            out
        } else {
            self.reset();
            0.0
        }
    }
}

/// Zero-allocation real-time processor with two preallocated engine slots and 720-sample crossfade.
pub struct VoiceFxProcessor {
    slots: [EngineSlot; 2],
    active_slot: usize,
    active_fx: CompiledVoiceFx,
    outgoing_fx: CompiledVoiceFx,
    fade_pos: usize,
    fading: bool,
}

impl Default for VoiceFxProcessor {
    fn default() -> Self {
        Self::new()
    }
}

impl VoiceFxProcessor {
    pub fn new() -> Self {
        Self {
            slots: [EngineSlot::new(), EngineSlot::new()],
            active_slot: 0,
            active_fx: CompiledVoiceFx::bypass(),
            outgoing_fx: CompiledVoiceFx::bypass(),
            fade_pos: 0,
            fading: false,
        }
    }

    pub fn is_steady_bypass(&self) -> bool {
        self.active_fx.bypass && !self.fading
    }

    pub fn reset(&mut self) {
        self.slots[0].reset();
        self.slots[1].reset();
        self.fade_pos = 0;
        self.fading = false;
    }

    /// Processes a 960-sample frame using a built-in [`VoiceFxPreset`].
    pub fn process(&mut self, frame: &mut [f32; FRAME_LEN], preset: VoiceFxPreset) {
        let fx = CompiledVoiceFx::from_preset(preset);
        self.process_compiled(frame, &fx);
    }

    /// Processes a 960-sample frame using a precompiled [`CompiledVoiceFx`] snapshot.
    /// Zero allocations, zero locks, bit-identical steady Off bypass.
    pub fn process_compiled(&mut self, frame: &mut [f32; FRAME_LEN], next: &CompiledVoiceFx) {
        if *next != self.active_fx {
            let old_slot = self.active_slot;
            let new_slot = 1 - old_slot;
            self.outgoing_fx = self.active_fx;
            self.active_fx = *next;
            self.active_slot = new_slot;
            self.slots[new_slot].reset();
            self.fade_pos = 0;
            self.fading = true;
        }

        // Steady Off bypass: return immediately with bit-identical input and no limiting.
        if self.active_fx.bypass && !self.fading {
            return;
        }

        if !self.fading {
            let slot = &mut self.slots[self.active_slot];
            for sample in frame.iter_mut() {
                *sample = slot.process_sample(*sample, &self.active_fx);
            }
            return;
        }

        let new_idx = self.active_slot;
        let active_fx = self.active_fx;
        let outgoing_fx = self.outgoing_fx;
        let (slot_a, slot_b) = {
            let (left, right) = self.slots.split_at_mut(1);
            if new_idx == 0 {
                (&mut left[0], &mut right[0])
            } else {
                (&mut right[0], &mut left[0])
            }
        };

        for sample in frame.iter_mut() {
            let dry = *sample;
            if self.fade_pos < CROSSFADE_SAMPLES {
                let t = self.fade_pos as f32 / CROSSFADE_SAMPLES as f32;
                let mix = t * t * (3.0 - 2.0 * t); // smoothstep over 720 samples
                let out_old = slot_b.process_sample(dry, &outgoing_fx);
                let out_new = slot_a.process_sample(dry, &active_fx);
                *sample = out_old + mix * (out_new - out_old);
                self.fade_pos += 1;
                if self.fade_pos == CROSSFADE_SAMPLES {
                    slot_b.reset();
                    self.fading = false;
                }
            } else {
                *sample = slot_a.process_sample(dry, &active_fx);
            }
        }
    }
}

/// Soft-limits local monitor audio (`Hear Myself`) to protect ears against loud feedback/effects.
pub fn monitor_limit(frame: &mut [f32; FRAME_LEN]) {
    for x in frame.iter_mut() {
        if !x.is_finite() {
            *x = 0.0;
        } else if x.abs() > 0.85 {
            *x = x.signum() * (0.85 + 0.10 * ((x.abs() - 0.85) * 10.0).tanh());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_frame(freq_hz: f32, amp: f32, frame_idx: usize) -> [f32; FRAME_LEN] {
        std::array::from_fn(|i| {
            let n = (frame_idx * FRAME_LEN + i) as f32;
            (2.0 * PI * freq_hz * n / SAMPLE_RATE).sin() * amp
        })
    }

    fn estimate_freq_zero_crossings(signal: &[f32]) -> f32 {
        let mut crossings = 0usize;
        for w in signal.windows(2) {
            if w[0] <= 0.0 && w[1] > 0.0 {
                crossings += 1;
            }
        }
        crossings as f32 * SAMPLE_RATE / signal.len() as f32
    }

    #[test]
    fn bank_has_exactly_27_presets_and_preserves_legacy_wire_ids() {
        assert_eq!(VoiceFxPreset::ALL.len(), 27);
        assert_eq!(VoiceFxPreset::Off as u8, 0);
        assert_eq!(VoiceFxPreset::StudioWarmth as u8, 1);
        assert_eq!(VoiceFxPreset::Radio as u8, 2);
        assert_eq!(VoiceFxPreset::Megaphone as u8, 3);
        assert_eq!(VoiceFxPreset::CaveEcho as u8, 4);
        assert_eq!(VoiceFxPreset::Radio.id(), "radio");
        assert_eq!(VoiceFxPreset::Radio.label(), "Radio Walkie-Talkie");
        // Legacy deserialization works for numeric and string forms.
        assert_eq!(
            serde_json::from_str::<VoiceFxPreset>("2").unwrap(),
            VoiceFxPreset::Radio
        );
        assert_eq!(
            serde_json::from_str::<VoiceFxPreset>("\"cave_echo\"").unwrap(),
            VoiceFxPreset::CaveEcho
        );
        assert_eq!(
            serde_json::from_str::<VoiceFxPreset>("\"unknown_future\"").unwrap(),
            VoiceFxPreset::Off
        );
    }

    #[test]
    fn steady_off_bypass_is_bit_identical() {
        let mut proc = VoiceFxProcessor::new();
        let original = sine_frame(440.0, 0.99, 0);
        let mut frame = original;
        proc.process(&mut frame, VoiceFxPreset::Off);
        for (a, b) in original.iter().zip(frame.iter()) {
            assert_eq!(a.to_bits(), b.to_bits());
        }
    }

    #[test]
    fn all_27_builtins_produce_finite_distinct_output_over_long_tail() {
        let mut signatures = std::collections::HashSet::new();
        for preset in VoiceFxPreset::ALL {
            let sig = preset.params().canonical_signature();
            assert!(
                signatures.insert(sig),
                "duplicate normalized parameters for {:?}",
                preset
            );
            let mut proc = VoiceFxProcessor::new();
            let mut diff_energy = 0.0f64;
            for f in 0..45 {
                let input = sine_frame(330.0, 0.35, f);
                let mut out = input;
                proc.process(&mut out, preset);
                for (a, b) in input.iter().zip(out.iter()) {
                    assert!(b.is_finite(), "non-finite output in {:?}", preset);
                    assert!(b.abs() <= 4.0, "unbounded output in {:?}: {b}", preset);
                    let d = f64::from(*a - *b);
                    diff_energy += d * d;
                }
            }
            if preset == VoiceFxPreset::Off {
                assert_eq!(diff_energy, 0.0);
            } else {
                assert!(
                    diff_energy > 1e-3,
                    "preset {:?} had no audible effect",
                    preset
                );
            }
        }
    }

    #[test]
    fn pitch_shifter_moves_frequency_in_correct_direction() {
        let run = |semitones: f32| {
            let mut p = VoiceFxParams::default();
            p.pitch_enabled = true;
            p.pitch_semitones = semitones;
            let fx = CompiledVoiceFx::compile(&p);
            let mut proc = VoiceFxProcessor::new();
            let mut tail = Vec::new();
            for f in 0..20 {
                let mut frame = sine_frame(440.0, 0.4, f);
                proc.process_compiled(&mut frame, &fx);
                if f >= 8 {
                    tail.extend_from_slice(&frame);
                }
            }
            estimate_freq_zero_crossings(&tail)
        };
        let f_down = run(-7.0);
        let f_zero = run(0.0);
        let f_up = run(7.0);
        assert!(f_down < 360.0, "expected pitch down < 360 Hz, got {f_down}");
        assert!(
            (f_zero - 440.0).abs() < 10.0,
            "expected unity ~440 Hz, got {f_zero}"
        );
        assert!(f_up > 560.0, "expected pitch up > 560 Hz, got {f_up}");
    }

    #[test]
    fn crossfade_spans_720_samples_and_handles_rapid_reselection_and_nan() {
        let mut proc = VoiceFxProcessor::new();
        let mut f1 = sine_frame(440.0, 0.4, 0);
        proc.process(&mut f1, VoiceFxPreset::Radio);
        let mut f2 = sine_frame(440.0, 0.4, 1);
        proc.process(&mut f2, VoiceFxPreset::Megaphone);
        assert!(f2.iter().all(|s| s.is_finite()));
        // Inject NaN and verify recovery on next frame.
        let mut bad = [f32::NAN; FRAME_LEN];
        proc.process(&mut bad, VoiceFxPreset::CaveEcho);
        assert!(bad.iter().all(|s| s.is_finite()));
        let mut recovered = sine_frame(440.0, 0.3, 2);
        proc.process(&mut recovered, VoiceFxPreset::Off);
        assert!(recovered.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn all_online_catalog_recipes_compile_and_transform_audio() {
        let raw = include_str!("../../../voice_fx_catalog.json");
        let parsed: serde_json::Value = serde_json::from_str(raw).expect("valid catalog JSON");
        let recipes = parsed["recipes"].as_array().expect("catalog recipes array");
        assert!(recipes.len() >= 30);
        for item in recipes {
            let recipe: VoiceFxRecipe =
                serde_json::from_value(item.clone()).expect("deserialize online recipe");
            let fx = CompiledVoiceFx::compile(&recipe.params);
            assert!(
                !fx.bypass,
                "online recipe '{}' compiled to bypass!",
                recipe.meta.name
            );
            let mut proc = VoiceFxProcessor::new();
            let mut diff_energy = 0.0f64;
            for f in 0..35 {
                let input = sine_frame(300.0, 0.35, f);
                let mut out = input;
                proc.process_compiled(&mut out, &fx);
                for (a, b) in input.iter().zip(out.iter()) {
                    assert!(
                        b.is_finite(),
                        "non-finite output in online recipe '{}'",
                        recipe.meta.name
                    );
                    assert!(
                        b.abs() <= 4.0,
                        "unbounded output in online recipe '{}': {b}",
                        recipe.meta.name
                    );
                    let d = f64::from(*a - *b);
                    diff_energy += d * d;
                }
            }
            assert!(
                diff_energy > 1e-2,
                "online recipe '{}' produced negligible audio change ({diff_energy})",
                recipe.meta.name
            );
        }
    }
}
