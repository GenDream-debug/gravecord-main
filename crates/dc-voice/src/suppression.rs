//! Offline suppression profiles. UI order is independent of legacy storage indices.
use crate::Frame;
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum NoiseSuppressionMode {
    Off,
    Standard,
    RnNoise2Light,
    RnNoise2Balanced,
    RnNoise2Aggressive,
    KrispLight,
    #[default]
    KrispBalanced,
    KrispAggressive,
    KrispStudio,
    HybridAdaptive,
    TotalIsolation,
    Dpdfnet,
}

use NoiseSuppressionMode as Mode;

impl Mode {
    pub const ALL: [Self; 12] = [
        Self::Off,
        Self::Standard,
        Self::RnNoise2Light,
        Self::RnNoise2Balanced,
        Self::RnNoise2Aggressive,
        Self::KrispLight,
        Self::KrispBalanced,
        Self::KrispAggressive,
        Self::KrispStudio,
        Self::HybridAdaptive,
        Self::TotalIsolation,
        Self::Dpdfnet,
    ];

    // Source compatibility with existing callers and measurement harnesses.
    #[allow(non_upper_case_globals)]
    pub const DeepFilterNet: Self = Self::KrispBalanced;
    #[allow(non_upper_case_globals)]
    pub const None: Self = Self::Off;

    pub fn is_deep(self) -> bool {
        matches!(
            self,
            Self::KrispLight
                | Self::KrispBalanced
                | Self::KrispAggressive
                | Self::KrispStudio
                | Self::HybridAdaptive
                | Self::TotalIsolation
        )
    }

    pub(crate) fn is_rn(self) -> bool {
        matches!(
            self,
            Self::RnNoise2Light
                | Self::RnNoise2Balanced
                | Self::RnNoise2Aggressive
                | Self::HybridAdaptive
                | Self::TotalIsolation
        )
    }

    pub(crate) fn is_cascaded(self) -> bool {
        matches!(self, Self::HybridAdaptive | Self::TotalIsolation)
    }

    pub(crate) fn uses_pre_hpf(self) -> bool {
        matches!(
            self,
            Self::RnNoise2Balanced
                | Self::RnNoise2Aggressive
                | Self::KrispBalanced
                | Self::KrispAggressive
                | Self::KrispStudio
                | Self::HybridAdaptive
                | Self::TotalIsolation
        )
    }

    pub(crate) fn uses_hard_gate(self) -> bool {
        matches!(
            self,
            Self::RnNoise2Aggressive
                | Self::KrispAggressive
                | Self::HybridAdaptive
                | Self::TotalIsolation
        )
    }

    pub(crate) fn bypasses_quiet_fallback(self) -> bool {
        matches!(
            self,
            Self::KrispAggressive | Self::HybridAdaptive | Self::TotalIsolation
        )
    }

    pub(crate) fn tuning(self, balanced: f32) -> (f32, f32) {
        match self {
            Self::KrispLight => (18.0, 0.02),
            Self::KrispBalanced => (balanced.max(24.0), 0.02),
            Self::KrispAggressive => (100.0, 0.08),
            Self::KrispStudio => (balanced.max(24.0), 0.02),
            Self::HybridAdaptive => (100.0, 0.07),
            Self::TotalIsolation => (100.0, 0.10),
            _ => (balanced, 0.0),
        }
    }

    /// Approximate algorithmic lookahead/frame latency in milliseconds for diagnostics badges.
    pub const fn algo_latency_ms(self) -> u32 {
        match self {
            Self::Off => 0,
            Self::Standard => 10,
            Self::RnNoise2Light | Self::RnNoise2Balanced | Self::RnNoise2Aggressive => 20,
            Self::KrispLight
            | Self::KrispBalanced
            | Self::KrispAggressive
            | Self::KrispStudio
            | Self::HybridAdaptive => 30,
            Self::TotalIsolation => 40,
            Self::Dpdfnet => 30,
        }
    }
}

impl<'de> Deserialize<'de> for Mode {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde_json::Value;
        Ok(match Value::deserialize(d)? {
            Value::Bool(false) => Self::Off,
            Value::Number(n) => match n.as_u64() {
                Some(1) => Self::Standard,
                Some(2..) => Self::Off,
                _ => Self::default(),
            },
            Value::String(s) => {
                match s.to_ascii_lowercase().replace(['_', '-', ' '], "").as_str() {
                    "off" | "none" | "false" | "2" => Self::Off,
                    "dpdfnet" | "dpdfnet2" => Self::Dpdfnet,
                    "standard" | "1" => Self::Standard,
                    "rnnoise2light" => Self::RnNoise2Light,
                    "rnnoise" | "rnnoise2" | "rnnoise2balanced" => Self::RnNoise2Balanced,
                    "rnnoise2aggressive" => Self::RnNoise2Aggressive,
                    "krisplight" => Self::KrispLight,
                    "krispaggressive" => Self::KrispAggressive,
                    "krispstudio" => Self::KrispStudio,
                    "hybrid" | "hybridadaptive" => Self::HybridAdaptive,
                    "totalisolation" | "zerobackground" | "maxisolation" | "max" | "total" => {
                        Self::TotalIsolation
                    }
                    "krisp" | "krispbalanced" | "deepfilternet" | "true" | "0" => {
                        Self::KrispBalanced
                    }
                    _ => Self::default(),
                }
            }
            _ => Self::default(),
        })
    }
}

#[inline]
fn flush_denormal(x: f32) -> f32 {
    if !x.is_finite() || x.abs() < 1e-18 {
        0.0
    } else {
        x
    }
}

/// Zero-allocation Pre-AI Conditioner: DC-offset blocker + 2nd-order Butterworth 95 Hz HPF @ 48 kHz
/// + light transient/click suppressor.
/// Prevents sub-bass desk thumps, plosives, PC hum, and sharp key clicks from tricking neural models.
pub(crate) struct PreConditioner {
    dc_x: f32,
    dc_y: f32,
    z1: f32,
    z2: f32,
    prev_y: f32,
    fast_env: f32,
    slow_env: f32,
    click_gain: f32,
}

impl PreConditioner {
    // 2nd-order Butterworth HPF at fc = 95 Hz, fs = 48000 Hz (RBJ cookbook).
    const B0: f32 = 0.991_245_3;
    const B1: f32 = -1.982_490_7;
    const B2: f32 = 0.991_245_3;
    const A1: f32 = -1.982_414_0;
    const A2: f32 = 0.982_567_3;

    pub fn new() -> Self {
        Self {
            dc_x: 0.0,
            dc_y: 0.0,
            z1: 0.0,
            z2: 0.0,
            prev_y: 0.0,
            fast_env: 0.0,
            slow_env: 0.0,
            click_gain: 1.0,
        }
    }

    pub fn reset(&mut self) {
        self.dc_x = 0.0;
        self.dc_y = 0.0;
        self.z1 = 0.0;
        self.z2 = 0.0;
        self.prev_y = 0.0;
        self.fast_env = 0.0;
        self.slow_env = 0.0;
        self.click_gain = 1.0;
    }

    pub fn process(&mut self, frame: &mut Frame) {
        for s in frame.iter_mut() {
            let x = if s.is_finite() { *s } else { 0.0 };
            let dc_out = flush_denormal(x - self.dc_x + 0.995 * self.dc_y);
            self.dc_x = x;
            self.dc_y = dc_out;

            let y = flush_denormal(Self::B0 * dc_out + self.z1);
            self.z1 = flush_denormal(Self::B1 * dc_out - Self::A1 * y + self.z2);
            self.z2 = flush_denormal(Self::B2 * dc_out - Self::A2 * y);

            // Light transient/click suppression: dampen sharp impulsive spikes (keyboard/mouse clicks)
            // while leaving sustained close-mic speech intact.
            let abs_y = y.abs();
            let slew = (y - self.prev_y).abs();
            self.prev_y = y;

            let fast_rate = if abs_y > self.fast_env { 0.06 } else { 0.0035 };
            self.fast_env = flush_denormal(self.fast_env + fast_rate * (abs_y - self.fast_env));
            let slow_rate = if abs_y > self.slow_env {
                0.0017
            } else {
                0.00046
            };
            self.slow_env = flush_denormal(self.slow_env + slow_rate * (abs_y - self.slow_env));

            let target_g =
                if self.fast_env > 0.003 && self.fast_env > self.slow_env * 5.5 && slew > 0.035 {
                    (self.slow_env * 5.5 / self.fast_env.max(1e-6)).clamp(0.28, 1.0)
                } else {
                    1.0
                };
            let g_rate = if target_g < self.click_gain {
                0.25
            } else {
                0.0026
            };
            self.click_gain =
                flush_denormal(self.click_gain + g_rate * (target_g - self.click_gain));
            *s = (y * self.click_gain).clamp(-1.0, 1.0);
        }
    }
}

/// Hard near-field voice gate timing constants @ 48 kHz.
/// 140 ms hold (14 x 10 ms hops), 4 ms click-free attack (192 samples), 90 ms release (4320 samples).
const HOLD_HOPS: usize = 14;
const ATTACK_STEP: f32 = 1.0 / 192.0;
const RELEASE_STEP: f32 = 1.0 / 4320.0;

/// Stateful finishing filters and hard near-field voice gate, run only for the selected profile.
pub(crate) struct Finish {
    hp: f32,
    input: f32,
    pole: f32,
    hold: usize,
    gate_open: bool,
    hop_open: [bool; 2],
    env_pos: f32,
    noise_floor_db: f32,
    last_snr_db: f32,
    env: f32,
    presence: [f32; 2],
}

impl Finish {
    pub fn new(mode: Mode) -> Self {
        let hz = if mode == Mode::KrispStudio {
            85.0
        } else {
            95.0
        };
        Self {
            hp: 0.0,
            input: 0.0,
            pole: (-std::f32::consts::TAU * hz / 48000.0).exp(),
            hold: 0,
            gate_open: false,
            hop_open: [false; 2],
            env_pos: if mode.uses_hard_gate() { 0.0 } else { 1.0 },
            noise_floor_db: -72.0,
            last_snr_db: 0.0,
            env: 0.0,
            presence: [0.0; 2],
        }
    }

    pub fn is_open_or_holding(&self) -> bool {
        self.hop_open[0] || self.hop_open[1]
    }

    pub fn is_audibly_open(&self) -> bool {
        self.env_pos > 0.0 || self.is_open_or_holding()
    }

    pub fn snr_db(&self) -> f32 {
        self.last_snr_db
    }

    /// Evaluates the hard near-field voice gate on clean post-AI audio + AI speech probability.
    /// Applies the post-AI 95 Hz high-pass filter, tracks the adaptive noise floor when closed,
    /// and opens ONLY when BOTH AI speech probability AND post-AI near-field SNR exceed threshold.
    pub fn analyze_hard_gate(
        &mut self,
        mode: Mode,
        frame: &mut Frame,
        vad: [f32; 2],
        isolation_strength: f32,
    ) -> bool {
        let s = isolation_strength.clamp(0.0, 1.0);
        let (open_vad, close_vad, open_snr_db, close_snr_db, near_field_min_db) = match mode {
            Mode::TotalIsolation => {
                let ov = 0.50 + 0.30 * s;
                let os = 9.0 + 9.0 * s;
                (
                    ov,
                    (ov - 0.18).max(0.25),
                    os,
                    (os - 4.5).max(4.0),
                    -52.0 + 14.0 * s,
                )
            }
            Mode::HybridAdaptive => {
                let ov = 0.42 + 0.28 * s;
                let os = 7.0 + 8.0 * s;
                (
                    ov,
                    (ov - 0.16).max(0.20),
                    os,
                    (os - 4.0).max(3.5),
                    -56.0 + 12.0 * s,
                )
            }
            Mode::KrispAggressive => {
                let ov = 0.45 + 0.28 * s;
                let os = 7.5 + 8.0 * s;
                (
                    ov,
                    (ov - 0.16).max(0.22),
                    os,
                    (os - 4.0).max(3.5),
                    -55.0 + 12.0 * s,
                )
            }
            _ => {
                let ov = 0.45 + 0.25 * s;
                let os = 7.0 + 7.0 * s;
                (
                    ov,
                    (ov - 0.16).max(0.22),
                    os,
                    (os - 4.0).max(3.5),
                    -56.0 + 11.0 * s,
                )
            }
        };
        let close_min_db = near_field_min_db - 6.0;
        let mut max_snr = 0.0f32;

        for (i, (block, probability)) in frame
            .as_chunks_mut::<480>()
            .0
            .iter_mut()
            .zip(vad)
            .enumerate()
        {
            let mut sum_sq = 0.0f32;
            for x in &mut *block {
                let clean_x = if x.is_finite() { *x } else { 0.0 };
                self.hp = flush_denormal(self.pole * (self.hp + clean_x - self.input));
                self.input = clean_x;
                *x = self.hp;
                sum_sq += self.hp * self.hp;
            }
            let mean_sq = sum_sq / 480.0;
            let hop_db = if mean_sq <= 1e-10 {
                -100.0
            } else {
                (10.0 * mean_sq.log10()).clamp(-100.0, 0.0)
            };

            // Track adaptive noise floor ONLY while closed and AI VAD is low.
            if !self.gate_open && probability < close_vad {
                if hop_db < self.noise_floor_db {
                    self.noise_floor_db += 0.08 * (hop_db - self.noise_floor_db);
                } else if probability < 0.22 {
                    let target = hop_db.min(-38.0);
                    self.noise_floor_db += 0.01 * (target - self.noise_floor_db);
                }
                self.noise_floor_db = self.noise_floor_db.clamp(-90.0, -38.0);
            }

            let snr_db = (hop_db - self.noise_floor_db).max(0.0);
            max_snr = max_snr.max(snr_db);

            if !self.gate_open {
                if probability >= open_vad && snr_db >= open_snr_db && hop_db >= near_field_min_db {
                    self.gate_open = true;
                    self.hold = HOLD_HOPS;
                }
            } else if probability >= close_vad && (snr_db >= close_snr_db || hop_db >= close_min_db)
            {
                self.hold = HOLD_HOPS;
            } else {
                self.gate_open = false;
            }

            let active = if self.gate_open {
                true
            } else if self.hold > 0 {
                self.hold -= 1;
                true
            } else {
                false
            };
            self.hop_open[i] = active;
        }
        self.last_snr_db = max_snr;
        self.hop_open[0] || self.hop_open[1]
    }

    /// Applies the click-free 4 ms attack / 90 ms release envelope post-AGC, attenuating closed
    /// segments to exact digital silence (0.0).
    pub fn apply_hard_gate_envelope(&mut self, frame: &mut Frame) {
        for (block, open) in frame.as_chunks_mut::<480>().0.iter_mut().zip(self.hop_open) {
            for x in block {
                if open {
                    self.env_pos = (self.env_pos + ATTACK_STEP).min(1.0);
                } else {
                    self.env_pos = (self.env_pos - RELEASE_STEP).max(0.0);
                }
                if self.env_pos <= 0.0 {
                    *x = 0.0;
                } else {
                    let g = self.env_pos * self.env_pos * (3.0 - 2.0 * self.env_pos);
                    *x = flush_denormal(*x * g);
                }
            }
        }
    }

    /// Finishing filters for profiles without the hard near-field gate (`RnNoise2Light`, `KrispStudio`).
    pub fn apply_non_gate(&mut self, mode: Mode, frame: &mut Frame, dry: &Frame) {
        match mode {
            Mode::RnNoise2Light => {
                // v0.2 has one spectral lookahead hop plus one overlap-add hop.
                for (x, raw) in frame.iter_mut().zip(dry) {
                    *x = 0.72 * *x + 0.28 * raw;
                }
            }
            Mode::KrispStudio => {
                for block in frame.as_chunks_mut::<480>().0 {
                    for x in &mut *block {
                        let clean_x = if x.is_finite() { *x } else { 0.0 };
                        self.hp = flush_denormal(self.pole * (self.hp + clean_x - self.input));
                        self.input = clean_x;
                        *x = self.hp;
                    }
                    self.studio(block);
                }
            }
            _ => {}
        }
    }

    fn studio(&mut self, block: &mut [f32; 480]) {
        // RBJ peaking EQ, 4 kHz at 48 kHz, +1.5 dB, Q = 1.
        let a = 10.0_f32.powf(1.5 / 40.0);
        let norm = (1.0 + 0.25 / a).recip();
        let b0 = (1.0 + 0.25 * a) * norm;
        let b1 = -3.0_f32.sqrt() * norm;
        let b2 = (1.0 - 0.25 * a) * norm;
        let a2 = (1.0 - 0.25 / a) * norm;
        for x in block {
            let clean_x = if x.is_finite() { *x } else { 0.0 };
            let y = flush_denormal(b0 * clean_x + self.presence[0]);
            self.presence[0] = flush_denormal(b1 * (clean_x - y) + self.presence[1]);
            self.presence[1] = flush_denormal(b2 * clean_x - a2 * y);
            // Soft-knee broadcast leveler envelope + true-peak soft limiter.
            let abs_y = y.abs();
            let env_rate = if abs_y > self.env { 0.01 } else { 0.0004 };
            self.env = flush_denormal(self.env + env_rate * (abs_y - self.env));
            let comp = if self.env > 0.35 {
                (0.35 + (self.env - 0.35) * 0.55) / self.env.max(1e-6)
            } else {
                1.0
            };
            let leveled = y * comp;
            *x = if leveled.abs() <= 0.65 {
                leveled
            } else {
                leveled.signum() * (0.65 + 0.3 * ((leveled.abs() - 0.65) / 0.3).tanh())
            }
            .clamp(-1.0, 1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_blend_and_vad_envelope_follow_their_profiles() {
        let mut wet = [0.5; 960];
        Finish::new(Mode::RnNoise2Light).apply_non_gate(
            Mode::RnNoise2Light,
            &mut wet,
            &[0.25; 960],
        );
        assert!((wet[0] - 0.43).abs() < 1e-6);

        let mode = Mode::TotalIsolation;
        let mut finish = Finish::new(mode);
        let speech_frame = |i: usize| -> Frame {
            std::array::from_fn(|j| {
                0.2 * (std::f32::consts::TAU * 220.0 * (i * 960 + j) as f32 / 48000.0).sin()
            })
        };
        // Low VAD must NEVER open the gate even on loud signal.
        let mut loud_bg = speech_frame(0);
        assert!(!finish.analyze_hard_gate(mode, &mut loud_bg, [0.1; 2], 0.7));
        finish.apply_hard_gate_envelope(&mut loud_bg);
        assert!(loud_bg.iter().all(|s| *s == 0.0));

        // High VAD on quiet distant signal must NOT open the gate (near-field SNR check).
        let mut quiet_far = [0.0002; 960];
        assert!(!finish.analyze_hard_gate(mode, &mut quiet_far, [0.95; 2], 0.7));
        finish.apply_hard_gate_envelope(&mut quiet_far);
        assert!(quiet_far.iter().all(|s| *s == 0.0));

        // Close-mic speech with high AI VAD opens cleanly (4 ms attack).
        let mut voice = speech_frame(1);
        assert!(finish.analyze_hard_gate(mode, &mut voice, [0.95; 2], 0.7));
        finish.apply_hard_gate_envelope(&mut voice);
        assert_eq!(finish.env_pos, 1.0);
        assert!(voice.iter().any(|s| s.abs() > 0.05));

        // 140 ms hold keeps the gate open for 7 x 20 ms frames after speech drops.
        for i in 0..7 {
            let mut hold_frame = speech_frame(i + 2);
            assert!(finish.analyze_hard_gate(mode, &mut hold_frame, [0.0; 2], 0.7));
            finish.apply_hard_gate_envelope(&mut hold_frame);
            assert_eq!(finish.env_pos, 1.0);
        }
        // After hold expires, 90 ms release decays to exact 0.0 silence.
        for _ in 0..6 {
            let mut tail = [0.1; 960];
            finish.analyze_hard_gate(mode, &mut tail, [0.0; 2], 0.7);
            finish.apply_hard_gate_envelope(&mut tail);
        }
        assert_eq!(finish.env_pos, 0.0);
        let mut silent = [0.1; 960];
        finish.analyze_hard_gate(mode, &mut silent, [0.0; 2], 0.7);
        finish.apply_hard_gate_envelope(&mut silent);
        assert!(silent.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn studio_rejects_rumble_emphasizes_presence_and_limits_peaks() {
        let mode = Mode::KrispStudio;
        let process = |hz: f32, amp: f32| {
            let mut dsp = Finish::new(mode);
            let mut out = [0.0; 960];
            for i in 0..8 {
                out = std::array::from_fn(|j| {
                    amp * (std::f32::consts::TAU * hz * (i * 960 + j) as f32 / 48000.0).sin()
                });
                dsp.apply_non_gate(mode, &mut out, &[0.0; 960]);
            }
            out.iter().fold(0.0f32, |peak, x| peak.max(x.abs()))
        };
        assert!(process(20.0, 0.2) < 0.06);
        assert!(process(4000.0, 0.2) > 0.22);
        assert!(process(4000.0, 1.0) <= 0.951);
    }

    #[test]
    fn preconditioner_attenuates_30hz_rumble_and_scrubs_nans() {
        let mut pre = PreConditioner::new();
        let mut frame = [0.0f32; 960];
        for i in 0..8 {
            frame = std::array::from_fn(|j| {
                if i == 0 && j == 0 {
                    f32::NAN
                } else {
                    0.5 * (std::f32::consts::TAU * 30.0 * (i * 960 + j) as f32 / 48000.0).sin()
                }
            });
            pre.process(&mut frame);
        }
        assert!(frame.iter().all(|s| s.is_finite()));
        let peak = frame.iter().fold(0.0f32, |acc, s| acc.max(s.abs()));
        assert!(
            peak < 0.12,
            "30 Hz rumble peak {peak} should be strongly attenuated"
        );
    }
}
