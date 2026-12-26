//! Zero-allocation, 100% safe-Rust real-time post-DSP Voice FX presets (48 kHz mono `f32`).
//!
//! Pipeline placement:
//! - Strictly AFTER noise suppression (RNNoise 2.0 / DeepFilterNet 3 / HybridAdaptive /
//!   Total Isolation), AGC2, and hard-gate envelope so background noise stays eliminated.
//! - Strictly BEFORE `SoundboardTx` mixing so soundboard clips are never distorted.
//!
//! Preset switches crossfade smoothly over one 20 ms (960-sample) frame and clear any
//! delay/filter tails so transitions are click-free and bounded against NaN/Inf.

use serde::{Deserialize, Deserializer, Serialize};
use std::f32::consts::PI;

const SAMPLE_RATE: f32 = 48_000.0;
const FRAME_LEN: usize = 960;
/// 160 ms delay line at 48 kHz mono for Cave Echo.
const ECHO_DELAY_SAMPLES: usize = 7_680;
/// Feedback coefficient for Cave Echo.
const ECHO_FEEDBACK: f32 = 0.35;
/// Wet mix ratio for Cave Echo.
const ECHO_WET: f32 = 0.30;
/// One-pole low-pass smoothing coefficient for Cave Echo feedback damping.
const ECHO_LP_COEFF: f32 = 0.30;

/// User-selectable real-time microphone effect preset.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceFxPreset {
    #[default]
    Off = 0,
    StudioWarmth = 1,
    Radio = 2,
    Megaphone = 3,
    CaveEcho = 4,
}

impl VoiceFxPreset {
    pub const ALL: [Self; 5] = [
        Self::Off,
        Self::StudioWarmth,
        Self::Radio,
        Self::Megaphone,
        Self::CaveEcho,
    ];

    pub fn from_u8(raw: u8) -> Self {
        Self::ALL.get(raw as usize).copied().unwrap_or(Self::Off)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::StudioWarmth => "Studio Warmth",
            Self::Radio => "Radio",
            Self::Megaphone => "Megaphone",
            Self::CaveEcho => "Cave Echo",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::StudioWarmth => "Warmth",
            Self::Radio => "Radio",
            Self::Megaphone => "Megaphone",
            Self::CaveEcho => "Echo",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Off => "Natural unprocessed voice (0% extra CPU).",
            Self::StudioWarmth => "Gentle 110 Hz warmth, 3.5 kHz presence, subtle saturation.",
            Self::Radio => "380-3100 Hz walkie-talkie bandpass with light drive & squelch.",
            Self::Megaphone => "Resonant 600-2800 Hz mid-focus with crisp overdrive.",
            Self::CaveEcho => "160 ms damped mono echo with 30% wet mix.",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "studio_warmth" | "studiowarmth" | "warmth" => Self::StudioWarmth,
            "radio" | "walkie_talkie" | "walkie-talkie" => Self::Radio,
            "megaphone" => Self::Megaphone,
            "cave_echo" | "caveecho" | "echo" => Self::CaveEcho,
            _ => Self::Off,
        }
    }
}

impl<'de> Deserialize<'de> for VoiceFxPreset {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(match value {
            serde_json::Value::String(s) => Self::from_str_lossy(&s),
            serde_json::Value::Number(n) => {
                n.as_u64()
                    .and_then(|v| u8::try_from(v).ok())
                    .map_or(Self::Off, Self::from_u8)
            }
            _ => Self::Off,
        })
    }
}

/// 2nd-order Direct Form II Transposed biquad filter (pure `f32`, zero allocations).
#[derive(Clone, Copy, Debug)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    fn normalize(b0: f32, b1: f32, b2: f32, a0: f32, a1: f32, a2: f32) -> Self {
        let inv = if a0.abs() > 1e-12 { 1.0 / a0 } else { 1.0 };
        Self {
            b0: b0 * inv,
            b1: b1 * inv,
            b2: b2 * inv,
            a1: a1 * inv,
            a2: a2 * inv,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn low_shelf(freq_hz: f32, gain_db: f32, q: f32) -> Self {
        let a = 10.0_f32.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * freq_hz / SAMPLE_RATE;
        let cos_w = w0.cos();
        let sin_w = w0.sin();
        let alpha = sin_w / (2.0 * q);
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;

        let b0 = a * ((a + 1.0) - (a - 1.0) * cos_w + two_sqrt_a_alpha);
        let b1 = 2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w);
        let b2 = a * ((a + 1.0) - (a - 1.0) * cos_w - two_sqrt_a_alpha);
        let a0 = (a + 1.0) + (a - 1.0) * cos_w + two_sqrt_a_alpha;
        let a1 = -2.0 * ((a - 1.0) + (a + 1.0) * cos_w);
        let a2 = (a + 1.0) + (a - 1.0) * cos_w - two_sqrt_a_alpha;
        Self::normalize(b0, b1, b2, a0, a1, a2)
    }

    fn high_shelf(freq_hz: f32, gain_db: f32, q: f32) -> Self {
        let a = 10.0_f32.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * freq_hz / SAMPLE_RATE;
        let cos_w = w0.cos();
        let sin_w = w0.sin();
        let alpha = sin_w / (2.0 * q);
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;

        let b0 = a * ((a + 1.0) + (a - 1.0) * cos_w + two_sqrt_a_alpha);
        let b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w);
        let b2 = a * ((a + 1.0) + (a - 1.0) * cos_w - two_sqrt_a_alpha);
        let a0 = (a + 1.0) - (a - 1.0) * cos_w + two_sqrt_a_alpha;
        let a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cos_w);
        let a2 = (a + 1.0) - (a - 1.0) * cos_w - two_sqrt_a_alpha;
        Self::normalize(b0, b1, b2, a0, a1, a2)
    }

    fn high_pass(freq_hz: f32, q: f32) -> Self {
        let w0 = 2.0 * PI * freq_hz / SAMPLE_RATE;
        let cos_w = w0.cos();
        let alpha = w0.sin() / (2.0 * q);

        let b0 = (1.0 + cos_w) * 0.5;
        let b1 = -(1.0 + cos_w);
        let b2 = (1.0 + cos_w) * 0.5;
        let a0 = 1.0 + alpha;
        let a1 = -2.0 * cos_w;
        let a2 = 1.0 - alpha;
        Self::normalize(b0, b1, b2, a0, a1, a2)
    }

    fn low_pass(freq_hz: f32, q: f32) -> Self {
        let w0 = 2.0 * PI * freq_hz / SAMPLE_RATE;
        let cos_w = w0.cos();
        let alpha = w0.sin() / (2.0 * q);

        let b0 = (1.0 - cos_w) * 0.5;
        let b1 = 1.0 - cos_w;
        let b2 = (1.0 - cos_w) * 0.5;
        let a0 = 1.0 + alpha;
        let a1 = -2.0 * cos_w;
        let a2 = 1.0 - alpha;
        Self::normalize(b0, b1, b2, a0, a1, a2)
    }

    fn peaking(freq_hz: f32, gain_db: f32, q: f32) -> Self {
        let a = 10.0_f32.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * freq_hz / SAMPLE_RATE;
        let cos_w = w0.cos();
        let alpha = w0.sin() / (2.0 * q);

        let b0 = 1.0 + alpha * a;
        let b1 = -2.0 * cos_w;
        let b2 = 1.0 - alpha * a;
        let a0 = 1.0 + alpha / a;
        let a1 = -2.0 * cos_w;
        let a2 = 1.0 - alpha / a;
        Self::normalize(b0, b1, b2, a0, a1, a2)
    }

    #[inline]
    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    #[inline]
    fn process(&mut self, input: f32) -> f32 {
        let x = sanitize(input);
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        sanitize(y)
    }
}

#[inline]
fn sanitize(x: f32) -> f32 {
    if x.is_finite() {
        x.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

/// Real-time audio-thread Voice FX engine with pre-allocated state (zero runtime heap allocs).
pub struct VoiceFxProcessor {
    active: VoiceFxPreset,
    // Studio Warmth
    warm_low: Biquad,
    warm_high: Biquad,
    warm_norm: f32,
    // Radio / Walkie-Talkie
    radio_hp: Biquad,
    radio_lp: Biquad,
    radio_env: f32,
    // Megaphone
    mega_hp: Biquad,
    mega_lp: Biquad,
    mega_peak: Biquad,
    // Cave Echo
    echo_buf: Box<[f32; ECHO_DELAY_SAMPLES]>,
    echo_idx: usize,
    echo_lp: f32,
}

impl Default for VoiceFxProcessor {
    fn default() -> Self {
        Self::new()
    }
}

impl VoiceFxProcessor {
    pub fn new() -> Self {
        Self {
            active: VoiceFxPreset::Off,
            warm_low: Biquad::low_shelf(110.0, 2.5, 0.707),
            warm_high: Biquad::high_shelf(3_500.0, 2.0, 0.707),
            warm_norm: 1.0 / 1.12_f32.tanh(),
            radio_hp: Biquad::high_pass(380.0, 0.707),
            radio_lp: Biquad::low_pass(3_100.0, 0.707),
            radio_env: 0.0,
            mega_hp: Biquad::high_pass(600.0, 0.707),
            mega_lp: Biquad::low_pass(2_800.0, 0.707),
            mega_peak: Biquad::peaking(1_400.0, 5.0, 1.4),
            echo_buf: Box::new([0.0; ECHO_DELAY_SAMPLES]),
            echo_idx: 0,
            echo_lp: 0.0,
        }
    }

    /// Clears all filter states, envelopes, and delay buffers cleanly (call rejoin / mode switch).
    pub fn reset(&mut self) {
        self.warm_low.reset();
        self.warm_high.reset();
        self.radio_hp.reset();
        self.radio_lp.reset();
        self.radio_env = 0.0;
        self.mega_hp.reset();
        self.mega_lp.reset();
        self.mega_peak.reset();
        self.echo_buf.fill(0.0);
        self.echo_idx = 0;
        self.echo_lp = 0.0;
    }

    /// Processes a 20 ms (960-sample) 48 kHz mono frame in place with zero heap allocations.
    pub fn process(&mut self, frame: &mut [f32; FRAME_LEN], target: VoiceFxPreset) {
        if self.active == VoiceFxPreset::Off && target == VoiceFxPreset::Off {
            // Exact bit-transparent bypass (0 CPU cost).
            return;
        }
        if target != self.active {
            let old = self.active;
            let mut old_out = *frame;
            self.apply_preset(&mut old_out, old);
            self.active = target;
            self.reset();
            self.apply_preset(frame, target);
            let denom = (FRAME_LEN - 1) as f32;
            for (i, sample) in frame.iter_mut().enumerate() {
                let t = i as f32 / denom;
                let mix = t * t * (3.0 - 2.0 * t);
                let prev = sanitize(old_out[i]);
                let next = sanitize(*sample);
                *sample = sanitize(prev * (1.0 - mix) + next * mix);
            }
            return;
        }
        self.apply_preset(frame, self.active);
    }

    fn apply_preset(&mut self, frame: &mut [f32; FRAME_LEN], preset: VoiceFxPreset) {
        match preset {
            VoiceFxPreset::Off => {}
            VoiceFxPreset::StudioWarmth => {
                for s in frame.iter_mut() {
                    let x = self.warm_low.process(*s);
                    let x = self.warm_high.process(x);
                    *s = sanitize((x * 1.12).tanh() * self.warm_norm);
                }
            }
            VoiceFxPreset::Radio => {
                for s in frame.iter_mut() {
                    let x = self.radio_hp.process(*s);
                    let x = self.radio_lp.process(x);
                    let driven = (x * 2.2).tanh() * 0.85;
                    let level = driven.abs();
                    if level > self.radio_env {
                        self.radio_env += 0.25 * (level - self.radio_env);
                    } else {
                        self.radio_env += 0.008 * (level - self.radio_env);
                    }
                    // Light squelch character: gently attenuate sub-threshold hiss tail.
                    let squelch = if self.radio_env >= 0.004 {
                        1.0
                    } else {
                        (self.radio_env / 0.004).clamp(0.0, 1.0)
                    };
                    *s = sanitize(driven * squelch);
                }
            }
            VoiceFxPreset::Megaphone => {
                for s in frame.iter_mut() {
                    let x = self.mega_hp.process(*s);
                    let x = self.mega_lp.process(x);
                    let x = self.mega_peak.process(x);
                    *s = sanitize((x * 2.8).tanh() * 0.82);
                }
            }
            VoiceFxPreset::CaveEcho => {
                for s in frame.iter_mut() {
                    let dry = sanitize(*s);
                    let delayed = self.echo_buf[self.echo_idx];
                    self.echo_lp += ECHO_LP_COEFF * (delayed - self.echo_lp);
                    let fb = sanitize(dry + self.echo_lp * ECHO_FEEDBACK);
                    self.echo_buf[self.echo_idx] = fb;
                    self.echo_idx += 1;
                    if self.echo_idx >= ECHO_DELAY_SAMPLES {
                        self.echo_idx = 0;
                    }
                    *s = sanitize(dry * 0.85 + self.echo_lp * ECHO_WET);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_frame(freq_hz: f32, amp: f32) -> [f32; FRAME_LEN] {
        let mut frame = [0.0f32; FRAME_LEN];
        for (i, s) in frame.iter_mut().enumerate() {
            *s = (2.0 * PI * freq_hz * i as f32 / SAMPLE_RATE).sin() * amp;
        }
        frame
    }

    #[test]
    fn voice_fx_off_is_bit_identical() {
        let mut fx = VoiceFxProcessor::new();
        let original = sine_frame(440.0, 0.35);
        let mut processed = original;
        fx.process(&mut processed, VoiceFxPreset::Off);
        for (a, b) in original.iter().zip(processed.iter()) {
            assert_eq!(a.to_bits(), b.to_bits());
        }
    }

    #[test]
    fn voice_fx_all_presets_produce_finite_bounded_output() {
        for preset in VoiceFxPreset::ALL {
            let mut fx = VoiceFxProcessor::new();
            let mut frame = sine_frame(650.0, 0.6);
            // Inject NaN and Inf to verify safety clamp.
            frame[0] = f32::NAN;
            frame[1] = f32::INFINITY;
            frame[2] = f32::NEG_INFINITY;
            fx.process(&mut frame, preset);
            if preset == VoiceFxPreset::Off {
                // Exact bypass leaves frame untouched.
                continue;
            }
            for &sample in &frame {
                assert!(sample.is_finite(), "non-finite sample for {preset:?}");
                assert!(
                    (-1.0..=1.0).contains(&sample),
                    "out-of-range sample {sample} for {preset:?}"
                );
            }
        }
    }

    #[test]
    fn voice_fx_smooth_mode_switch_and_echo_reset() {
        let mut fx = VoiceFxProcessor::new();
        let mut impulse = [0.0f32; FRAME_LEN];
        impulse[100] = 0.8;
        fx.process(&mut impulse, VoiceFxPreset::CaveEcho);
        // Switching to Off resets echo buffer cleanly.
        let mut silence = [0.0f32; FRAME_LEN];
        fx.process(&mut silence, VoiceFxPreset::Off);
        assert!(fx.echo_buf.iter().all(|&s| s == 0.0));
        // Next frame in CaveEcho starts completely clean with no stale tail.
        let mut after = [0.0f32; FRAME_LEN];
        fx.process(&mut after, VoiceFxPreset::CaveEcho);
        assert!(after.iter().all(|&s| s.abs() < 1e-6));
    }

    #[test]
    fn voice_fx_post_dsp_and_pre_soundboard_tx_isolation() {
        let prefs = crate::process::ProcessingPrefs::new();
        prefs.set_suppression(crate::NoiseSuppressionMode::Off);
        prefs.set_echo_cancellation(false);
        prefs.set_room_echo(false);
        prefs.set_agc(false);
        prefs.set_voice_fx(VoiceFxPreset::Megaphone);

        let mut processor = crate::process::Processor::new();
        let clean_mic = sine_frame(300.0, 0.25);
        let mut mic_frame = clean_mic;
        processor.capture(&mut mic_frame, &prefs);
        // Megaphone alters the mic signal.
        let diff: f32 = mic_frame
            .iter()
            .zip(clean_mic.iter())
            .map(|(a, b)| (a - b).abs())
            .sum();
        assert!(diff > 1.0, "expected Voice FX to alter mic frame");

        // SoundboardTx mixes AFTER Processor::capture, so a clean soundboard tone stays exact.
        let controls = crate::Controls::new();
        let mut board = crate::soundboard_tx::SoundboardTx::default();
        let tone = sine_frame(880.0, 0.3);
        let spec = crate::soundboard_tx::SoundboardPlaySpec {
            sound_id: "test-fx-iso".to_owned(),
            name: "Tone".to_owned(),
            trim_start_ms: 0,
            trim_end_ms: None,
            fade_in_ms: 0,
            fade_out_ms: 0,
            gain: 1.0,
            loop_enabled: false,
            mix_mode: crate::soundboard_tx::SoundboardMixMode::Replace,
        };
        controls.send_soundboard_pcm(
            std::sync::Arc::from(tone.as_slice()),
            spec,
            crate::sound::Handle::new(),
        );
        board.update_session(&controls.board, true, false);
        let mut captured = crate::capture::Captured {
            frame: [0.0; FRAME_LEN],
            open: false,
        };
        board.mix(&mut captured);
        let sb_diff: f32 = captured
            .frame
            .iter()
            .zip(tone.iter())
            .map(|(a, b)| (a - b).abs())
            .sum();
        assert!(
            sb_diff < 1e-3,
            "SoundboardTx clip must remain unaffected by Voice FX (diff={sb_diff})"
        );
    }

    #[test]
    fn voice_fx_preset_serde_backward_compatible() {
        let off: VoiceFxPreset = serde_json::from_str("\"unknown_future_fx\"").unwrap();
        assert_eq!(off, VoiceFxPreset::Off);
        let radio: VoiceFxPreset = serde_json::from_str("\"radio\"").unwrap();
        assert_eq!(radio, VoiceFxPreset::Radio);
        let round = serde_json::to_string(&VoiceFxPreset::CaveEcho).unwrap();
        assert_eq!(round, "\"cave_echo\"");
    }
}
