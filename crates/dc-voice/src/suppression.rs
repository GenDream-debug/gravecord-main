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
}

use NoiseSuppressionMode as Mode;

impl Mode {
    pub const ALL: [Self; 10] = [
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
        )
    }

    pub(crate) fn is_rn(self) -> bool {
        matches!(
            self,
            Self::RnNoise2Light
                | Self::RnNoise2Balanced
                | Self::RnNoise2Aggressive
                | Self::HybridAdaptive
        )
    }

    pub(crate) fn uses_pre_hpf(self) -> bool {
        matches!(
            self,
            Self::RnNoise2Balanced
                | Self::RnNoise2Aggressive
                | Self::KrispAggressive
                | Self::KrispStudio
                | Self::HybridAdaptive
        )
    }

    pub(crate) fn tuning(self, balanced: f32) -> (f32, f32) {
        match self {
            Self::KrispLight => (16.0, 0.02),
            Self::KrispAggressive => (100.0, 0.08),
            Self::HybridAdaptive => (68.0, 0.04),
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
                    "standard" | "1" => Self::Standard,
                    "rnnoise2light" => Self::RnNoise2Light,
                    "rnnoise" | "rnnoise2" | "rnnoise2balanced" => Self::RnNoise2Balanced,
                    "rnnoise2aggressive" => Self::RnNoise2Aggressive,
                    "krisplight" => Self::KrispLight,
                    "krispaggressive" => Self::KrispAggressive,
                    "krispstudio" => Self::KrispStudio,
                    "hybrid" | "hybridadaptive" => Self::HybridAdaptive,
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

/// Zero-allocation Pre-AI Conditioner: DC-offset blocker + 2nd-order Butterworth 85 Hz HPF @ 48 kHz.
/// Prevents sub-bass desk thumps, plosives, and PC hum from tricking neural models into ducking speech.
pub(crate) struct PreConditioner {
    dc_x: f32,
    dc_y: f32,
    z1: f32,
    z2: f32,
}

impl PreConditioner {
    // 2nd-order Butterworth HPF at fc = 85 Hz, fs = 48000 Hz (RBJ cookbook).
    const B0: f32 = 0.992_166_6;
    const B1: f32 = -1.984_333_2;
    const B2: f32 = 0.992_166_6;
    const A1: f32 = -1.984_272_0;
    const A2: f32 = 0.984_394_4;

    pub fn new() -> Self {
        Self {
            dc_x: 0.0,
            dc_y: 0.0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    pub fn reset(&mut self) {
        self.dc_x = 0.0;
        self.dc_y = 0.0;
        self.z1 = 0.0;
        self.z2 = 0.0;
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
            *s = y.clamp(-1.0, 1.0);
        }
    }
}

/// Stateful finishing filters, run only for the selected profile.
pub(crate) struct Finish {
    hp: f32,
    input: f32,
    pole: f32,
    hold: usize,
    gate_open: bool,
    gain: f32,
    env: f32,
    presence: [f32; 2],
}

impl Finish {
    pub fn new(mode: Mode) -> Self {
        let hz = if mode == Mode::KrispStudio {
            85.0
        } else {
            90.0
        };
        Self {
            hp: 0.0,
            input: 0.0,
            pole: (-std::f32::consts::TAU * hz / 48000.0).exp(),
            hold: 0,
            gate_open: false,
            gain: 1.0,
            env: 0.0,
            presence: [0.0; 2],
        }
    }

    pub fn apply(&mut self, mode: Mode, frame: &mut Frame, dry: &Frame, vad: [f32; 2]) {
        match mode {
            Mode::RnNoise2Light => {
                // v0.2 has one spectral lookahead hop plus one overlap-add hop.
                for (x, raw) in frame.iter_mut().zip(dry) {
                    *x = 0.72 * *x + 0.28 * raw;
                }
            }
            Mode::RnNoise2Aggressive
            | Mode::KrispAggressive
            | Mode::KrispStudio
            | Mode::HybridAdaptive => {
                for (block, probability) in frame.as_chunks_mut::<480>().0.iter_mut().zip(vad) {
                    for x in &mut *block {
                        let clean_x = if x.is_finite() { *x } else { 0.0 };
                        self.hp = flush_denormal(self.pole * (self.hp + clean_x - self.input));
                        self.input = clean_x;
                        *x = self.hp;
                    }
                    if mode == Mode::KrispStudio {
                        self.studio(block);
                        continue;
                    }
                    let (score, floor, hold_hops) = if mode.is_rn() {
                        let open_thr = if mode == Mode::HybridAdaptive {
                            0.38
                        } else {
                            0.45
                        };
                        let close_thr = if mode == Mode::HybridAdaptive {
                            0.22
                        } else {
                            0.28
                        };
                        if probability >= open_thr {
                            self.gate_open = true;
                        } else if probability <= close_thr {
                            self.gate_open = false;
                        }
                        let s = if self.gate_open {
                            1.0
                        } else {
                            ((probability - 0.10) / 0.50).clamp(0.0, 1.0)
                        };
                        let fl = if mode == Mode::HybridAdaptive {
                            0.20
                        } else {
                            0.12
                        };
                        (s, fl, if mode == Mode::HybridAdaptive { 18 } else { 12 })
                    } else {
                        let rms = (block.iter().map(|x| x * x).sum::<f32>() / 480.0).sqrt();
                        (((rms / 0.008).min(1.0)), 0.55, 14)
                    };
                    if score > 0.7 {
                        self.hold = hold_hops;
                    }
                    let target = if self.hold > 0 {
                        self.hold -= 1;
                        1.0
                    } else {
                        floor + (1.0 - floor) * score
                    };
                    // Per-sample exponential attack (~3 ms) and release (~100 ms).
                    let rate = if target > self.gain { 0.007 } else { 0.000208 };
                    for x in block {
                        self.gain = flush_denormal(self.gain + rate * (target - self.gain));
                        *x *= self.gain;
                    }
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
        Finish::new(Mode::RnNoise2Light).apply(
            Mode::RnNoise2Light,
            &mut wet,
            &[0.25; 960],
            [0.0; 2],
        );
        assert!((wet[0] - 0.43).abs() < 1e-6);
        let mode = Mode::RnNoise2Aggressive;
        let mut finish = Finish::new(mode);
        let raw = [0.0; 960];
        finish.apply(mode, &mut wet, &raw, [1.0; 2]);
        for _ in 0..5 {
            finish.apply(mode, &mut wet, &raw, [0.0; 2]);
        }
        assert_eq!(finish.gain, 1.0);
        for _ in 0..35 {
            finish.apply(mode, &mut wet, &raw, [0.0; 2]);
        }
        assert!((0.11..0.13).contains(&finish.gain));
        finish.apply(mode, &mut wet, &raw, [1.0; 2]);
        assert!(finish.gain > 0.99);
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
                dsp.apply(mode, &mut out, &[0.0; 960], [0.0; 2]);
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
