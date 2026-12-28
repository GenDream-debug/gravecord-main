//! Lock-free Auto-Ducking preferences and smooth envelope follower.
//!
//! All runtime state is stored in atomics so real-time audio callbacks and the
//! 20 ms voice loop read parameters with zero mutex locks and zero heap
//! allocations. Gain application uses contiguous `f32` slice loops so LLVM
//! auto-vectorizes the hot path.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

/// Canonical sample rate used for envelope time-constant calculations.
pub const DUCK_SAMPLE_RATE: u32 = 48_000;

/// Maximum simultaneous Focus Voice speakers tracked lock-free on the audio path.
pub const MAX_FOCUSED_SPEAKERS: usize = 8;

/// Hold/release responsiveness profile for Focus Voice auto-ducking.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusReleaseSpeed {
    Snappy = 0,
    #[default]
    Balanced = 1,
    Smooth = 2,
}

impl FocusReleaseSpeed {
    pub const ALL: [Self; 3] = [Self::Snappy, Self::Balanced, Self::Smooth];

    #[inline]
    pub fn from_u8(raw: u8) -> Self {
        match raw {
            0 => Self::Snappy,
            2 => Self::Smooth,
            _ => Self::Balanced,
        }
    }

    #[inline]
    pub fn hold_ms(self) -> f32 {
        match self {
            Self::Snappy => 180.0,
            Self::Balanced => 280.0,
            Self::Smooth => 420.0,
        }
    }

    #[inline]
    pub fn release_ms(self) -> f32 {
        match self {
            Self::Snappy => 240.0,
            Self::Balanced => 400.0,
            Self::Smooth => 650.0,
        }
    }

    #[inline]
    pub fn label(self) -> &'static str {
        match self {
            Self::Snappy => "Snappy",
            Self::Balanced => "Balanced",
            Self::Smooth => "Smooth",
        }
    }
}

/// Serializable user-configurable settings for client-side Focus Voice auto-ducking.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FocusVoiceSnapshot {
    /// Attenuation applied to non-focused participants while a focused speaker talks (`-36.0..=-6.0` dB).
    pub duck_db: f32,
    /// Hold + release timing curve so audio never pumps between words.
    pub release_speed: FocusReleaseSpeed,
    /// Fast attack time constant in milliseconds (`5.0..=80.0`).
    pub attack_ms: f32,
    /// Subtle clarity boost applied to focused speakers (`0.0..=4.0` dB).
    pub clarity_boost_db: f32,
    /// RMS speech activity threshold directly on decoded RX PCM (`0.003..=0.10`).
    pub speech_threshold: f32,
    /// Automatically clear focused speakers when leaving or switching voice channels.
    pub clear_on_leave: bool,
}

impl Default for FocusVoiceSnapshot {
    fn default() -> Self {
        Self {
            duck_db: -15.0,
            release_speed: FocusReleaseSpeed::Balanced,
            attack_ms: 20.0,
            clarity_boost_db: 0.0,
            speech_threshold: 0.012,
            clear_on_leave: true,
        }
    }
}

impl FocusVoiceSnapshot {
    #[inline]
    pub fn sanitized(self) -> Self {
        Self {
            duck_db: clean_range(self.duck_db, -36.0, -6.0, -15.0),
            release_speed: self.release_speed,
            attack_ms: clean_range(self.attack_ms, 5.0, 80.0, 20.0),
            clarity_boost_db: clean_range(self.clarity_boost_db, 0.0, 4.0, 0.0),
            speech_threshold: clean_range(self.speech_threshold, 0.003, 0.10, 0.012),
            clear_on_leave: self.clear_on_leave,
        }
    }
}

/// Strictly lock-free atomic store for Focus Voice auto-ducking shared between UI and `Mixer`.
pub struct FocusDuckPrefs {
    focused_users: [AtomicU64; MAX_FOCUSED_SPEAKERS],
    focused_count: AtomicU32,
    duck_db: AtomicU32,
    release_speed: AtomicU8,
    attack_ms: AtomicU32,
    clarity_boost_db: AtomicU32,
    speech_threshold: AtomicU32,
    clear_on_leave: AtomicBool,
    actively_ducking: AtomicBool,
    current_duck_gain: AtomicU32,
}

impl Default for FocusDuckPrefs {
    fn default() -> Self {
        Self::new()
    }
}

impl FocusDuckPrefs {
    pub const fn new() -> Self {
        const ZERO_U64: AtomicU64 = AtomicU64::new(0);
        Self {
            focused_users: [ZERO_U64; MAX_FOCUSED_SPEAKERS],
            focused_count: AtomicU32::new(0),
            // -15.0f32
            duck_db: AtomicU32::new(0xC170_0000),
            release_speed: AtomicU8::new(FocusReleaseSpeed::Balanced as u8),
            // 20.0f32
            attack_ms: AtomicU32::new(0x41A0_0000),
            // 0.0f32
            clarity_boost_db: AtomicU32::new(0),
            // 0.012f32
            speech_threshold: AtomicU32::new(0x3C44_9BA6),
            clear_on_leave: AtomicBool::new(true),
            actively_ducking: AtomicBool::new(false),
            // 1.0f32
            current_duck_gain: AtomicU32::new(0x3F80_0000),
        }
    }

    #[inline]
    pub fn apply(&self, snap: FocusVoiceSnapshot) {
        let s = snap.sanitized();
        self.duck_db.store(s.duck_db.to_bits(), Ordering::Relaxed);
        self.release_speed
            .store(s.release_speed as u8, Ordering::Relaxed);
        self.attack_ms
            .store(s.attack_ms.to_bits(), Ordering::Relaxed);
        self.clarity_boost_db
            .store(s.clarity_boost_db.to_bits(), Ordering::Relaxed);
        self.speech_threshold
            .store(s.speech_threshold.to_bits(), Ordering::Relaxed);
        self.clear_on_leave
            .store(s.clear_on_leave, Ordering::Release);
    }

    #[inline]
    pub fn snapshot(&self) -> FocusVoiceSnapshot {
        FocusVoiceSnapshot {
            duck_db: self.duck_db(),
            release_speed: self.release_speed(),
            attack_ms: self.attack_ms(),
            clarity_boost_db: self.clarity_boost_db(),
            speech_threshold: self.speech_threshold(),
            clear_on_leave: self.clear_on_leave(),
        }
    }

    /// Replaces the focused speaker set (deduplicated, capped at [`MAX_FOCUSED_SPEAKERS`]).
    /// Zero allocations and lock-free.
    pub fn set_focused_users(&self, users: &[u64]) {
        let mut dedup = [0u64; MAX_FOCUSED_SPEAKERS];
        let mut count = 0usize;
        for &u in users {
            if u == 0 || count >= MAX_FOCUSED_SPEAKERS {
                continue;
            }
            if !dedup[..count].contains(&u) {
                dedup[count] = u;
                count += 1;
            }
        }
        // Reset count first so a concurrent reader never observes stale/partial slots beyond new count.
        self.focused_count.store(0, Ordering::Release);
        for (slot, val) in self.focused_users.iter().zip(dedup) {
            slot.store(val, Ordering::Relaxed);
        }
        self.focused_count.store(count as u32, Ordering::Release);
        if count == 0 {
            self.set_telemetry(false, 1.0);
        }
    }

    #[inline]
    pub fn clear_focused_users(&self) {
        self.focused_count.store(0, Ordering::Release);
        for slot in &self.focused_users {
            slot.store(0, Ordering::Relaxed);
        }
        self.set_telemetry(false, 1.0);
    }

    #[inline]
    pub fn focused_users(&self) -> ([u64; MAX_FOCUSED_SPEAKERS], usize) {
        let count = (self.focused_count.load(Ordering::Acquire) as usize).min(MAX_FOCUSED_SPEAKERS);
        let mut out = [0u64; MAX_FOCUSED_SPEAKERS];
        for i in 0..count {
            out[i] = self.focused_users[i].load(Ordering::Relaxed);
        }
        (out, count)
    }

    #[inline]
    pub fn has_focused(&self) -> bool {
        self.focused_count.load(Ordering::Acquire) > 0
    }

    #[inline]
    pub fn is_focused(&self, user: u64) -> bool {
        if user == 0 {
            return false;
        }
        let count = (self.focused_count.load(Ordering::Acquire) as usize).min(MAX_FOCUSED_SPEAKERS);
        for i in 0..count {
            if self.focused_users[i].load(Ordering::Relaxed) == user {
                return true;
            }
        }
        false
    }

    #[inline]
    pub fn duck_db(&self) -> f32 {
        clean_range(
            f32::from_bits(self.duck_db.load(Ordering::Relaxed)),
            -36.0,
            -6.0,
            -15.0,
        )
    }

    #[inline]
    pub fn duck_target_linear(&self) -> f32 {
        10.0_f32.powf(self.duck_db() / 20.0).clamp(0.01, 1.0)
    }

    #[inline]
    pub fn release_speed(&self) -> FocusReleaseSpeed {
        FocusReleaseSpeed::from_u8(self.release_speed.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn hold_ms(&self) -> f32 {
        self.release_speed().hold_ms()
    }

    #[inline]
    pub fn release_ms(&self) -> f32 {
        self.release_speed().release_ms()
    }

    #[inline]
    pub fn attack_ms(&self) -> f32 {
        clean_range(
            f32::from_bits(self.attack_ms.load(Ordering::Relaxed)),
            5.0,
            80.0,
            20.0,
        )
    }

    #[inline]
    pub fn clarity_boost_db(&self) -> f32 {
        clean_range(
            f32::from_bits(self.clarity_boost_db.load(Ordering::Relaxed)),
            0.0,
            4.0,
            0.0,
        )
    }

    #[inline]
    pub fn clarity_boost_linear(&self) -> f32 {
        let db = self.clarity_boost_db();
        if db <= 1e-4 {
            1.0
        } else {
            10.0_f32.powf(db / 20.0).clamp(1.0, 1.6)
        }
    }

    #[inline]
    pub fn speech_threshold(&self) -> f32 {
        clean_range(
            f32::from_bits(self.speech_threshold.load(Ordering::Relaxed)),
            0.003,
            0.10,
            0.012,
        )
    }

    #[inline]
    pub fn clear_on_leave(&self) -> bool {
        self.clear_on_leave.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_actively_ducking(&self) -> bool {
        self.actively_ducking.load(Ordering::Acquire)
    }

    #[inline]
    pub fn current_duck_gain(&self) -> f32 {
        clean_range(
            f32::from_bits(self.current_duck_gain.load(Ordering::Relaxed)),
            0.0,
            1.0,
            1.0,
        )
    }

    #[inline]
    pub fn set_telemetry(&self, ducking: bool, gain: f32) {
        self.actively_ducking.store(ducking, Ordering::Release);
        self.current_duck_gain.store(
            clean_range(gain, 0.0, 1.0, 1.0).to_bits(),
            Ordering::Relaxed,
        );
    }
}

/// Zero-allocation Focus Voice envelope tracker with fast attack, pause-hold, and smooth release.
#[derive(Clone, Copy, Debug)]
pub struct FocusDucker {
    env: DuckEnv,
    hold_remaining_ms: f32,
}

impl Default for FocusDucker {
    fn default() -> Self {
        Self::new()
    }
}

impl FocusDucker {
    #[inline]
    pub const fn new() -> Self {
        Self {
            env: DuckEnv::new(),
            hold_remaining_ms: 0.0,
        }
    }

    #[inline]
    pub fn reset(&mut self) {
        self.env.reset();
        self.hold_remaining_ms = 0.0;
    }

    #[inline]
    pub fn current(&self) -> f32 {
        self.env.current()
    }

    /// Advances the Focus Voice ducker by one 10 ms block (480 samples at 48 kHz) and returns
    /// `(start_gain, end_gain)` for click-free linear ramping on non-focused participants.
    #[inline]
    pub fn step_10ms(&mut self, focused_speaking: bool, prefs: &FocusDuckPrefs) -> (f32, f32) {
        let start = self.env.current();
        let has_focused = prefs.has_focused();
        let target = if has_focused && focused_speaking {
            self.hold_remaining_ms = prefs.hold_ms();
            prefs.duck_target_linear()
        } else if has_focused && self.hold_remaining_ms > 0.0 {
            self.hold_remaining_ms = (self.hold_remaining_ms - 10.0).max(0.0);
            prefs.duck_target_linear()
        } else {
            self.hold_remaining_ms = 0.0;
            1.0
        };
        let end = self.env.step_block(
            target,
            480,
            DUCK_SAMPLE_RATE,
            prefs.attack_ms(),
            prefs.release_ms(),
        );
        prefs.set_telemetry(has_focused && end < 0.96, end);
        (start, end)
    }
}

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

    #[test]
    fn focus_ducker_attacks_holds_without_pumping_and_releases() {
        let fp = FocusDuckPrefs::new();
        fp.apply(FocusVoiceSnapshot {
            duck_db: -15.0,
            release_speed: FocusReleaseSpeed::Balanced, // 280ms hold, 400ms release
            attack_ms: 20.0,
            clarity_boost_db: 2.0,
            speech_threshold: 0.012,
            clear_on_leave: true,
        });
        // Dedup & cap at MAX_FOCUSED_SPEAKERS (8)
        fp.set_focused_users(&[1, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        let (list, count) = fp.focused_users();
        assert_eq!(count, MAX_FOCUSED_SPEAKERS);
        assert_eq!(list[0], 1);
        assert_eq!(list[1], 2);
        assert!(fp.is_focused(2));
        assert!(!fp.is_focused(10));

        let mut ducker = FocusDucker::new();
        let target = fp.duck_target_linear(); // ~0.1778 (-15 dB)
        assert!((target - 0.1778).abs() < 0.01);

        // Attack for 100 ms (10 x 10 ms blocks)
        let mut last = (1.0, 1.0);
        for _ in 0..10 {
            last = ducker.step_10ms(true, &fp);
        }
        assert!(last.1 < 0.22, "expected ducked gain < 0.22, got {}", last.1);
        assert!(fp.is_actively_ducking());

        // Short 200 ms speech pause MUST stay held (<= 280 ms hold window)
        for _ in 0..20 {
            last = ducker.step_10ms(false, &fp);
        }
        assert!(
            last.1 < 0.22,
            "hold window must prevent pumping, got {}",
            last.1
        );

        // Long silence (2.5 s) smoothly releases back to 1.0
        for _ in 0..250 {
            last = ducker.step_10ms(false, &fp);
        }
        assert!(
            last.1 > 0.98,
            "expected release back to ~1.0, got {}",
            last.1
        );
        assert!(!fp.is_actively_ducking());
    }
}
