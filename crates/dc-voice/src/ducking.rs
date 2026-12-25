//! Lock-free Auto-Ducking preferences and smooth envelope follower.
//!
//! All runtime state is stored in atomics so real-time audio callbacks and the
//! 20 ms voice loop read parameters with zero mutex locks and zero heap
//! allocations. Gain application uses contiguous `f32` slice loops so LLVM
//! auto-vectorizes the hot path.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Canonical sample rate used for envelope time-constant calculations.
pub const DUCK_SAMPLE_RATE: u32 = 48_000;

/// Plain serializable snapshot of user-configurable auto-ducking settings.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DuckingSnapshot {
    pub duck_friends_enabled: bool,
    /// Linear gain applied to remote voices/streams while soundboard plays locally (`0.05..=1.0`).
    pub duck_friends_gain: f32,
    pub duck_sb_on_mic_enabled: bool,
    /// Linear gain applied to outgoing soundboard TX while local mic speech is active (`0.05..=1.0`).
    pub duck_sb_on_mic_gain: f32,
    /// Attack time in milliseconds (`5.0..=500.0`).
    pub attack_ms: f32,
    /// Release time in milliseconds (`20.0..=2000.0`).
    pub release_ms: f32,
    /// RMS mic amplitude threshold triggering soundboard TX ducking (`0.002..=0.25`).
    pub mic_threshold: f32,
}

impl Default for DuckingSnapshot {
    fn default() -> Self {
        Self {
            duck_friends_enabled: false,
            duck_friends_gain: 0.35,
            duck_sb_on_mic_enabled: false,
            duck_sb_on_mic_gain: 0.40,
            attack_ms: 35.0,
            release_ms: 280.0,
            mic_threshold: 0.015,
        }
    }
}

impl DuckingSnapshot {
    #[inline]
    pub fn sanitized(self) -> Self {
        Self {
            duck_friends_enabled: self.duck_friends_enabled,
            duck_friends_gain: clean_range(self.duck_friends_gain, 0.05, 1.0, 0.35),
            duck_sb_on_mic_enabled: self.duck_sb_on_mic_enabled,
            duck_sb_on_mic_gain: clean_range(self.duck_sb_on_mic_gain, 0.05, 1.0, 0.40),
            attack_ms: clean_range(self.attack_ms, 5.0, 500.0, 35.0),
            release_ms: clean_range(self.release_ms, 20.0, 2000.0, 280.0),
            mic_threshold: clean_range(self.mic_threshold, 0.002, 0.25, 0.015),
        }
    }
}

#[inline]
fn clean_range(v: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        fallback
    }
}

/// Lock-free atomic store for auto-ducking parameters shared between UI,
/// `CallPlayout`, and `SoundboardTx`.
pub struct DuckingPrefs {
    duck_friends_enabled: AtomicBool,
    duck_friends_gain: AtomicU32,
    duck_sb_on_mic_enabled: AtomicBool,
    duck_sb_on_mic_gain: AtomicU32,
    attack_ms: AtomicU32,
    release_ms: AtomicU32,
    mic_threshold: AtomicU32,
    /// Set `true` while any soundboard clip is actively playing locally (monitor/preview).
    soundboard_local_active: AtomicBool,
    /// Set `true` while outgoing soundboard TX layers are active.
    soundboard_tx_active: AtomicBool,
}

impl Default for DuckingPrefs {
    fn default() -> Self {
        Self::new()
    }
}

impl DuckingPrefs {
    pub const fn new() -> Self {
        Self {
            duck_friends_enabled: AtomicBool::new(false),
            // 0.35f32
            duck_friends_gain: AtomicU32::new(0x3EB3_3333),
            duck_sb_on_mic_enabled: AtomicBool::new(false),
            // 0.40f32
            duck_sb_on_mic_gain: AtomicU32::new(0x3ECC_CCCD),
            // 35.0f32
            attack_ms: AtomicU32::new(0x420C_0000),
            // 280.0f32
            release_ms: AtomicU32::new(0x438C_0000),
            // 0.015f32
            mic_threshold: AtomicU32::new(0x3C75_C28F),
            soundboard_local_active: AtomicBool::new(false),
            soundboard_tx_active: AtomicBool::new(false),
        }
    }

    #[inline]
    pub fn apply(&self, snap: DuckingSnapshot) {
        let s = snap.sanitized();
        self.duck_friends_enabled
            .store(s.duck_friends_enabled, Ordering::Release);
        self.duck_friends_gain
            .store(s.duck_friends_gain.to_bits(), Ordering::Relaxed);
        self.duck_sb_on_mic_enabled
            .store(s.duck_sb_on_mic_enabled, Ordering::Release);
        self.duck_sb_on_mic_gain
            .store(s.duck_sb_on_mic_gain.to_bits(), Ordering::Relaxed);
        self.attack_ms
            .store(s.attack_ms.to_bits(), Ordering::Relaxed);
        self.release_ms
            .store(s.release_ms.to_bits(), Ordering::Relaxed);
        self.mic_threshold
            .store(s.mic_threshold.to_bits(), Ordering::Relaxed);
    }

    #[inline]
    pub fn snapshot(&self) -> DuckingSnapshot {
        DuckingSnapshot {
            duck_friends_enabled: self.duck_friends_enabled.load(Ordering::Acquire),
            duck_friends_gain: clean_range(
                f32::from_bits(self.duck_friends_gain.load(Ordering::Relaxed)),
                0.05,
                1.0,
                0.35,
            ),
            duck_sb_on_mic_enabled: self.duck_sb_on_mic_enabled.load(Ordering::Acquire),
            duck_sb_on_mic_gain: clean_range(
                f32::from_bits(self.duck_sb_on_mic_gain.load(Ordering::Relaxed)),
                0.05,
                1.0,
                0.40,
            ),
            attack_ms: clean_range(
                f32::from_bits(self.attack_ms.load(Ordering::Relaxed)),
                5.0,
                500.0,
                35.0,
            ),
            release_ms: clean_range(
                f32::from_bits(self.release_ms.load(Ordering::Relaxed)),
                20.0,
                2000.0,
                280.0,
            ),
            mic_threshold: clean_range(
                f32::from_bits(self.mic_threshold.load(Ordering::Relaxed)),
                0.002,
                0.25,
                0.015,
            ),
        }
    }

    #[inline]
    pub fn duck_friends_enabled(&self) -> bool {
        self.duck_friends_enabled.load(Ordering::Acquire)
    }

    #[inline]
    pub fn duck_friends_gain(&self) -> f32 {
        clean_range(
            f32::from_bits(self.duck_friends_gain.load(Ordering::Relaxed)),
            0.05,
            1.0,
            0.35,
        )
    }

    #[inline]
    pub fn duck_sb_on_mic_enabled(&self) -> bool {
        self.duck_sb_on_mic_enabled.load(Ordering::Acquire)
    }

    #[inline]
    pub fn duck_sb_on_mic_gain(&self) -> f32 {
        clean_range(
            f32::from_bits(self.duck_sb_on_mic_gain.load(Ordering::Relaxed)),
            0.05,
            1.0,
            0.40,
        )
    }

    #[inline]
    pub fn attack_ms(&self) -> f32 {
        clean_range(
            f32::from_bits(self.attack_ms.load(Ordering::Relaxed)),
            5.0,
            500.0,
            35.0,
        )
    }

    #[inline]
    pub fn release_ms(&self) -> f32 {
        clean_range(
            f32::from_bits(self.release_ms.load(Ordering::Relaxed)),
            20.0,
            2000.0,
            280.0,
        )
    }

    #[inline]
    pub fn mic_threshold(&self) -> f32 {
        clean_range(
            f32::from_bits(self.mic_threshold.load(Ordering::Relaxed)),
            0.002,
            0.25,
            0.015,
        )
    }

    #[inline]
    pub fn set_soundboard_local_active(&self, active: bool) {
        self.soundboard_local_active
            .store(active, Ordering::Release);
    }

    #[inline]
    pub fn soundboard_local_active(&self) -> bool {
        self.soundboard_local_active.load(Ordering::Acquire)
    }

    #[inline]
    pub fn set_soundboard_tx_active(&self, active: bool) {
        self.soundboard_tx_active.store(active, Ordering::Release);
    }

    #[inline]
    pub fn soundboard_tx_active(&self) -> bool {
        self.soundboard_tx_active.load(Ordering::Acquire)
    }

    /// Computes target gain for friends/remote audio during soundboard playback (local monitor or TX).
    #[inline]
    pub fn friends_target_gain(&self) -> f32 {
        if self.duck_friends_enabled()
            && (self.soundboard_local_active() || self.soundboard_tx_active())
        {
            self.duck_friends_gain()
        } else {
            1.0
        }
    }

    /// Computes target gain for outgoing soundboard TX given the current mic frame RMS.
    #[inline]
    pub fn soundboard_tx_target_gain(&self, mic_open: bool, mic_rms: f32) -> f32 {
        if self.duck_sb_on_mic_enabled()
            && mic_open
            && mic_rms.is_finite()
            && mic_rms >= self.mic_threshold()
        {
            self.duck_sb_on_mic_gain()
        } else {
            1.0
        }
    }
}

/// Zero-allocation smooth exponential ducking envelope follower.
#[derive(Clone, Copy, Debug)]
pub struct DuckEnv {
    gain: f32,
}

impl Default for DuckEnv {
    fn default() -> Self {
        Self { gain: 1.0 }
    }
}

impl DuckEnv {
    #[inline]
    pub const fn new() -> Self {
        Self { gain: 1.0 }
    }

    #[inline]
    pub fn current(&self) -> f32 {
        self.gain
    }

    #[inline]
    pub fn reset(&mut self) {
        self.gain = 1.0;
    }

    /// Advances the envelope by `samples` at `sample_rate` and returns the new gain.
    #[inline]
    pub fn step_block(
        &mut self,
        target: f32,
        samples: usize,
        sample_rate: u32,
        attack_ms: f32,
        release_ms: f32,
    ) -> f32 {
        let target = clean_range(target, 0.0, 1.0, 1.0);
        if (self.gain - target).abs() <= 1e-4 {
            self.gain = target;
            return target;
        }
        let tau_ms = if target < self.gain {
            clean_range(attack_ms, 5.0, 500.0, 35.0)
        } else {
            clean_range(release_ms, 20.0, 2000.0, 280.0)
        };
        let dt_ms = (samples as f32 * 1000.0) / sample_rate.max(1) as f32;
        let coeff = 1.0 - (-dt_ms / tau_ms).exp();
        self.gain = (self.gain + (target - self.gain) * coeff).clamp(0.0, 1.0);
        if (self.gain - target).abs() <= 1e-4 {
            self.gain = target;
        }
        self.gain
    }

    /// Applies smooth gain scaling to a contiguous `f32` buffer with zero heap allocations.
    ///
    /// When the envelope has already settled at `target`, uses a single constant-multiplier
    /// slice loop so the compiler emits SIMD vector instructions.
    #[inline]
    pub fn apply_slice(
        &mut self,
        buf: &mut [f32],
        target: f32,
        sample_rate: u32,
        attack_ms: f32,
        release_ms: f32,
    ) {
        if buf.is_empty() {
            return;
        }
        let start = self.gain;
        let end = self.step_block(target, buf.len(), sample_rate, attack_ms, release_ms);
        if (start - 1.0).abs() <= 1e-6 && (end - 1.0).abs() <= 1e-6 {
            return;
        }
        if (start - end).abs() <= 1e-5 {
            let g = end;
            for sample in buf.iter_mut() {
                *sample *= g;
            }
            return;
        }
        let inv_len = 1.0 / buf.len() as f32;
        let delta = end - start;
        for (i, sample) in buf.iter_mut().enumerate() {
            let ramp = start + delta * (i as f32 * inv_len);
            *sample *= ramp;
        }
    }
}

/// Computes the RMS level of a contiguous `f32` slice (auto-vectorizable, zero alloc).
#[inline]
pub fn slice_rms(buf: &[f32]) -> f32 {
    if buf.is_empty() {
        return 0.0;
    }
    let mut sum_sq = 0.0f32;
    for &sample in buf {
        let s = if sample.is_finite() { sample } else { 0.0 };
        sum_sq += s * s;
    }
    (sum_sq / buf.len() as f32).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_disabled_and_sanitized() {
        let prefs = DuckingPrefs::new();
        assert!(!prefs.duck_friends_enabled());
        assert!(!prefs.duck_sb_on_mic_enabled());
        assert_eq!(prefs.friends_target_gain(), 1.0);
        assert_eq!(prefs.soundboard_tx_target_gain(true, 0.5), 1.0);

        prefs.apply(DuckingSnapshot {
            duck_friends_enabled: true,
            duck_friends_gain: f32::NAN,
            duck_sb_on_mic_enabled: true,
            duck_sb_on_mic_gain: -2.0,
            attack_ms: 9999.0,
            release_ms: 0.0,
            mic_threshold: 5.0,
        });
        let snap = prefs.snapshot();
        assert_eq!(snap.duck_friends_gain, 0.35);
        assert_eq!(snap.duck_sb_on_mic_gain, 0.05);
        assert_eq!(snap.attack_ms, 500.0);
        assert_eq!(snap.release_ms, 20.0);
        assert_eq!(snap.mic_threshold, 0.25);
    }

    #[test]
    fn envelope_attacks_and_releases_smoothly_without_overshoot() {
        let mut env = DuckEnv::new();
        let mut buf = [1.0f32; 480];
        // Attack toward 0.3 over several 10 ms blocks.
        for _ in 0..10 {
            env.apply_slice(&mut buf, 0.3, DUCK_SAMPLE_RATE, 30.0, 200.0);
            assert!(env.current() >= 0.3 && env.current() <= 1.0);
        }
        assert!(env.current() < 0.35, "gain={}", env.current());

        // Release back toward 1.0.
        for _ in 0..60 {
            env.apply_slice(&mut buf, 1.0, DUCK_SAMPLE_RATE, 30.0, 150.0);
            assert!(env.current() >= 0.3 && env.current() <= 1.0);
        }
        assert!(env.current() > 0.95, "gain={}", env.current());
    }

    #[test]
    fn slice_rms_handles_non_finite_and_empty() {
        assert_eq!(slice_rms(&[]), 0.0);
        assert_eq!(slice_rms(&[f32::NAN, f32::INFINITY]), 0.0);
        let rms = slice_rms(&[0.5, -0.5, 0.5, -0.5]);
        assert!((rms - 0.5).abs() < 1e-6);
    }
}
