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
}

use NoiseSuppressionMode as Mode;

impl Mode {
    pub const ALL: [Self; 9] = [
        Self::Off,
        Self::Standard,
        Self::RnNoise2Light,
        Self::RnNoise2Balanced,
        Self::RnNoise2Aggressive,
        Self::KrispLight,
        Self::KrispBalanced,
        Self::KrispAggressive,
        Self::KrispStudio,
    ];

    // Source compatibility with existing callers and measurement harnesses.
    #[allow(non_upper_case_globals)]
    pub const DeepFilterNet: Self = Self::KrispBalanced;
    #[allow(non_upper_case_globals)]
    pub const None: Self = Self::Off;

    pub fn is_deep(self) -> bool {
        matches!(
            self,
            Self::KrispLight | Self::KrispBalanced | Self::KrispAggressive | Self::KrispStudio
        )
    }

    pub(crate) fn is_rn(self) -> bool {
        matches!(
            self,
            Self::RnNoise2Light | Self::RnNoise2Balanced | Self::RnNoise2Aggressive
        )
    }

    pub(crate) fn tuning(self, balanced: f32) -> (f32, f32) {
        match self {
            Self::KrispLight => (16.0, 0.02),
            Self::KrispAggressive => (100.0, 0.08),
            _ => (balanced, 0.0),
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

/// Stateful finishing filters, run only for the selected profile.
pub(crate) struct Finish {
    hp: f32,
    input: f32,
    pole: f32,
    hold: usize,
    gain: f32,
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
            gain: 1.0,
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
            Mode::RnNoise2Aggressive | Mode::KrispAggressive | Mode::KrispStudio => {
                for (block, probability) in frame.as_chunks_mut::<480>().0.iter_mut().zip(vad) {
                    for x in &mut *block {
                        self.hp = self.pole * (self.hp + *x - self.input);
                        self.input = *x;
                        *x = self.hp;
                    }
                    if mode == Mode::KrispStudio {
                        self.studio(block);
                        continue;
                    }
                    let (score, floor) = if mode.is_rn() {
                        (((probability - 0.12) / 0.50).clamp(0.0, 1.0), 0.12)
                    } else {
                        let rms = (block.iter().map(|x| x * x).sum::<f32>() / 480.0).sqrt();
                        ((rms / 0.008).min(1.0), 0.55)
                    };
                    if score > 0.7 {
                        self.hold = 12;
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
                        self.gain += rate * (target - self.gain);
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
            let y = b0 * *x + self.presence[0];
            self.presence[0] = b1 * (*x - y) + self.presence[1];
            self.presence[1] = b2 * *x - a2 * y;
            *x = if y.abs() <= 0.65 {
                y
            } else {
                y.signum() * (0.65 + 0.3 * ((y.abs() - 0.65) / 0.3).tanh())
            };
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
}
