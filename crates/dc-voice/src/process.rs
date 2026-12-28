//! Microphone processing on the audio worker, never in device callbacks: echo cancellation, then the room's echo
//! (gravecord's Reduce Room Echo, `dereverb.rs`), then noise suppression.
//!
//! Standard and echo cancellation use WebRTC via Sonora. RNNoise 2.0 uses Xiph v0.2,
//! and the Krisp-style profiles use the bundled DeepFilterNet 3 model. DPDFNet 2
//! can run as the suppressor or listen for speech alongside any of those engines.
//!
//! The Sonora part is adapted from Serein `crates/discord-voice/src/audio/echo.rs` (`Echo::new`, `configure`,
//! `render`, `capture`), MIT OR Apache-2.0: 10 ms blocks, the speakers' frames as the echo reference, a zero stream
//! delay. DeepFilterNet is libDF (`deep_filter`, MIT OR Apache-2.0) with its bundled DeepFilterNet 3 model, loaded and
//! run on a thread of its own (`Deep`).
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

use dc_denoise::Denoiser;
use sonora::{
    AudioProcessing, Config, StreamConfig,
    config::{
        AdaptiveDigital, EchoCanceller, FixedDigital, GainController2, NoiseSuppression,
        NoiseSuppressionLevel,
    },
};
use tracing::{debug, warn};

use crate::Frame;

/// 10 ms at 48 kHz: WebRTC's block, and DeepFilterNet 3's hop.
const BLOCK: usize = 480;

pub use crate::NoiseSuppressionMode as Suppression;
use crate::{
    rnnoise2::RnNoise,
    suppression::{Finish, PreConditioner},
};

/// Real-time noise suppression telemetry for Mic Test & diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NoiseTelemetry {
    pub raw_db: f32,
    pub denoised_db: f32,
    pub reduction_db: f32,
    pub vad_active: bool,
    pub vad_prob: f32,
    pub gate_open: bool,
    pub snr_db: f32,
    /// EMA-smoothed DSP processing time per 20 ms frame, in microseconds.
    pub frame_us: u32,
    /// Approximate algorithmic latency of the active suppression profile, in milliseconds.
    pub latency_ms: u32,
    /// True while Mic Test "Hear Raw (Bypass)" is active.
    pub bypass_active: bool,
}

/// The two Voice & Video choices the worker reads before every frame.
pub struct ProcessingPrefs {
    suppression: AtomicU8,
    isolation_strength: AtomicU32,
    echo: AtomicBool,
    room_echo: AtomicBool,
    /// `automaticGainControl`.
    agc: AtomicBool,
    /// `mode`: push to talk rather than voice activity.
    push_to_talk: AtomicBool,
    /// The push to talk keybind is down.
    push_to_talk_held: AtomicBool,
    /// `modeOptions.delay`, ms.
    push_to_talk_delay: AtomicU32,
    /// `modeOptions.threshold`, dB, as f32 bits.
    threshold: AtomicU32,
    /// `modeOptions.autoThreshold`.
    auto_threshold: AtomicBool,
    /// `modeOptions.vadUseKrisp`: Advanced Voice Activity.
    advanced_voice_activity: AtomicBool,
    /// What the gate last measured, for the meters: the level in dB as f32 bits, and whether it is open.
    level: AtomicU32,
    voice: AtomicBool,
    raw_level_db: AtomicU32,
    denoised_level_db: AtomicU32,
    noise_reduction_db: AtomicU32,
    vad_prob: AtomicU32,
    vad_active: AtomicBool,
    gate_open: AtomicBool,
    snr_db: AtomicU32,
    bypass_dsp: AtomicBool,
    frame_us: AtomicU32,
    voice_fx: AtomicU8,
    tx_voice_fx: crate::voice_fx::CompiledFxSlot,
    audition_voice_fx: crate::voice_fx::CompiledFxSlot,
    audition_active: AtomicBool,
    voice_fx_monitor: AtomicBool,
    voice_fx_monitor_gain: AtomicU32,
    voice_fx_output_level: AtomicU32,
    voice_fx_speech_active: AtomicBool,
}

impl Default for ProcessingPrefs {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessingPrefs {
    /// The official defaults: Krisp and echo cancellation on.
    pub const fn new() -> Self {
        Self {
            suppression: AtomicU8::new(Suppression::KrispBalanced as u8),
            // 0.70f32: balanced-strong background isolation by default.
            isolation_strength: AtomicU32::new(0x3F33_3333),
            echo: AtomicBool::new(true),
            room_echo: AtomicBool::new(false),
            agc: AtomicBool::new(true),
            push_to_talk: AtomicBool::new(false),
            push_to_talk_held: AtomicBool::new(false),
            push_to_talk_delay: AtomicU32::new(20),
            // -60.0f32: the official default threshold.
            threshold: AtomicU32::new(0xC270_0000),
            auto_threshold: AtomicBool::new(true),
            advanced_voice_activity: AtomicBool::new(true),
            // -100.0f32: the meters' floor.
            level: AtomicU32::new(0xC2C8_0000),
            voice: AtomicBool::new(false),
            raw_level_db: AtomicU32::new(0xC2C8_0000),
            denoised_level_db: AtomicU32::new(0xC2C8_0000),
            noise_reduction_db: AtomicU32::new(0),
            vad_prob: AtomicU32::new(0),
            vad_active: AtomicBool::new(false),
            gate_open: AtomicBool::new(false),
            snr_db: AtomicU32::new(0),
            bypass_dsp: AtomicBool::new(false),
            frame_us: AtomicU32::new(0),
            voice_fx: AtomicU8::new(crate::voice_fx::VoiceFxPreset::Off as u8),
            tx_voice_fx: crate::voice_fx::CompiledFxSlot::new_bypass(),
            audition_voice_fx: crate::voice_fx::CompiledFxSlot::new_bypass(),
            audition_active: AtomicBool::new(false),
            voice_fx_monitor: AtomicBool::new(false),
            // 1.0f32
            voice_fx_monitor_gain: AtomicU32::new(0x3F80_0000),
            voice_fx_output_level: AtomicU32::new(0),
            voice_fx_speech_active: AtomicBool::new(false),
        }
    }
    pub fn suppression(&self) -> Suppression {
        Suppression::ALL
            .get(self.suppression.load(Ordering::Acquire) as usize)
            .copied()
            .unwrap_or_default()
    }
    pub fn set_suppression(&self, suppression: Suppression) {
        self.suppression.store(suppression as u8, Ordering::Release);
    }
    pub fn voice_fx(&self) -> crate::voice_fx::VoiceFxPreset {
        crate::voice_fx::VoiceFxPreset::from_u8(self.voice_fx.load(Ordering::Acquire))
    }
    pub fn set_voice_fx(&self, preset: crate::voice_fx::VoiceFxPreset) {
        self.voice_fx.store(preset as u8, Ordering::Release);
        let compiled = crate::voice_fx::CompiledVoiceFx::from_preset(preset);
        self.tx_voice_fx.store(&compiled);
    }
    pub fn set_tx_voice_fx_compiled(&self, fx: &crate::voice_fx::CompiledVoiceFx) {
        self.tx_voice_fx.store(fx);
    }
    /// Atomically updates the outgoing compiled Voice FX recipe and its legacy built-in enum
    /// indicator WITHOUT overwriting `tx_voice_fx` with `Off` when a custom/online recipe is active.
    pub fn set_tx_voice_fx_recipe(
        &self,
        fx: &crate::voice_fx::CompiledVoiceFx,
        legacy: crate::voice_fx::VoiceFxPreset,
    ) {
        self.voice_fx.store(legacy as u8, Ordering::Release);
        self.tx_voice_fx.store(fx);
    }
    pub fn set_audition_voice_fx(&self, fx: Option<&crate::voice_fx::CompiledVoiceFx>) {
        match fx {
            Some(compiled) => {
                self.audition_voice_fx.store(compiled);
                self.audition_active.store(true, Ordering::Release);
            }
            None => {
                self.audition_active.store(false, Ordering::Release);
            }
        }
    }
    pub fn audition_active(&self) -> bool {
        self.audition_active.load(Ordering::Acquire)
    }
    pub fn voice_fx_monitor(&self) -> bool {
        self.voice_fx_monitor.load(Ordering::Acquire)
    }
    pub fn set_voice_fx_monitor(&self, on: bool) {
        self.voice_fx_monitor.store(on, Ordering::Release);
    }
    pub fn voice_fx_monitor_gain(&self) -> f32 {
        let v = f32::from_bits(self.voice_fx_monitor_gain.load(Ordering::Relaxed));
        if v.is_finite() {
            v.clamp(0.0, 2.0)
        } else {
            1.0
        }
    }
    pub fn set_voice_fx_monitor_gain(&self, gain: f32) {
        let clamped = if gain.is_finite() {
            gain.clamp(0.0, 2.0)
        } else {
            1.0
        };
        self.voice_fx_monitor_gain
            .store(clamped.to_bits(), Ordering::Relaxed);
    }
    /// Returns `(normalized_level_0_to_1, speech_active)` from the live Voice FX / monitor path.
    pub fn voice_fx_meter(&self) -> (f32, bool) {
        let raw = f32::from_bits(self.voice_fx_output_level.load(Ordering::Relaxed));
        let level = if raw.is_finite() {
            raw.clamp(0.0, 1.0)
        } else {
            0.0
        };
        (level, self.voice_fx_speech_active.load(Ordering::Acquire))
    }
    pub(crate) fn set_voice_fx_meter(&self, level: f32, speech: bool) {
        let clamped = if level.is_finite() {
            level.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.voice_fx_output_level
            .store(clamped.to_bits(), Ordering::Relaxed);
        self.voice_fx_speech_active.store(speech, Ordering::Release);
    }
    pub(crate) fn load_tx_voice_fx(
        &self,
        last_gen: &mut u64,
        cache: &mut crate::voice_fx::CompiledVoiceFx,
    ) {
        self.tx_voice_fx.load_if_changed(last_gen, cache);
    }
    pub(crate) fn load_audition_voice_fx(
        &self,
        last_gen: &mut u64,
        cache: &mut crate::voice_fx::CompiledVoiceFx,
    ) {
        self.audition_voice_fx.load_if_changed(last_gen, cache);
    }
    pub fn isolation_strength(&self) -> f32 {
        f32::from_bits(self.isolation_strength.load(Ordering::Acquire)).clamp(0.0, 1.0)
    }
    pub fn set_isolation_strength(&self, strength: f32) {
        let clamped = if strength.is_finite() {
            strength.clamp(0.0, 1.0)
        } else {
            0.70
        };
        self.isolation_strength
            .store(clamped.to_bits(), Ordering::Release);
    }
    pub fn echo_cancellation(&self) -> bool {
        self.echo.load(Ordering::Acquire)
    }
    pub fn set_echo_cancellation(&self, on: bool) {
        self.echo.store(on, Ordering::Release);
    }
    /// gravecord's Reduce Room Echo, off unless turned on.
    pub fn room_echo(&self) -> bool {
        self.room_echo.load(Ordering::Acquire)
    }
    pub fn set_room_echo(&self, on: bool) {
        self.room_echo.store(on, Ordering::Release);
    }
    pub fn automatic_gain_control(&self) -> bool {
        self.agc.load(Ordering::Acquire)
    }
    pub fn set_automatic_gain_control(&self, on: bool) {
        self.agc.store(on, Ordering::Release);
    }
    pub fn push_to_talk(&self) -> bool {
        self.push_to_talk.load(Ordering::Acquire)
    }
    pub fn set_push_to_talk(&self, on: bool) {
        self.push_to_talk.store(on, Ordering::Release);
    }
    pub fn push_to_talk_held(&self) -> bool {
        self.push_to_talk_held.load(Ordering::Acquire)
    }
    /// The keybind went down or up (`PUSH_TO_TALK_STATE_CHANGE`).
    pub fn set_push_to_talk_held(&self, held: bool) {
        self.push_to_talk_held.store(held, Ordering::Release);
    }
    pub fn push_to_talk_delay_ms(&self) -> u32 {
        self.push_to_talk_delay.load(Ordering::Acquire)
    }
    pub fn set_push_to_talk_delay_ms(&self, ms: u32) {
        self.push_to_talk_delay
            .store(ms.min(2_000), Ordering::Release);
    }
    pub fn threshold_db(&self) -> f32 {
        f32::from_bits(self.threshold.load(Ordering::Acquire))
    }
    pub fn set_threshold_db(&self, db: f32) {
        self.threshold
            .store(db.clamp(-100.0, 0.0).to_bits(), Ordering::Release);
    }
    pub fn auto_threshold(&self) -> bool {
        self.auto_threshold.load(Ordering::Acquire)
    }
    pub fn set_auto_threshold(&self, on: bool) {
        self.auto_threshold.store(on, Ordering::Release);
    }
    pub fn advanced_voice_activity(&self) -> bool {
        self.advanced_voice_activity.load(Ordering::Acquire)
    }
    pub fn set_advanced_voice_activity(&self, on: bool) {
        self.advanced_voice_activity.store(on, Ordering::Release);
    }
    /// The microphone's level in dB (-100 when silent) and whether it is being sent: the official `VoiceActivity`
    /// event's level and `VOICE` flag.
    pub fn meter(&self) -> (f32, bool) {
        (
            f32::from_bits(self.level.load(Ordering::Acquire)),
            self.voice.load(Ordering::Acquire),
        )
    }
    pub(crate) fn set_meter(&self, level: f32, voice: bool) {
        self.level.store(level.to_bits(), Ordering::Release);
        self.voice.store(voice, Ordering::Release);
    }

    pub(crate) fn set_noise_telemetry(
        &self,
        raw_db: f32,
        denoised_db: f32,
        vad_prob: f32,
        vad_active: bool,
        gate_open: bool,
        snr_db: f32,
    ) {
        let reduction = (raw_db - denoised_db).clamp(0.0, 100.0);
        let prev_nr = f32::from_bits(self.noise_reduction_db.load(Ordering::Acquire));
        let smoothed_nr = prev_nr * 0.75 + reduction * 0.25;
        self.raw_level_db.store(raw_db.to_bits(), Ordering::Release);
        self.denoised_level_db
            .store(denoised_db.to_bits(), Ordering::Release);
        self.noise_reduction_db
            .store(smoothed_nr.to_bits(), Ordering::Release);
        self.vad_prob.store(vad_prob.to_bits(), Ordering::Release);
        self.vad_active.store(vad_active, Ordering::Release);
        self.gate_open.store(gate_open, Ordering::Release);
        self.snr_db
            .store(snr_db.max(0.0).to_bits(), Ordering::Release);
    }

    pub fn test_bypass(&self) -> bool {
        self.bypass_dsp.load(Ordering::Acquire)
    }

    /// Temporary A/B "Hear Raw (Bypass)" toggle used only inside Mic Test.
    pub fn set_test_bypass(&self, bypass: bool) {
        self.bypass_dsp.store(bypass, Ordering::Release);
    }

    pub(crate) fn set_frame_us(&self, us: u32) {
        let prev = self.frame_us.load(Ordering::Acquire);
        let smoothed = if prev == 0 {
            us
        } else {
            ((u64::from(prev) * 7 + u64::from(us)) / 8) as u32
        };
        self.frame_us.store(smoothed, Ordering::Release);
    }

    pub fn telemetry(&self) -> NoiseTelemetry {
        let bypass_active = self.test_bypass();
        let latency_ms = if bypass_active {
            0
        } else {
            self.suppression().algo_latency_ms()
        };
        NoiseTelemetry {
            raw_db: f32::from_bits(self.raw_level_db.load(Ordering::Acquire)),
            denoised_db: f32::from_bits(self.denoised_level_db.load(Ordering::Acquire)),
            reduction_db: f32::from_bits(self.noise_reduction_db.load(Ordering::Acquire)),
            vad_active: self.vad_active.load(Ordering::Acquire),
            vad_prob: f32::from_bits(self.vad_prob.load(Ordering::Acquire)),
            gate_open: self.gate_open.load(Ordering::Acquire),
            snr_db: f32::from_bits(self.snr_db.load(Ordering::Acquire)),
            frame_us: self.frame_us.load(Ordering::Acquire),
            latency_ms,
            bypass_active,
        }
    }
}

/// What the processor is set to, compared each frame with the prefs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Settings {
    suppression: Suppression,
    echo: bool,
    room_echo: bool,
    agc: bool,
    /// The voice gate listens to the network, whatever suppresses the noise.
    detector: bool,
}

/// The DPDFNet network of one microphone, on the audio worker itself: a 10 ms block takes it under 1 ms. Its weights
/// load on a thread of their own (some 20 ms), so that choosing it never holds up the call's playback.
enum Network {
    Loading(mpsc::Receiver<Denoiser>),
    Ready(Box<Denoiser>),
}

impl Network {
    fn start() -> Self {
        let (send, receive) = mpsc::sync_channel(1);
        let spawned = std::thread::Builder::new()
            .name("dc-voice-denoise".into())
            .spawn(move || {
                let _ = send.send(Denoiser::new());
            });
        match spawned {
            Ok(_) => Network::Loading(receive),
            Err(_) => Network::Ready(Box::default()),
        }
    }

    fn ready(&mut self) -> Option<&mut Denoiser> {
        if let Network::Loading(receive) = self {
            *self = match receive.try_recv() {
                Ok(denoiser) => Network::Ready(Box::new(denoiser)),
                Err(mpsc::TryRecvError::Empty) => return None,
                // The thread went away without an answer.
                Err(mpsc::TryRecvError::Disconnected) => Network::Ready(Box::default()),
            };
        }
        match self {
            Network::Ready(denoiser) => Some(denoiser),
            Network::Loading(_) => None,
        }
    }
}

/// How far the network has fallen behind the microphone on a processor too slow for it: every frame that takes longer
/// than 16 of its 20 ms adds the excess, every other one takes some back.
#[derive(Default)]
struct Behind(Duration);

impl Behind {
    const FAIR: Duration = Duration::from_millis(16);
    /// One stall (the machine slept, a debugger stopped it) is not a slow processor.
    const MOST_AT_ONCE: Duration = Duration::from_millis(50);
    const TOO_FAR: Duration = Duration::from_millis(500);

    /// Whether the network has to be given up.
    fn after(&mut self, took: Duration) -> bool {
        self.0 = (self.0 + took.min(Self::MOST_AT_ONCE)).saturating_sub(Self::FAIR);
        self.0 > Self::TOO_FAR
    }
}

/// What the worker sends DeepFilterNet's thread. A frame goes by value through the bounded channel; boxing it would
/// allocate fifty times a second.
#[allow(clippy::large_enum_variant)]
enum ToDeep {
    Frame(u64, Frame, Suppression),
    /// A gap in the microphone: forget what came before.
    Reset,
}

/// DeepFilterNet 3 on a thread of its own. libDF's model holds `Rc`s, so it is built, run and dropped on that
/// thread; the worker hands it each frame and takes the frame back. It loads there too, so choosing it never stalls
/// the call.
///
/// While the model loads, and while it cannot keep up, the voice goes through WebRTC's noise suppressor (Standard)
/// instead, on the same delayed frames so the timing stays one. A frame the model hands back late starts a hold:
/// the model is left alone for `HOLD_FRAMES` (twice as long each time it falls behind again soon after, up to
/// `MAX_HOLD_FRAMES`), then restarts, warms up on `WARM_FRAMES` frames, and takes over with a cross-fade. Switching
/// for every late frame (to the microphone, level-matched) swapped between suppressed and unsuppressed audio dozens
/// of times a minute on a busy machine: abrupt level changes, and noise let through at full level.
struct Deep {
    mode: Suppression,
    speech_mix: f32,
    fallback_gain: f32,
    send: mpsc::SyncSender<ToDeep>,
    receive: mpsc::Receiver<(u64, Frame, u32, [f32; 2])>,
    ready: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    sequence: u64,
    /// The model's output delay in samples, set once it has loaded.
    delay: Arc<AtomicU32>,
    /// The captured frames delayed by as much as the model delays its output, for the standard suppressor: sent as
    /// captured, a frame jumped about 30 ms ahead of the model's frames around it and that much speech played twice.
    line: DelayLine,
    /// The gain the model's input is brought up by, and the microphone's speech level it follows.
    level: ModelLevel,
    /// The microphone is too quiet for the model (`QUIET_ENTER_DBFS`): the standard suppressor carries the voice while
    /// the model keeps running beside it. `None` until the level has settled; the standard suppressor carries it then.
    quiet: Option<bool>,
    /// The frame of the last hand-over between the model and the standard suppressor for the microphone's level.
    switched_at: u64,
    /// Frames the standard suppressor carried in the model's place, and hand-overs for the microphone's level.
    standard_frames: u64,
    handovers: u64,
    /// WebRTC's noise suppressor over the delayed frames, always running so it knows the noise when it is needed.
    standard: AudioProcessing,
    state: DeepState,
    reset_pending: bool,
    /// Frames since the model started.
    frame: u64,
    /// When the model last fell behind, and the hold it got then.
    last_behind: Option<(u64, u64)>,
    /// How long the model took per frame (microseconds) while it ran: the longest and the sum, with the count.
    took_max: u32,
    took_sum: u64,
    took_count: u32,
    #[cfg(test)]
    last_lsnr: Option<[f32; 2]>,
    #[cfg(test)]
    last_model_peak: [f32; 2],
    #[cfg(test)]
    last_used_model: bool,
}

/// Who suppresses the noise now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeepState {
    /// The model, every frame on time.
    Model,
    /// The standard suppressor until frame `until`; the model is left alone.
    Held { until: u64 },
    /// The standard suppressor while the restarted model warms up: `left` frames to go.
    Warming { left: u32 },
}

/// The microphone's speech level, and the gain that brings the model's input to the level it works at.
///
/// DeepFilterNet 3 judges speech by its absolute level: fed speech of -40 dBFS or quieter (active RMS), with the room
/// 30 dB under it or no noise at all, its local SNR estimate sits at the bottom of its range (-15 dB) and every hop,
/// speech included, leaves it at the attenuation limit (-18 dB); only from about -20 dBFS does it let clean speech
/// through whole (`quiet_lab::deepfilternet_against_input_level`). Gain control after it cannot make that up: its
/// speech detector does not trust the attenuated speech and its gain is capped by the noise floor. The input is
/// brought up by a gain that follows the microphone's speech level as WebRTC's AGC2 estimates it (its RNN voice
/// detector and speech level estimator, over speech only, so it holds through pauses and moves over seconds), and
/// the model's output is taken back down by the same gain, delayed as the model delays it, so what leaves the model
/// is at the microphone's level.
struct ModelLevel {
    vad: sonora_agc2::vad_wrapper::VoiceActivityDetectorWrapper,
    speech: sonora_agc2::speech_level_estimator::SpeechLevelEstimator,
    /// The gain on the last sample sent to the model, dB.
    gain_db: f32,
    /// The gain each sample went into the model with, delayed as the model delays its output.
    gains: DelayLine,
    /// 10 ms blocks in a row the voice detector put under even odds of speech.
    unvoiced_blocks: u32,
    /// 10 ms blocks since the estimator first trusted its level.
    settling_blocks: u32,
}

/// The speech level (dBFS, as AGC2's estimator reads it: the mean of 10 ms RMS levels over speech) the model's input
/// is brought to. AGC2's estimator reads the bench's talker about 11 dB under its active level, so this is about
/// -5 dBFS active, 15 dB above where the model starts passing clean speech whole: a sentence well under the estimate
/// is still passed. At -21, -40 dBFS speech over -50 dBFS noise still surged 14 times and -26 dBFS over -50 dBFS
/// dipped 12.8 %; from -16 on there were no surges, while -11 and -6 let the gate open on noise 18 to 30 % of pauses
/// (`capture_lab::sweep_model_level`). A calibration of the Krisp stand-in, not a value of the official client.
const MODEL_SPEECH_DBFS: f32 = -16.0;
/// The most the model's input is raised: a microphone whose speech reads -71 dBFS.
const MAX_MODEL_BOOST_DB: f32 = 45.0;
/// The most the gain moves per frame (a 20 ms ramp each time): the estimate moves over seconds, but its first
/// reliable reading can be tens of dB off its starting value.
const MODEL_GAIN_STEP_DB: f32 = 1.0;

#[cfg(test)]
pub(crate) static MODEL_SPEECH_OVERRIDE: std::sync::Mutex<Option<f32>> =
    std::sync::Mutex::new(None);

fn model_speech_dbfs() -> f32 {
    #[cfg(test)]
    if let Some(level) = *MODEL_SPEECH_OVERRIDE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
    {
        return level;
    }
    MODEL_SPEECH_DBFS
}

/// The model's boost and the microphone's speech level as the model's estimator reads it (dB, as f32 bits), and the
/// frames the standard suppressor carried in its place, for the call's tally.
pub(crate) static DEEP_BOOST: AtomicU32 = AtomicU32::new(0);
pub(crate) static DEEP_SPEECH_LEVEL: AtomicU32 = AtomicU32::new(0xC2C8_0000);
pub(crate) static DEEP_STANDARD_FRAMES: AtomicU64 = AtomicU64::new(0);
/// Hand-overs between the model and the standard suppressor for the microphone's level, process-wide.
pub(crate) static DEEP_LEVEL_HANDOVERS: AtomicU64 = AtomicU64::new(0);
/// 10 ms hops processed by DeepFilterNet per `apply_stages` treatment `[Muted, Both, ErbOnly, Bypass]`, process-wide.
pub(crate) static DEEP_STAGE_HOPS: [AtomicU64; 4] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

/// A microphone whose speech the estimator reads under `QUIET_ENTER_DBFS` goes through the standard suppressor
/// instead of the model, until it reads over `QUIET_LEAVE_DBFS`; the first choice, once the level has settled, is
/// made against `QUIET_LEAVE_DBFS`. Even brought up to its level, the model sent bench talkers read under -41.6 dBFS
/// worse than the standard suppressor (`capture_lab::sweep_quiet_microphone`, `sweep_quiet_edge`): -45 dBFS over
/// -50 dBFS noise (-41.8) surged 101 times (vs 3), -50 and -45 dBFS over -60 dBFS noise (-49.7, -47.8) surged 90 and
/// 17 times (vs 28 and 0), the quiet call profile (-58.5) and -40 dBFS in a quiet room (-49.4) dipped 7.2 % and 8.8 %
/// (vs 3.8 % and 0.5 %), and the quiet call profile with a far-end talker (-55.5) surged 302 times (vs 65). Read at
/// -39.9 and over (-40 to -30 dBFS over -50 dBFS noise, -33 and -30 dBFS over -60 dBFS noise, every talker at
/// -26 dBFS or louder) it matched or beat standard suppression with zero surges and less noise left. The edges are
/// 4 dB apart: -30 dBFS in a quiet room reads about -41 over a two-minute call and crossed a 2 dB band five times.
/// A calibration of the Krisp stand-in, not a value of the official client.
const QUIET_ENTER_DBFS: f32 = -43.0;
const QUIET_LEAVE_DBFS: f32 = -39.0;
/// A hand-over between the model and the standard suppressor waits for a pause of 200 ms (20 blocks the voice
/// detector puts under even odds), at least 5 s after the last one.
const SWITCH_PAUSE_BLOCKS: u32 = 20;
const SWITCH_DWELL_FRAMES: u64 = 250;
/// The first choice between the model and the standard suppressor waits 3 s past the estimator's first 400 ms of
/// speech: decided at once, a sentence's loud opening put a bench talker read at -44.9 dBFS later on the model, to be
/// handed back 5 s after.
const SETTLE_BLOCKS: u32 = 300;

#[cfg(test)]
pub(crate) static QUIET_FALLBACK_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn quiet_fallback() -> bool {
    #[cfg(test)]
    if QUIET_FALLBACK_OFF.load(Ordering::Relaxed) {
        return false;
    }
    true
}

impl ModelLevel {
    fn new(delay: usize) -> Self {
        // AGC2's estimator starts from `-20 - initial_gain - headroom` dBFS: 0 and 0 start it at -20 dBFS, no boost.
        let config = sonora_agc2::speech_level_estimator::AdaptiveDigitalConfig {
            headroom_db: 0.0,
            max_gain_db: 0.0,
            initial_gain_db: 0.0,
            max_gain_change_db_per_second: 1.0,
            max_output_noise_level_dbfs: -50.0,
        };
        Self {
            vad: sonora_agc2::vad_wrapper::VoiceActivityDetectorWrapper::new(
                sonora_simd::detect_backend(),
                48_000,
            ),
            speech: sonora_agc2::speech_level_estimator::SpeechLevelEstimator::new(
                &config,
                sonora_agc2::common::ADJACENT_SPEECH_FRAMES_THRESHOLD,
            ),
            gain_db: 0.0,
            gains: DelayLine::new(delay),
            unvoiced_blocks: 0,
            settling_blocks: 0,
        }
    }

    /// Updates the level from the captured frame and gives back the frame at the model's level, with the gains the
    /// model's output frame (delayed) went in with.
    fn fit(&mut self, captured: &Frame) -> (Frame, Frame) {
        for block in captured.as_chunks::<BLOCK>().0 {
            let s16: [f32; BLOCK] = std::array::from_fn(|i| block[i] * 32768.0);
            let probability = self.vad.analyze(&s16);
            let power = s16.iter().map(|s| s * s).sum::<f32>() / BLOCK as f32;
            let rms_dbfs = sonora_agc2::common::float_s16_to_dbfs(power.sqrt());
            self.speech.update(rms_dbfs, probability);
            if self.speech.is_confident() {
                self.settling_blocks = self.settling_blocks.saturating_add(1);
            }
            self.unvoiced_blocks = if probability < 0.5 {
                self.unvoiced_blocks.saturating_add(1)
            } else {
                0
            };
        }
        DEEP_SPEECH_LEVEL.store(self.speech.level_dbfs().to_bits(), Ordering::Relaxed);
        // The estimate starts at -20 dBFS (no boost) and takes the microphone's level after 120 ms of speech.
        let target =
            (model_speech_dbfs() - self.speech.level_dbfs()).clamp(0.0, MAX_MODEL_BOOST_DB);
        let start = db_to_gain(self.gain_db);
        self.gain_db += (target - self.gain_db).clamp(-MODEL_GAIN_STEP_DB, MODEL_GAIN_STEP_DB);
        DEEP_BOOST.store(self.gain_db.to_bits(), Ordering::Relaxed);
        let end = db_to_gain(self.gain_db);
        let gains: Frame = std::array::from_fn(|i| start + (end - start) * (i + 1) as f32 / 960.0);
        let mut fitted = *captured;
        for (sample, gain) in fitted.iter_mut().zip(&gains) {
            *sample *= gain;
        }
        (fitted, self.gains.shift(&gains))
    }

    /// The estimator has heard enough speech (400 ms) to trust its level.
    fn confident(&self) -> bool {
        self.speech.is_confident()
    }

    /// The estimate has followed the talker for `SETTLE_BLOCKS` past its first 400 ms of speech: the opening of a
    /// sentence, louder than its end, no longer weighs on it alone.
    fn settled(&self) -> bool {
        self.settling_blocks >= SETTLE_BLOCKS
    }

    fn speech_dbfs(&self) -> f32 {
        self.speech.level_dbfs()
    }

    /// The talker has paused long enough for a hand-over.
    fn paused(&self) -> bool {
        self.unvoiced_blocks >= SWITCH_PAUSE_BLOCKS
    }
}

/// The model's output frame back at the microphone's level (the boost is never below 0 dB; the delay line's first
/// zeros are the silence before the first frame).
fn unfit(enhanced: &mut Frame, gains: &Frame) {
    for (sample, gain) in enhanced.iter_mut().zip(gains) {
        *sample /= gain.max(1.0);
    }
}

fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// The first hold after the model falls behind: two seconds.
const HOLD_FRAMES: u64 = 100;
/// The longest hold: thirty seconds.
const MAX_HOLD_FRAMES: u64 = 1_500;
/// Falling behind again within this many frames of the last hold's end (a minute) doubles the hold.
const RELAPSE_FRAMES: u64 = 3_000;
/// Frames a restarted model runs before it is heard: its recurrent state and look-ahead settle in about 100 ms.
const WARM_FRAMES: u32 = 5;

/// A fixed delay over frames: what went in `len` samples ago comes out.
struct DelayLine {
    samples: std::collections::VecDeque<f32>,
    len: usize,
}

impl DelayLine {
    fn new(len: usize) -> Self {
        Self {
            samples: std::iter::repeat_n(0.0, len).collect(),
            len,
        }
    }

    /// Changes the delay, keeping the newest history.
    fn set_len(&mut self, len: usize) {
        while self.samples.len() > len {
            self.samples.pop_front();
        }
        while self.samples.len() < len {
            self.samples.push_front(0.0);
        }
        self.len = len;
    }

    /// Takes `frame` in and gives back the frame from `len` samples before.
    fn shift(&mut self, frame: &Frame) -> Frame {
        self.samples.extend(frame.iter().copied());
        let mut out = [0.0; 960];
        for value in &mut out {
            *value = self.samples.pop_front().unwrap_or(0.0);
        }
        out
    }
}

/// DeepFilterNet 3's output delay at 48 kHz until the loaded model tells its own: the STFT's
/// `fft_size - hop_size` (960 - 480) and `lookahead` (2) hops of 480 (`libDF/src/tract.rs` `DfTract`).
const DEEP_DEFAULT_DELAY: usize = 1440;

/// How long the worker waits for a frame back: the model takes a few milliseconds of its 20.
const DEEP_WAIT: Duration = Duration::from_millis(15);

/// How DeepFilterNet is run: its attenuation limit, and the local SNR thresholds (dB) below which it treats a hop
/// as noise only (and applies its full attenuation), above which it leaves a hop as it is, and above which it skips
/// its second (deep filtering) stage.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DeepTuning {
    pub atten_lim_db: f32,
    pub min_db_thresh: f32,
    pub max_db_erb_thresh: f32,
    pub max_db_df_thresh: f32,
}

/// Which treatment `libDF` (`apply_stages`) applies to a 10 ms hop from its local SNR estimate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeepStage {
    /// `lsnr < min_db_thresh`: zero mask (leaves at the attenuation limit).
    Muted = 0,
    /// `min_db_thresh <= lsnr <= max_db_df_thresh`: ERB gains and deep filtering.
    Both = 1,
    /// `max_db_df_thresh < lsnr <= max_db_erb_thresh`: ERB gains only.
    ErbOnly = 2,
    /// `lsnr > max_db_erb_thresh`: untouched noisy spectrum.
    Bypass = 3,
}

impl DeepTuning {
    /// Span DeepFilterNet 3's entire `[-15, 35]` dB local SNR range (matching `libDF/src/capi.rs`), so both the ERB
    /// and deep-filtering stages run on every hop. With libDF's default `-10 / 30 / 20` thresholds, voiced hops
    /// switched between `Both`, `ErbOnly` (which skips deep filtering over 0..4.8 kHz and drops speech ~8-10 dB),
    /// `Bypass`, and `Muted` (-18 dB) hundreds of times a minute with no smoothing.
    pub(crate) const CALL: DeepTuning = DeepTuning {
        atten_lim_db: 18.0,
        min_db_thresh: -15.0,
        max_db_erb_thresh: 35.0,
        max_db_df_thresh: 35.0,
    };

    pub(crate) fn stage(self, lsnr: f32) -> DeepStage {
        if lsnr < self.min_db_thresh {
            DeepStage::Muted
        } else if lsnr > self.max_db_erb_thresh {
            DeepStage::Bypass
        } else if lsnr > self.max_db_df_thresh {
            DeepStage::ErbOnly
        } else {
            DeepStage::Both
        }
    }
}

/// The bench's override of [`DeepTuning::CALL`] for the next model loaded.
#[cfg(test)]
pub(crate) static DEEP_TUNING: std::sync::Mutex<Option<DeepTuning>> = std::sync::Mutex::new(None);

fn deep_tuning() -> DeepTuning {
    #[cfg(test)]
    if let Some(tuning) = *DEEP_TUNING.lock().unwrap_or_else(|e| e.into_inner()) {
        return tuning;
    }
    DeepTuning::CALL
}

#[cfg(test)]
thread_local! {
    /// The bench's stall for models started on this thread: (every, ms), the model thread sleeping `ms` on one frame
    /// in every `every` (0: never), as a machine too busy to run it would.
    pub(crate) static DEEP_STALL: std::cell::Cell<(u32, u32)> = const { std::cell::Cell::new((0, 0)) };
}

/// Frames DeepFilterNet did not hand back in time, process-wide (the call's debug log and the level lab).
pub(crate) static DEEP_FALLBACKS: AtomicU64 = AtomicU64::new(0);

impl Deep {
    fn start() -> Option<Self> {
        let (send, frames) = mpsc::sync_channel::<ToDeep>(4);
        let (results, receive) = mpsc::sync_channel(4);
        let ready = Arc::new(AtomicBool::new(false));
        let failed = Arc::new(AtomicBool::new(false));
        let delay = Arc::new(AtomicU32::new(DEEP_DEFAULT_DELAY as u32));
        let (thread_ready, thread_failed) = (ready.clone(), failed.clone());
        let thread_delay = delay.clone();
        #[cfg(test)]
        let stall = DEEP_STALL.with(std::cell::Cell::get);
        std::thread::Builder::new()
            .name("dc-voice-denoise".into())
            .spawn(move || {
                // The worker waits on this thread every frame: it gets the worker's MMCSS "Pro Audio" class, or a
                // screen share's encoder and renderer at normal priority push it past its deadline.
                let _audio_priority = dc_media::throttle::AudioPriority::acquire();
                let tuning = deep_tuning();
                // Retain some of a consonant even if the model classifies it as noise.
                let params = df::tract::RuntimeParams::default_with_ch(1)
                    .with_atten_lim(tuning.atten_lim_db)
                    .with_thresholds(
                        tuning.min_db_thresh,
                        tuning.max_db_erb_thresh,
                        tuning.max_db_df_thresh,
                    );
                // The bundled DeepFilterNet 3 model (`default-model`); a bad archive panics here, which drops the
                // channels and leaves the standard suppressor in its place.
                // Rapid on/off changes may discard this worker before loading finishes.
                // Serialize only model construction, never the microphone worker.
                static LOAD: std::sync::Mutex<()> = std::sync::Mutex::new(());
                let loading = LOAD.lock().unwrap_or_else(|e| e.into_inner());
                if Arc::strong_count(&thread_ready) == 1 {
                    return;
                }
                let mut model =
                    match df::tract::DfTract::new(df::tract::DfParams::default(), &params) {
                        Ok(model) => model,
                        Err(error) => {
                            warn!("DeepFilterNet could not load: {error}");
                            thread_failed.store(true, Ordering::Release);
                            return;
                        }
                    };
                drop(loading);
                if Arc::strong_count(&thread_ready) == 1 {
                    return;
                }
                let model_delay = model.fft_size.saturating_sub(model.hop_size)
                    + model.lookahead * model.hop_size;
                thread_delay.store(model_delay as u32, Ordering::Release);
                // A restart starts again from this copy. `DfTract::init` refills the noisy-spectrum history without
                // emptying it, so each restart made the model read that history 50 ms further back (5 hops) while the
                // rest of its output stayed current: after a few unmutes the voice went out twice, a lagging copy
                // under the current one. A copy also restarts the recurrent and STFT state, which `init` keeps.
                let fresh = model.clone();
                let mut active: Option<Suppression> = None;
                thread_ready.store(true, Ordering::Release);
                // The worker dropping its end ends the thread.
                while let Ok(message) = frames.recv() {
                    match message {
                        ToDeep::Reset => {
                            model = fresh.clone();
                            active = None;
                        }
                        ToDeep::Frame(sequence, mut frame, mode) => {
                            if active != Some(mode) {
                                let (limit, beta) = mode.tuning(tuning.atten_lim_db);
                                model.set_atten_lim(limit);
                                model.set_pf_beta(beta);
                                active = Some(mode);
                            }
                            let started = Instant::now();
                            #[cfg(test)]
                            if stall.0 > 0 && sequence % u64::from(stall.0) == 0 {
                                std::thread::sleep(Duration::from_millis(u64::from(stall.1)));
                            }
                            let mut lsnrs = [f32::NAN; 2];
                            for (slot, block) in
                                lsnrs.iter_mut().zip(frame.as_chunks_mut::<BLOCK>().0)
                            {
                                let mut output = [0.0; BLOCK];
                                let noisy = ndarray::ArrayView2::from_shape((1, BLOCK), &*block);
                                let enhanced =
                                    ndarray::ArrayViewMut2::from_shape((1, BLOCK), &mut output[..]);
                                if let (Ok(noisy), Ok(enhanced)) = (noisy, enhanced) {
                                    match model.process(noisy, enhanced) {
                                        Ok(lsnr) => {
                                            *slot = lsnr;
                                            let stage = tuning.stage(lsnr) as usize;
                                            DEEP_STAGE_HOPS[stage].fetch_add(1, Ordering::Relaxed);
                                            block.copy_from_slice(&output);
                                        }
                                        Err(error) => {
                                            debug!(
                                                "DeepFilterNet could not process a block: {error}"
                                            )
                                        }
                                    }
                                }
                            }
                            let took =
                                started.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
                            if results.send((sequence, frame, took, lsnrs)).is_err() {
                                return;
                            }
                        }
                    }
                }
            })
            .ok()?;
        Some(Self {
            mode: Suppression::KrispBalanced,
            speech_mix: 0.0,
            fallback_gain: 1.0,
            send,
            receive,
            ready,
            failed,
            sequence: 0,
            delay,
            line: DelayLine::new(DEEP_DEFAULT_DELAY),
            level: ModelLevel::new(DEEP_DEFAULT_DELAY),
            quiet: None,
            switched_at: 0,
            standard_frames: 0,
            handovers: 0,
            standard: webrtc(standard_config()),
            state: DeepState::Warming { left: WARM_FRAMES },
            reset_pending: false,
            frame: 0,
            last_behind: None,
            took_max: 0,
            took_sum: 0,
            took_count: 0,
            #[cfg(test)]
            last_lsnr: None,
            #[cfg(test)]
            last_model_peak: [0.0; 2],
            #[cfg(test)]
            last_used_model: false,
        })
    }

    fn ready(&self) -> bool {
        self.ready.load(Ordering::Acquire) && !self.failed.load(Ordering::Acquire)
    }

    fn delay_hops(&self) -> usize {
        (self.delay.load(Ordering::Acquire) as usize + BLOCK / 2) / BLOCK
    }

    /// The frame through the model; or, while the model loads, warms up or is held after falling behind, through
    /// the standard suppressor, delayed as much as the model's output.
    fn process(&mut self, frame: &mut Frame) {
        self.frame += 1;
        let delay = self.delay.load(Ordering::Acquire) as usize;
        if delay != self.line.len {
            self.line.set_len(delay);
            self.level.gains.set_len(delay);
        }
        let force_model = self.mode.bypasses_quiet_fallback();
        let captured = *frame;
        let delayed = self.line.shift(&captured);
        let (captured, gains) = self.level.fit(&captured);
        *frame = delayed;
        #[cfg(test)]
        {
            self.last_lsnr = None;
            self.last_used_model = false;
            self.last_model_peak = [
                captured[..BLOCK].iter().fold(0.0f32, |m, s| m.max(s.abs())),
                captured[BLOCK..].iter().fold(0.0f32, |m, s| m.max(s.abs())),
            ];
        }
        if !self.mode.is_cascaded() {
            apply_gain(&mut self.standard, frame);
        }
        // Late answers are dropped, so the model can catch up.
        while self.receive.try_recv().is_ok() {}
        if !self.ready() {
            self.count_standard();
            return;
        }
        // The model's frame, and how much of it was heard at the end of the last frame (0: the standard suppressor's).
        let mut model: Option<(Frame, f32)> = None;
        match self.state {
            DeepState::Held { until } => {
                if self.frame >= until {
                    self.reset_pending = true;
                    self.state = DeepState::Warming { left: WARM_FRAMES };
                }
            }
            // Until the microphone's speech level is known (400 ms of speech), the model's input could not be brought
            // to its level and a quiet microphone would come out of it at the attenuation limit: the standard
            // suppressor carries the voice, and the model starts afresh once the level is known.
            // High-isolation modes engage DeepFilterNet 3 immediately after warmup.
            DeepState::Warming { .. } if !force_model && !self.level.confident() => {
                self.reset_pending = true
            }
            DeepState::Warming { left } => match self.enhance(captured) {
                Some(mut enhanced) if left == 0 => {
                    unfit(&mut enhanced, &gains);
                    if self.last_behind.is_some() {
                        debug!("DeepFilterNet keeps up again; standard noise suppression off");
                    }
                    self.state = DeepState::Model;
                    model = Some((enhanced, if force_model { 1.0 } else { 0.0 }));
                }
                Some(_) => self.state = DeepState::Warming { left: left - 1 },
                None => self.fall_behind(),
            },
            DeepState::Model => match self.enhance(captured) {
                Some(mut enhanced) => {
                    unfit(&mut enhanced, &gains);
                    let heard = if force_model || self.quiet == Some(false) {
                        1.0
                    } else {
                        0.0
                    };
                    model = Some((enhanced, heard));
                }
                None => self.fall_behind(),
            },
        }
        // During CPU overload keep the quieter noise floor between phrases.
        // Leave uncalibrated or quiet microphones on the original WebRTC path.
        if self.last_behind.is_some() {
            let pause = self.level.paused()
                && self.level.speech_dbfs() >= QUIET_LEAVE_DBFS
                && delayed.iter().map(|x| x * x).sum::<f32>() < 960.0 * 0.008_f32.powi(2);
            let target = if pause { 0.14 } else { 1.0 };
            let rate = if pause { 0.00032 } else { 0.008 };
            for x in &mut *frame {
                self.fallback_gain += rate * (target - self.fallback_gain);
                *x *= self.fallback_gain;
            }
        }
        let Some((mut enhanced, from)) = model else {
            self.count_standard();
            return;
        };
        // Preserve soft syllables that the model misclassifies as noise. Blend a
        // small amount of time-aligned input only for Balanced/Studio; zero dry mix
        // for Aggressive, HybridAdaptive, and TotalIsolation.
        let protect = matches!(
            self.mode,
            Suppression::KrispBalanced | Suppression::KrispStudio
        ) && self.level.unvoiced_blocks < 25;
        let target = if protect { 0.11 } else { 0.0 };
        for (x, raw) in enhanced.iter_mut().zip(delayed) {
            self.speech_mix += (target - self.speech_mix) * 0.001;
            *x += self.speech_mix * (raw - *x);
        }
        self.follow_level();
        let to = if force_model || self.quiet == Some(false) {
            1.0
        } else {
            0.0
        };
        #[cfg(test)]
        {
            self.last_used_model = to > 0.0;
        }
        if from == 1.0 && to == 1.0 {
            *frame = enhanced;
        } else {
            // A 20 ms cross-fade between the standard suppressor and the model, either way.
            for (i, (out, wet)) in frame.iter_mut().zip(enhanced).enumerate() {
                let mix = from + (to - from) * (i + 1) as f32 / 960.0;
                *out = mix * wet + (1.0 - mix) * *out;
            }
        }
        if to == 0.0 {
            self.count_standard();
        }
    }

    fn count_standard(&mut self) {
        self.standard_frames += 1;
        DEEP_STANDARD_FRAMES.fetch_add(1, Ordering::Relaxed);
    }

    /// Hands the voice to the standard suppressor while the microphone is too quiet for the model, and back once it
    /// is not: first once its level has settled (the standard suppressor carries the voice until then), each time in
    /// a pause, and not within `SWITCH_DWELL_FRAMES` of the last hand-over.
    fn follow_level(&mut self) {
        let level = self.level.speech_dbfs();
        let Some(quiet) = self.quiet else {
            if quiet_fallback() && !(self.level.settled() && self.level.paused()) {
                return;
            }
            let quiet = quiet_fallback() && level < QUIET_LEAVE_DBFS;
            debug!(
                speech_db = level,
                standard = quiet,
                "DeepFilterNet: microphone speech level known"
            );
            self.quiet = Some(quiet);
            self.switched_at = self.frame;
            return;
        };
        if !self.level.paused() || self.frame < self.switched_at + SWITCH_DWELL_FRAMES {
            return;
        }
        let now = if quiet {
            level < QUIET_LEAVE_DBFS
        } else {
            quiet_fallback() && level < QUIET_ENTER_DBFS
        };
        if now != quiet {
            self.quiet = Some(now);
            self.switched_at = self.frame;
            DEEP_LEVEL_HANDOVERS.fetch_add(1, Ordering::Relaxed);
            self.handovers += 1;
            debug!(
                speech_db = level,
                standard = now,
                handovers = self.handovers,
                standard_frames = self.standard_frames,
                "DeepFilterNet: microphone speech level crossed; hand-over"
            );
        }
    }

    /// The model missed a frame: the standard suppressor (already in `frame`) takes over for a hold.
    fn fall_behind(&mut self) {
        DEEP_FALLBACKS.fetch_add(1, Ordering::Relaxed);
        let hold = match self.last_behind {
            Some((at, hold)) if self.frame.saturating_sub(at + hold) < RELAPSE_FRAMES => {
                (hold * 2).min(MAX_HOLD_FRAMES)
            }
            _ => HOLD_FRAMES,
        };
        let mean = self.took_sum / u64::from(self.took_count.max(1));
        debug!(
            hold_ms = hold * 20,
            model_mean_us = mean,
            model_max_us = self.took_max,
            frames = self.took_count,
            "DeepFilterNet fell behind; standard noise suppression for a while"
        );
        (self.took_max, self.took_sum, self.took_count) = (0, 0, 0);
        self.last_behind = Some((self.frame, hold));
        self.state = DeepState::Held {
            until: self.frame + hold,
        };
    }

    fn enhance(&mut self, captured: Frame) -> Option<Frame> {
        if self.reset_pending {
            self.send.try_send(ToDeep::Reset).ok()?;
            self.reset_pending = false;
        }
        self.sequence += 1;
        self.send
            .try_send(ToDeep::Frame(self.sequence, captured, self.mode))
            .ok()?;
        let deadline = Instant::now() + DEEP_WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.receive.recv_timeout(left) {
                Ok((sequence, done, took, lsnrs)) if sequence == self.sequence => {
                    self.took_max = self.took_max.max(took);
                    self.took_sum += u64::from(took);
                    self.took_count = self.took_count.saturating_add(1);
                    #[cfg(test)]
                    {
                        self.last_lsnr = Some(lsnrs);
                    }
                    let _ = lsnrs;
                    return Some(done);
                }
                // A frame that came back too late for its turn is dropped.
                Ok(_) => continue,
                Err(_) => return None,
            }
        }
    }

    /// A gap in the microphone: the model and the standard suppressor start again, and the model warms up.
    fn reset(&mut self) {
        self.speech_mix = 0.0;
        self.fallback_gain = 1.0;
        self.line = DelayLine::new(self.line.len);
        // The microphone's level carries across the gap; the gains in flight belong to the model's old frames.
        self.level.gains = DelayLine::new(self.line.len);
        let config = StreamConfig::new(48_000, 1);
        self.standard.initialize(config, config, config, config);
        self.reset_pending = true;
        if !matches!(self.state, DeepState::Held { .. }) {
            self.state = DeepState::Warming { left: WARM_FRAMES };
        }
    }
}

pub(crate) struct Processor {
    webrtc: AudioProcessing,
    room: Option<crate::dereverb::Dereverb>,
    network: Option<Network>,
    behind: Behind,
    too_slow: bool,
    listened: std::collections::VecDeque<f32>,
    speech: Option<[f32; 2]>,
    deep: Option<Deep>,
    rn: Option<RnNoise>,
    standard: Option<AudioProcessing>,
    active: Option<Suppression>,
    last_sample: f32,
    pre: PreConditioner,
    finish: Finish,
    // Post-AEC microphone history only. Never includes send-side soundboard samples.
    history: [Frame; 2],
    /// WebRTC's AGC2, adaptive digital only, last in the chain.
    gain: Option<AudioProcessing>,
    settings: Option<Settings>,
    /// Energy after echo cancellation and noise suppression, before gain control, since the last
    /// [`Processor::take_suppressed_energy`].
    suppressed: f64,
    post_vad: sonora_agc2::vad_wrapper::VoiceActivityDetectorWrapper,
    rn_vad_delay: std::collections::VecDeque<f32>,
    frozen_agc_gain: f32,
    last_vad: f32,
    last_gate_open: bool,
    last_snr_db: f32,
    voice_fx: crate::voice_fx::VoiceFxProcessor,
    tx_fx_gen: u64,
    tx_fx_cache: crate::voice_fx::CompiledVoiceFx,
    audition_fx: crate::voice_fx::VoiceFxProcessor,
    audition_fx_gen: u64,
    audition_fx_cache: crate::voice_fx::CompiledVoiceFx,
}

pub(crate) fn webrtc(config: Config) -> AudioProcessing {
    AudioProcessing::builder()
        .config(config)
        .capture_config(StreamConfig::new(48_000, 1))
        .render_config(StreamConfig::new(48_000, 1))
        .build()
}

/// The desktop client's AGC2 parameters (754712 `eQ`), which its `nn()` applies whenever automatic gain control
/// is on, whatever noise suppression is chosen. AGC2 raises its gain only after a run of frames its voice detector
/// is confident are speech (sonora-agc2 `AdaptiveDigitalGainController`), so a pause after a denoiser does not build
/// up a boost; a slower, lower-capped AGC behind the denoiser left speech 10-12 dB quieter than the desktop client
/// for the first seconds of a call.
pub(crate) fn gain_config() -> Config {
    Config {
        gain_controller2: Some(GainController2 {
            input_volume_controller: false,
            adaptive_digital: Some(AdaptiveDigital {
                headroom_db: 5.0,
                max_gain_db: 50.0,
                initial_gain_db: 15.0,
                max_gain_change_db_per_second: 6.0,
                max_output_noise_level_dbfs: -50.0,
            }),
            fixed_digital: FixedDigital { gain_db: 0.0 },
        }),
        ..Default::default()
    }
}

fn webrtc_config(settings: Settings) -> Config {
    Config {
        noise_suppression: (settings.echo && settings.suppression == Suppression::Standard)
            .then(standard_suppression),
        echo_canceller: settings.echo.then_some(EchoCanceller {
            enforce_high_pass_filtering: true,
            transparent_mode: sonora::config::TransparentModeType::Hmm,
        }),
        ..Default::default()
    }
}

/// Standard: WebRTC's noise suppressor.
fn standard_suppression() -> NoiseSuppression {
    NoiseSuppression {
        // The high (18 dB) setting can mistake the quiet part of a word for
        // background, then release it at full level. WebRTC's default is 12 dB.
        level: NoiseSuppressionLevel::Moderate,
        ..Default::default()
    }
}

/// The standard suppressor alone, DeepFilterNet's stand-in while it cannot run.
fn standard_config() -> Config {
    Config {
        noise_suppression: Some(standard_suppression()),
        ..Default::default()
    }
}

/// The frame through a capture-only processor (gain control, or the standard suppressor), in place.
fn apply_gain(gain: &mut AudioProcessing, frame: &mut Frame) {
    for block in frame.as_chunks_mut::<BLOCK>().0 {
        let mut output = [0.0; BLOCK];
        if gain
            .process_capture_f32(&[&block[..]], &mut [&mut output])
            .is_ok()
        {
            block.copy_from_slice(&output);
        }
    }
}

pub(super) fn bounded(x: f32) -> f32 {
    if !x.is_finite() {
        0.0
    } else if x.abs() <= 0.96 {
        x
    } else {
        x.signum() * (0.96 + 0.04 * ((x.abs() - 0.96) * 25.0).tanh())
    }
}

fn clean(sample: &mut f32) {
    *sample = if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    };
}

impl Processor {
    pub fn new() -> Self {
        Self {
            webrtc: webrtc(Config::default()),
            room: None,
            network: None,
            behind: Behind::default(),
            too_slow: false,
            listened: Default::default(),
            speech: None,
            deep: None,
            rn: None,
            standard: None,
            active: None,
            last_sample: 0.0,
            pre: PreConditioner::new(),
            finish: Finish::new(Suppression::Off),
            history: [[0.0; 960]; 2],
            gain: None,
            settings: None,
            suppressed: 0.0,
            post_vad: sonora_agc2::vad_wrapper::VoiceActivityDetectorWrapper::with_reset_period(
                i32::MAX / 10 * 10,
                sonora_simd::detect_backend(),
                48_000,
            ),
            rn_vad_delay: std::collections::VecDeque::with_capacity(8),
            frozen_agc_gain: 1.0,
            last_vad: 0.0,
            last_gate_open: false,
            last_snr_db: 0.0,
            voice_fx: crate::voice_fx::VoiceFxProcessor::new(),
            tx_fx_gen: u64::MAX,
            tx_fx_cache: crate::voice_fx::CompiledVoiceFx::bypass(),
            audition_fx: crate::voice_fx::VoiceFxProcessor::new(),
            audition_fx_gen: u64::MAX,
            audition_fx_cache: crate::voice_fx::CompiledVoiceFx::bypass(),
        }
    }

    pub(crate) fn last_vad(&self) -> f32 {
        self.last_vad
    }

    pub(crate) fn last_gate_open(&self) -> bool {
        self.last_gate_open
    }

    pub(crate) fn last_snr_db(&self) -> f32 {
        self.last_snr_db
    }

    pub(crate) fn hard_gate_active(&self) -> bool {
        self.active.is_some_and(Suppression::uses_hard_gate)
    }

    fn analyze_post_vad(&mut self, frame: &Frame) -> [f32; 2] {
        let mut vad = [0.0f32; 2];
        for (slot, block) in vad.iter_mut().zip(frame.as_chunks::<BLOCK>().0) {
            let scaled: [f32; BLOCK] = block.map(|s| {
                if s.is_finite() {
                    (s * 32_768.0).clamp(-32_768.0, 32_767.0)
                } else {
                    0.0
                }
            });
            let p = self.post_vad.analyze(&scaled);
            *slot = if p.is_finite() {
                p.clamp(0.0, 1.0)
            } else {
                0.0
            };
        }
        vad
    }

    /// The energy between noise suppression and gain control since the last call, for the call's debug log.
    pub fn take_suppressed_energy(&mut self) -> f64 {
        std::mem::take(&mut self.suppressed)
    }

    /// Follows the prefs: WebRTC's config when echo changes, the network loaded when it suppresses the noise
    /// or the gate listens to it (`gated`), and dropped when neither does.
    fn follow(&mut self, prefs: &ProcessingPrefs, gated: bool) {
        let chosen = prefs.suppression();
        let settings = Settings {
            suppression: if chosen == Suppression::Dpdfnet && self.too_slow {
                Suppression::Standard
            } else {
                chosen
            },
            echo: prefs.echo_cancellation(),
            room_echo: prefs.room_echo(),
            agc: prefs.automatic_gain_control(),
            detector: gated
                && !self.too_slow
                && prefs.auto_threshold()
                && prefs.advanced_voice_activity()
                && !prefs.push_to_talk(),
        };
        if self.settings == Some(settings) {
            return;
        }
        debug!(?settings, "voice microphone processing");
        if self.settings.is_none_or(|old| {
            old.echo != settings.echo
                || (settings.echo
                    && (old.suppression == Suppression::Standard)
                        != (settings.suppression == Suppression::Standard))
        }) {
            self.webrtc.apply_config(webrtc_config(settings));
        }
        // With AEC, Sonora processes suppression and echo together. Without
        // it, keep a stand-alone suppressor for a full outgoing crossfade.
        if settings.suppression == Suppression::Standard {
            if settings.echo {
                self.standard = None;
            } else if self.standard.is_none() {
                self.standard = Some(webrtc(standard_config()));
            }
        }
        if !settings.agc {
            self.gain = None;
        } else if self.gain.is_none() {
            self.gain = Some(webrtc(gain_config()));
        }
        if !settings.room_echo {
            self.room = None;
        } else if self.room.is_none() {
            self.room = Some(crate::dereverb::Dereverb::new());
        }
        if settings.suppression != Suppression::Dpdfnet && !settings.detector {
            self.network = None;
        } else if self.network.is_none() {
            self.network = Some(Network::start());
        }
        self.settings = Some(settings);
    }

    /// A gap in the microphone (mute, a reopened device): the processors forget what came before.
    pub fn reset(&mut self) {
        let config = StreamConfig::new(48_000, 1);
        self.webrtc.initialize(config, config, config, config);
        self.history.fill([0.0; 960]);
        self.listened.clear();
        self.speech = None;
        if let Some(Network::Ready(denoiser)) = &mut self.network {
            denoiser.reset();
        }
        self.pre.reset();
        self.active = None;
        self.rn = None;
        self.standard = None;
        self.settings = None;
        self.rn_vad_delay.clear();
        self.frozen_agc_gain = 1.0;
        self.last_vad = 0.0;
        self.last_gate_open = false;
        self.last_snr_db = 0.0;
        self.voice_fx.reset();
        self.audition_fx.reset();
        self.tx_fx_gen = u64::MAX;
        self.audition_fx_gen = u64::MAX;
        if self.room.is_some() {
            self.room = Some(crate::dereverb::Dereverb::new());
        }
        if let Some(deep) = &mut self.deep {
            deep.reset();
        }
    }

    /// What the speakers are about to play, the echo canceller's reference.
    pub fn render(&mut self, frame: &Frame, prefs: &ProcessingPrefs) {
        if self.settings.is_none() {
            self.follow(prefs, false);
        }
        if !self.settings.is_some_and(|settings| settings.echo) {
            return;
        }
        let mut output = [0.0; BLOCK];
        for block in frame.as_chunks::<BLOCK>().0 {
            if self
                .webrtc
                .process_render_f32(&[block], &mut [&mut output])
                .is_err()
            {
                debug!("echo cancellation could not take the speakers' audio");
                return;
            }
        }
    }

    /// The microphone's frame, processed in place (pre-FX + Voice FX applied exactly once).
    pub fn capture(&mut self, frame: &mut Frame, prefs: &ProcessingPrefs) {
        let started = Instant::now();
        if self.capture_pre_fx(frame, prefs, false) {
            self.apply_voice_fx(frame, prefs);
            self.last_sample = frame[959];
        }
        prefs.set_frame_us(started.elapsed().as_micros().min(u128::from(u32::MAX)) as u32);
    }

    /// Runs AEC, dereverb, noise suppression, AGC2, and hard-gate envelope WITHOUT Voice FX.
    /// Returns `false` if `test_bypass` or no settings were active.
    fn capture_pre_fx(&mut self, frame: &mut Frame, prefs: &ProcessingPrefs, gated: bool) -> bool {
        self.speech = None;
        if prefs.test_bypass() {
            frame.iter_mut().for_each(clean);
            self.last_vad = 0.0;
            self.last_gate_open = true;
            self.last_snr_db = 0.0;
            self.last_sample = frame[959];
            return false;
        }
        let Some((settings, switched)) = self.capture_before_gain(frame, prefs, gated) else {
            return false;
        };
        let hard_gate = settings.suppression.uses_hard_gate();
        // Lock AGC so it NEVER boosts silence or background noise when the gate is closed or AI VAD is low.
        let agc_allowed = if hard_gate {
            self.finish.is_open_or_holding() && self.last_vad >= 0.35
        } else if !matches!(
            settings.suppression,
            Suppression::Off | Suppression::Dpdfnet
        ) {
            self.last_vad >= 0.28
        } else {
            true
        };
        if let Some(gain) = &mut self.gain {
            if agc_allowed {
                let in_rms = (frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32).sqrt();
                apply_gain(gain, frame);
                if in_rms > 1e-4 {
                    let out_rms =
                        (frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32).sqrt();
                    self.frozen_agc_gain = (out_rms / in_rms).clamp(0.25, 8.0);
                }
            } else if hard_gate && self.finish.is_audibly_open() {
                for s in &mut *frame {
                    *s *= self.frozen_agc_gain;
                }
            }
        }
        if hard_gate {
            self.finish.apply_hard_gate_envelope(frame);
            self.last_gate_open = self.finish.is_open_or_holding();
            self.last_snr_db = self.finish.snr_db();
        } else {
            self.last_gate_open = self.last_vad >= 0.35;
            self.last_snr_db = 0.0;
        }
        // The combined WebRTC echo/suppression path and AGC can change the first
        // sample independently of the engine crossfade. Smooth any residual step
        // over 2 ms, with a bounded convex mix even at opposite-polarity peaks.
        if switched {
            for (i, x) in frame[..96].iter_mut().enumerate() {
                let t = i as f32 / 95.0;
                let mix = t * t * (3.0 - 2.0 * t);
                *x = self.last_sample * (1.0 - mix) + *x * mix;
            }
        }
        if settings.suppression != Suppression::Off
            || settings.agc
            || settings.echo
            || settings.room_echo
        {
            for x in &mut *frame {
                *x = bounded(*x);
            }
        }
        self.last_sample = frame[959];
        true
    }

    /// Applies the active outgoing Voice FX snapshot once (bit-identical in steady Off bypass).
    pub(crate) fn apply_voice_fx(&mut self, frame: &mut Frame, prefs: &ProcessingPrefs) {
        prefs.load_tx_voice_fx(&mut self.tx_fx_gen, &mut self.tx_fx_cache);
        self.voice_fx.process_compiled(frame, &self.tx_fx_cache);
        if !self.voice_fx.is_steady_bypass() {
            for x in &mut *frame {
                *x = bounded(*x);
            }
        }
        self.last_sample = frame[959];
    }

    fn capture_before_gain(
        &mut self,
        frame: &mut Frame,
        prefs: &ProcessingPrefs,
        gated: bool,
    ) -> Option<(Settings, bool)> {
        self.follow(prefs, gated);
        let settings = self.settings?;
        frame.iter_mut().for_each(clean);
        let use_webrtc = settings.echo;
        for block in frame.as_chunks_mut::<BLOCK>().0 {
            if use_webrtc {
                let mut output = [0.0; BLOCK];
                let processed = self
                    .webrtc
                    .process_capture_f32(&[&block[..]], &mut [&mut output]);
                match processed {
                    Ok(()) => block.copy_from_slice(&output),
                    Err(_) => debug!("WebRTC could not process the microphone"),
                }
            }
            if let Some(room) = &mut self.room {
                room.block(block);
            }
        }
        let switched = self.active.is_some_and(|mode| mode != settings.suppression);
        self.suppress(settings.suppression, frame, prefs.isolation_strength());
        if gated {
            self.wait_for_network(frame);
        }
        self.suppressed += frame
            .iter()
            .map(|s| f64::from(*s) * f64::from(*s))
            .sum::<f64>();
        Some((settings, switched))
    }

    /// Processes a local-only audition copy (Hear Myself / Try Live / VoiceLab preview) with level
    /// limiting. Never modifies the outgoing transmitted frame.
    pub fn apply_audition_fx(&mut self, frame: &mut Frame, prefs: &ProcessingPrefs) {
        prefs.load_audition_voice_fx(&mut self.audition_fx_gen, &mut self.audition_fx_cache);
        self.audition_fx
            .process_compiled(frame, &self.audition_fx_cache);
        crate::voice_fx::monitor_limit(frame);
    }

    /// Runs the microphone path through the gate's inputs, before outgoing FX.
    pub(crate) fn capture_for_gate(
        &mut self,
        frame: &mut Frame,
        prefs: &ProcessingPrefs,
    ) -> (bool, Option<[f32; 2]>) {
        let processed = self.capture_pre_fx(frame, prefs, true);
        let taken_out = prefs.suppression() == Suppression::Dpdfnet && !prefs.auto_threshold();
        let speech = self
            .speech
            .filter(|_| taken_out || self.settings.is_some_and(|settings| settings.detector));
        (processed, speech)
    }

    #[cfg(test)]
    pub(crate) fn capture_gated(
        &mut self,
        frame: &mut Frame,
        prefs: &ProcessingPrefs,
    ) -> Option<[f32; 2]> {
        self.capture_for_gate(frame, prefs).1
    }

    /// Samples from a sound to the network's word on it, where the network only listens. Without them the gate would
    /// open after the first consonant.
    const LISTENING: usize = 3 * BLOCK;

    fn wait_for_network(&mut self, frame: &mut Frame) {
        if !self.settings.is_some_and(|settings| {
            settings.detector && settings.suppression != Suppression::Dpdfnet
        }) {
            self.listened.clear();
            return;
        }
        // The fork's neural filters already buffer input. Delay only the
        // missing part of the detector lookahead to keep speech aligned.
        let delay = match self.settings.map(|s| s.suppression) {
            Some(m) if m.is_deep() => 0,
            Some(m) if m.is_rn() => Self::LISTENING - 2 * BLOCK,
            _ => Self::LISTENING,
        };
        if self.listened.len() != delay {
            self.listened.clear();
            self.listened.resize(delay, 0.0);
        }
        if delay == 0 {
            return;
        }
        self.listened.extend(frame.iter());
        for (sample, earlier) in frame.iter_mut().zip(self.listened.drain(..960)) {
            *sample = earlier;
        }
    }

    /// The frame through the network, which takes the noise out of it (`suppresses`) or only listens. Silence goes
    /// out for the moment it takes to load.
    fn run_network(&mut self, frame: &mut Frame, suppresses: bool) -> Option<[f32; 2]> {
        let network = self.network.as_mut()?;
        let Some(denoiser) = network.ready() else {
            if suppresses {
                *frame = [0.0; 960];
            }
            return None;
        };
        let started = Instant::now();
        let mut heard = *frame;
        let mut speech = [0.0; 2];
        for (speech, block) in speech.iter_mut().zip(heard.as_chunks_mut::<BLOCK>().0) {
            *speech = denoiser.process(block);
        }
        if suppresses {
            *frame = heard;
        }
        if self.behind.after(started.elapsed()) {
            warn!("this processor is too slow for DPDFNet; standard noise suppression instead");
            self.too_slow = true;
        }
        Some(speech)
    }

    /// The network, when chosen, is loaded.
    #[cfg(test)]
    pub(crate) fn network_ready(&mut self) -> bool {
        self.network
            .as_mut()
            .is_none_or(|network| network.ready().is_some())
    }

    #[cfg(test)]
    pub(crate) fn capture_probe(
        &mut self,
        frame: &mut Frame,
        prefs: &ProcessingPrefs,
    ) -> (Frame, Option<[f32; 2]>) {
        let _ = self.capture_before_gain(frame, prefs, true);
        let denoised = *frame;
        if let Some(gain) = &mut self.gain {
            apply_gain(gain, frame);
        }
        frame.iter_mut().for_each(clean);
        (denoised, self.speech)
    }

    fn engine(&mut self, mode: Suppression, frame: &mut Frame) -> [f32; 2] {
        if mode == Suppression::Dpdfnet {
            return self.speech.unwrap_or([0.0; 2]);
        }
        if mode.uses_pre_hpf() {
            self.pre.process(frame);
        }
        if mode.is_cascaded() {
            // Cascaded dual-AI suppression: RNNoise v0.2 (full 480-sample chunking with +-32768 scaling)
            // feeds directly into DeepFilterNet 3 (unlimited attenuation >= 100 dB, zero dry mix).
            let rn_vad = if let Some(rn) = &mut self.rn {
                rn.process(frame)
            } else {
                [0.0; 2]
            };
            let deep_ready = self.deep.as_ref().is_some_and(Deep::ready);
            let delay_hops = self.deep.as_ref().map_or(0, Deep::delay_hops);
            if let Some(deep) = &mut self.deep {
                deep.mode = mode;
                deep.process(frame);
            }
            if !deep_ready {
                return rn_vad;
            }
            let mut aligned_rn_vad = [0.0f32; 2];
            while self.rn_vad_delay.len() > delay_hops {
                self.rn_vad_delay.pop_front();
            }
            while self.rn_vad_delay.len() < delay_hops {
                self.rn_vad_delay.push_front(0.0);
            }
            for (slot, p) in aligned_rn_vad.iter_mut().zip(rn_vad) {
                self.rn_vad_delay.push_back(p);
                *slot = self.rn_vad_delay.pop_front().unwrap_or(0.0);
            }
            let post_vad = self.analyze_post_vad(frame);
            return if mode == Suppression::TotalIsolation {
                [0, 1].map(|i| aligned_rn_vad[i].min((post_vad[i] * 1.15).min(1.0)))
            } else {
                [0, 1].map(|i| (0.55 * aligned_rn_vad[i] + 0.45 * post_vad[i]).clamp(0.0, 1.0))
            };
        }
        if mode.is_deep() {
            if let Some(deep) = &mut self.deep {
                deep.mode = mode;
                deep.process(frame);
            }
            return self.analyze_post_vad(frame);
        } else if mode.is_rn() {
            if let Some(rn) = &mut self.rn {
                return rn.process(frame);
            }
        } else if mode == Suppression::Standard
            && !self.settings.is_some_and(|s| s.echo)
            && let Some(ns) = &mut self.standard
        {
            apply_gain(ns, frame);
            return self.analyze_post_vad(frame);
        } else if mode == Suppression::Standard {
            return self.analyze_post_vad(frame);
        }
        self.analyze_post_vad(frame)
    }

    fn suppress(&mut self, mode: Suppression, frame: &mut Frame, isolation_strength: f32) {
        let input = *frame;
        let old = self.active;
        // Score the post-AEC microphone once per block. No FX, audition or
        // soundboard audio can enter the network or feed back into the gate.
        self.speech = self.run_network(frame, mode == Suppression::Dpdfnet);
        let mut outgoing = input;
        let mut previous = None;
        if old != Some(mode) {
            // Different engines process the same live input for one transition frame.
            // Within a family, keep recurrent state and process each hop only once.
            let shared =
                old.is_some_and(|m| (m.is_deep() && mode.is_deep()) || (m.is_rn() && mode.is_rn()));
            if let Some(m) = old
                && !shared
            {
                // DPDFNet already read this block for the detector (or has
                // unloaded). Never crossfade its output with an unfiltered mic.
                if m == Suppression::Dpdfnet {
                    outgoing.fill(self.last_sample);
                }
                let vad = self.engine(m, &mut outgoing);
                if m.uses_hard_gate() {
                    self.finish
                        .analyze_hard_gate(m, &mut outgoing, vad, isolation_strength);
                    self.finish.apply_hard_gate_envelope(&mut outgoing);
                } else {
                    self.finish
                        .apply_non_gate(m, &mut outgoing, &self.history[1]);
                }
            }
            if mode.is_deep() {
                if self.deep.is_none() {
                    self.deep = Deep::start();
                    if let Some(deep) = &mut self.deep {
                        // Fill the fallback delay before it becomes audible.
                        if old.is_some() {
                            for raw in &self.history {
                                let mut delayed = deep.line.shift(raw);
                                apply_gain(&mut deep.standard, &mut delayed);
                            }
                        }
                    }
                }
            } else {
                self.deep = None;
                DEEP_BOOST.store(0f32.to_bits(), Ordering::Relaxed);
            }
            if mode.is_rn() {
                if self.rn.is_none() {
                    self.rn = RnNoise::new();
                    if old.is_some()
                        && let Some(rn) = &mut self.rn
                    {
                        let mut prime = self.history[1];
                        rn.process(&mut prime);
                    }
                }
            } else {
                self.rn = None;
            }
            if old.is_some_and(Suppression::is_cascaded) != mode.is_cascaded() {
                self.rn_vad_delay.clear();
            }
            if mode != Suppression::Standard {
                self.standard = None;
            }
            let finish = std::mem::replace(&mut self.finish, Finish::new(mode));
            if shared {
                previous = Some(finish);
            }
            self.active = Some(mode);
        }
        let vad = self.engine(mode, frame);
        self.last_vad = vad[0].max(vad[1]);
        if let (Some(m), Some(mut finish)) = (old, previous) {
            outgoing = *frame;
            if m.uses_hard_gate() {
                finish.analyze_hard_gate(m, &mut outgoing, vad, isolation_strength);
                finish.apply_hard_gate_envelope(&mut outgoing);
            } else {
                finish.apply_non_gate(m, &mut outgoing, &self.history[1]);
            }
        }
        if mode.uses_hard_gate() {
            self.finish
                .analyze_hard_gate(mode, frame, vad, isolation_strength);
        } else {
            self.finish.apply_non_gate(mode, frame, &self.history[1]);
        }
        if old.is_some() && old != Some(mode) {
            for (i, (out, from)) in frame.iter_mut().zip(outgoing).enumerate() {
                let t = i as f32 / 959.0;
                let mix = t * t * (3.0 - 2.0 * t);
                *out = from + mix * (*out - from);
            }
        }
        self.history[0] = self.history[1];
        self.history[1] = input;
    }

    /// DeepFilterNet is loaded and running (tests, and the log).
    #[cfg(test)]
    pub(crate) fn deep_ready(&self) -> bool {
        self.deep.as_ref().is_some_and(Deep::ready)
    }

    /// The microphone's speech level as DeepFilterNet's estimator reads it, the frames the standard suppressor
    /// carried in its place and the hand-overs for the microphone's level (the bench).
    #[cfg(test)]
    pub(crate) fn deep_counts(&self) -> Option<(f32, u64, u64)> {
        self.deep.as_ref().map(|deep| {
            (
                deep.level.speech_dbfs(),
                deep.standard_frames,
                deep.handovers,
            )
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_delay_line_gives_back_what_went_in_its_length_before() {
        let mut line = super::DelayLine::new(1440);
        let frame = |n: usize| -> crate::Frame { std::array::from_fn(|i| (n * 960 + i) as f32) };
        // 1440 samples of silence first, then sample k of the input comes out 1440 samples later.
        let first = line.shift(&frame(0));
        assert!(first.iter().all(|value| *value == 0.0));
        let second = line.shift(&frame(1));
        assert!(second[..480].iter().all(|value| *value == 0.0));
        assert_eq!(second[480], 0.0);
        assert_eq!(second[481], 1.0);
        let third = line.shift(&frame(2));
        assert_eq!(third[0], 480.0);
        // A shorter delay keeps the newest history and stays continuous.
        line.set_len(960);
        let fourth = line.shift(&frame(3));
        assert_eq!(fourth[0], 1920.0);
    }

    use super::*;

    /// The desktop client's AGC2 (754712 `eQ`): adaptive digital only, 5 dB headroom, up to 50 dB of gain starting
    /// at 15 dB and moving at most 6 dB a second, noise held under -50 dBFS, no fixed gain.
    #[test]
    fn gain_control_follows_the_desktop_clients_agc2() {
        let gain = gain_config().gain_controller2.unwrap();
        assert!(!gain.input_volume_controller, "enableAnalog: false");
        let adaptive = gain.adaptive_digital.unwrap();
        assert_eq!(adaptive.headroom_db, 5.0);
        assert_eq!(adaptive.max_gain_db, 50.0);
        assert_eq!(adaptive.initial_gain_db, 15.0);
        assert_eq!(adaptive.max_gain_change_db_per_second, 6.0);
        assert_eq!(adaptive.max_output_noise_level_dbfs, -50.0);
        assert_eq!(gain.fixed_digital.gain_db, 0.0);
    }

    /// Every suppression choice gets the same gain control, and turning AGC off drops it.
    #[test]
    fn every_suppression_choice_gets_the_same_gain_control() {
        for suppression in Suppression::ALL {
            let prefs = ProcessingPrefs::new();
            prefs.set_suppression(suppression);
            prefs.set_automatic_gain_control(true);
            let mut processor = Processor::new();
            processor.follow(&prefs, false);
            assert!(processor.gain.is_some(), "{suppression:?}");
            prefs.set_automatic_gain_control(false);
            processor.follow(&prefs, false);
            assert!(processor.gain.is_none(), "{suppression:?}");
        }
    }

    /// A model that does not answer in time: the standard suppressor carries the voice from that frame on, the model
    /// is left alone (and not waited on) for the hold, and falling behind again soon after doubles the hold.
    #[test]
    fn a_late_denoiser_hands_over_to_the_standard_suppressor_for_a_hold() {
        let (send, requests) = mpsc::sync_channel(64);
        let (_results, receive) = mpsc::sync_channel(1);
        // A restarted model is fed once the microphone's speech level is known.
        let mut level = ModelLevel::new(0);
        let talk = crate::level_lab::scaled(&crate::level_lab::speech(2.0), -26.0);
        for chunk in talk.as_chunks::<960>().0 {
            level.fit(chunk);
        }
        assert!(level.confident());
        let mut deep = Deep {
            mode: Suppression::KrispBalanced,
            speech_mix: 0.0,
            fallback_gain: 1.0,
            send,
            receive,
            ready: Arc::new(AtomicBool::new(true)),
            failed: Arc::new(AtomicBool::new(false)),
            sequence: 0,
            delay: Arc::new(AtomicU32::new(0)),
            line: DelayLine::new(0),
            level,
            quiet: None,
            switched_at: 0,
            standard_frames: 0,
            handovers: 0,
            standard: webrtc(standard_config()),
            state: DeepState::Model,
            reset_pending: false,
            frame: 0,
            last_behind: None,
            took_max: 0,
            took_sum: 0,
            took_count: 0,
            last_lsnr: None,
            last_model_peak: [0.0; 2],
            last_used_model: false,
        };
        let mut reference = webrtc(standard_config());
        let mut seed = 5u32;
        let mut next = move || -> Frame {
            std::array::from_fn(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.2
            })
        };
        let mut step = |deep: &mut Deep| {
            let input = next();
            let (mut frame, mut expected) = (input, input);
            deep.process(&mut frame);
            apply_gain(&mut reference, &mut expected);
            assert_eq!(frame, expected, "the standard suppressor's frame goes out");
        };
        step(&mut deep);
        assert_eq!(
            deep.state,
            DeepState::Held {
                until: 1 + HOLD_FRAMES
            }
        );
        assert_eq!(requests.try_iter().count(), 1);
        let started = Instant::now();
        for _ in 1..HOLD_FRAMES {
            step(&mut deep);
        }
        assert_eq!(
            requests.try_iter().count(),
            0,
            "the held model is left alone"
        );
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "nothing waits on a held model"
        );
        // The hold ends, the model restarts and misses again: twice the hold.
        step(&mut deep);
        assert_eq!(deep.state, DeepState::Warming { left: WARM_FRAMES });
        step(&mut deep);
        assert_eq!(
            deep.state,
            DeepState::Held {
                until: 2 + 3 * HOLD_FRAMES
            }
        );
        assert!(matches!(
            requests.try_iter().collect::<Vec<_>>()[..],
            [ToDeep::Reset, ToDeep::Frame(..)]
        ));
    }

    fn energy(frames: &[Frame]) -> f32 {
        frames
            .iter()
            .flat_map(|frame| frame.iter())
            .map(|sample| sample * sample)
            .sum()
    }

    /// A tone the speakers play comes back into the microphone quieter and later; with echo cancellation on,
    /// once AEC3 has adapted, far less of it is sent than without.
    #[test]
    fn echo_cancellation_takes_out_what_the_speakers_played() {
        let prefs = ProcessingPrefs::new();
        prefs.set_suppression(Suppression::None);
        let run = |echo: bool| {
            prefs.set_echo_cancellation(echo);
            let mut processor = Processor::new();
            let mut seed = 1u32;
            let mut noise = move || {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
            };
            let mut played: Vec<f32> = Vec::new();
            let mut sent = Vec::new();
            for index in 0..300 {
                let mut speaker = [0.0f32; 960];
                for sample in &mut speaker {
                    *sample = noise() * 0.5;
                }
                processor.render(&speaker, &prefs);
                played.extend_from_slice(&speaker);
                // 10 ms of delay and half the level, as a room would send it back.
                let mut microphone = [0.0f32; 960];
                for (offset, sample) in microphone.iter_mut().enumerate() {
                    let at = played.len() as isize - 960 + offset as isize - 480;
                    if at >= 0 {
                        *sample = played[at as usize] * 0.5;
                    }
                }
                processor.capture(&mut microphone, &prefs);
                if index >= 200 {
                    sent.push(microphone);
                }
            }
            energy(&sent)
        };
        let without = run(false);
        let with = run(true);
        assert!(
            with < without * 0.1,
            "echo left: {with} of {without} without cancellation"
        );
    }

    /// Krisp's stand-in loads off the worker, then turns steady noise down.
    #[test]
    fn deepfilternet_loads_and_turns_noise_down() {
        let prefs = ProcessingPrefs::new();
        prefs.set_echo_cancellation(false);
        prefs.set_suppression(Suppression::DeepFilterNet);
        let mut processor = Processor::new();
        let mut seed = 7u32;
        let mut noise = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.05
        };
        let deadline = Instant::now() + Duration::from_secs(120);
        while !processor.deep_ready() {
            let mut frame = [0.0f32; 960];
            processor.capture(&mut frame, &prefs);
            let deep = processor.deep.as_ref().expect("Krisp starts DeepFilterNet");
            assert!(
                !deep.failed.load(Ordering::Acquire),
                "DeepFilterNet failed to load"
            );
            assert!(
                Instant::now() < deadline,
                "DeepFilterNet did not load in time"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        // The model is heard once the microphone's speech level has settled: eight seconds of a talker first.
        let talk = crate::level_lab::scaled(&crate::level_lab::speech(8.0), -26.0);
        for chunk in talk.as_chunks::<960>().0 {
            let mut frame = *chunk;
            processor.capture(&mut frame, &prefs);
            std::thread::sleep(Duration::from_millis(20));
        }
        let deep = processor.deep.as_ref().unwrap();
        assert_eq!(deep.state, DeepState::Model);
        assert_eq!(
            deep.quiet,
            Some(false),
            "a -26 dBFS talker is heard through the model"
        );
        let mut input = Vec::new();
        let mut output = Vec::new();
        for index in 0..150 {
            let mut frame = [0.0f32; 960];
            for sample in &mut frame {
                *sample = noise();
            }
            let before = frame;
            processor.capture(&mut frame, &prefs);
            // Frames arrive every 20 ms in a call; fed faster, a loaded machine's model thread falls behind and
            // frames pass through unfiltered, which made this test fail only under load.
            std::thread::sleep(Duration::from_millis(20));
            if index >= 50 {
                input.push(before);
                output.push(frame);
            }
        }
        let (before, after) = (energy(&input), energy(&output));
        assert!(after < before * 0.1, "noise left: {after} of {before}");
    }

    /// Standard is WebRTC's suppressor: steady noise comes out quieter once it has learned it.
    #[test]
    fn standard_suppression_turns_steady_noise_down() {
        let prefs = ProcessingPrefs::new();
        prefs.set_echo_cancellation(false);
        prefs.set_suppression(Suppression::Standard);
        let mut processor = Processor::new();
        let mut seed = 11u32;
        let mut noise = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.05
        };
        let (mut input, mut output) = (Vec::new(), Vec::new());
        for index in 0..300 {
            let mut frame = [0.0f32; 960];
            for sample in &mut frame {
                *sample = noise();
            }
            let before = frame;
            processor.capture(&mut frame, &prefs);
            if index >= 150 {
                input.push(before);
                output.push(frame);
            }
        }
        let (before, after) = (energy(&input), energy(&output));
        assert!(after < before * 0.5, "noise left: {after} of {before}");
    }

    /// A gap in the microphone (each unmute) restarts DeepFilterNet, and the voice keeps the model's delay. It used to
    /// fall 50 ms further behind with every restart, and went out twice: a lagging copy under the current one.
    #[test]
    fn deepfilternet_keeps_its_delay_across_restarts() {
        let prefs = ProcessingPrefs::new();
        prefs.set_echo_cancellation(false);
        prefs.set_automatic_gain_control(false);
        prefs.set_suppression(Suppression::DeepFilterNet);
        let mut processor = Processor::new();
        let deadline = Instant::now() + Duration::from_secs(120);
        while !processor.deep_ready() {
            let mut frame = [0.0f32; 960];
            processor.capture(&mut frame, &prefs);
            assert!(
                Instant::now() < deadline,
                "DeepFilterNet did not load in time"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        // The model is heard once the microphone's speech level has settled.
        let talk = crate::level_lab::scaled(&crate::level_lab::speech(8.0), -26.0);
        for chunk in talk.as_chunks::<960>().0 {
            let mut frame = *chunk;
            processor.capture(&mut frame, &prefs);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(processor.deep.as_ref().unwrap().quiet, Some(false));
        let mut seed = 3u32;
        let mut noise = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.15
        };
        // Half a second of a voiced sound (150 Hz and its harmonics, its loudness wavering) over a noise floor, the
        // processors restarted before each, as an unmute does.
        const FRAMES: usize = 25;
        let mut lags = Vec::new();
        for _ in 0..6 {
            processor.reset();
            let (mut input, mut output) = (Vec::new(), Vec::new());
            for index in 0..FRAMES {
                let mut frame = [0.0f32; 960];
                for (i, sample) in frame.iter_mut().enumerate() {
                    let t = (index * 960 + i) as f32 / 48_000.0;
                    let envelope = 0.15 * (1.0 + (2.0 * std::f32::consts::PI * 3.0 * t).sin());
                    *sample = noise()
                        + envelope
                            * (1..8)
                                .map(|h| {
                                    (2.0 * std::f32::consts::PI * 150.0 * h as f32 * t).sin()
                                        / h as f32
                                })
                                .sum::<f32>();
                }
                input.extend_from_slice(&frame);
                processor.capture(&mut frame, &prefs);
                output.extend_from_slice(&frame);
                std::thread::sleep(Duration::from_millis(20));
            }
            // The delay at which the output's loudness best follows the input's, in 10 ms steps up to 400 ms.
            let envelope = |signal: &[f32]| -> Vec<f32> {
                signal
                    .chunks(480)
                    .map(|block| block.iter().map(|s| s * s).sum::<f32>().sqrt())
                    .collect()
            };
            let (a, b) = (envelope(&input), envelope(&output));
            let mean = |x: &[f32]| x.iter().sum::<f32>() / x.len() as f32;
            let (ma, mb) = (mean(&a), mean(&b));
            let best = (0..40)
                .max_by(|&x, &y| {
                    let score = |lag: usize| -> f32 {
                        (0..a.len() - lag)
                            .map(|i| (a[i] - ma) * (b[i + lag] - mb))
                            .sum::<f32>()
                    };
                    score(x).total_cmp(&score(y))
                })
                .unwrap();
            lags.push(best * 10);
        }
        assert!(
            lags.iter().all(|ms| *ms <= 60),
            "the voice fell behind across restarts (ms after each restart): {lags:?}"
        );
    }

    #[test]
    fn all_deep_profiles_share_one_loaded_model() {
        let deep = Deep::start().expect("denoiser worker");
        let deadline = Instant::now() + Duration::from_secs(120);
        while !deep.ready() {
            assert!(!deep.failed.load(Ordering::Acquire) && Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        let speech = crate::level_lab::scaled(&crate::level_lab::speech(0.5), -18.0);
        let mut seq = 0;
        for mode in Suppression::ALL.into_iter().filter(|m| m.is_deep()) {
            let mut power = 0.0;
            for frame in speech.as_chunks::<960>().0 {
                seq += 1;
                deep.send.send(ToDeep::Frame(seq, *frame, mode)).unwrap();
                let (id, out, _, _) = deep.receive.recv_timeout(Duration::from_secs(5)).unwrap();
                assert_eq!(id, seq);
                assert!(out.iter().all(|x| x.is_finite()));
                power += out.iter().map(|x| x * x).sum::<f32>();
            }
            assert!(power > 0.001, "{mode:?} produced no signal");
            deep.send.send(ToDeep::Reset).unwrap();
        }
    }

    #[test]
    fn all_modes_switch_live_with_finite_frames_and_continuous_edges() {
        let prefs = ProcessingPrefs::new();
        prefs.set_echo_cancellation(false);
        prefs.set_automatic_gain_control(false);
        let mut processor = Processor::new();
        let mut prev = 0.0;
        let mut n = 0;
        for mode in Suppression::ALL.into_iter().chain([
            Suppression::RnNoise2Light,
            Suppression::Off,
            Suppression::KrispStudio,
            Suppression::Off,
        ]) {
            prefs.set_suppression(mode);
            for i in 0..4 {
                let mut frame = std::array::from_fn(|_| {
                    n += 1;
                    0.16 * (n as f32 * 0.023).sin()
                });
                let raw = frame;
                processor.capture(&mut frame, &prefs);
                assert!(frame.iter().all(|x| x.abs() <= 1.0));
                assert!((prev - frame[0]).abs() < 0.04, "click at {mode:?}");
                if mode == Suppression::Off && i > 0 {
                    assert_eq!(raw, frame);
                }
                assert_eq!(processor.rn.is_some(), mode.is_rn());
                assert_eq!(processor.deep.is_some(), mode.is_deep());
                prev = frame[959];
            }
        }
        for mode in Suppression::ALL {
            prefs.set_suppression(mode);
            let mut frame = [f32::NAN; 960];
            frame[0] = f32::INFINITY;
            processor.capture(&mut frame, &prefs);
            assert!(frame.iter().all(|x| x.abs() <= 1.0));
        }
    }

    #[test]
    fn choosing_another_suppression_drops_deepfilternet() {
        let prefs = ProcessingPrefs::new();
        let mut processor = Processor::new();
        let mut frame = [0.0f32; 960];
        processor.capture(&mut frame, &prefs);
        assert!(processor.deep.is_some());
        prefs.set_suppression(Suppression::Standard);
        processor.capture(&mut frame, &prefs);
        assert!(processor.deep.is_none());
    }

    #[test]
    fn telemetry_records_noise_reduction_and_vad() {
        let prefs = ProcessingPrefs::new();
        prefs.set_noise_telemetry(-32.0, -52.0, 0.85, true, true, 18.0);
        let t = prefs.telemetry();
        assert_eq!(t.raw_db, -32.0);
        assert_eq!(t.denoised_db, -52.0);
        assert!(t.reduction_db > 0.0);
        assert!(t.vad_active);
        assert!(t.gate_open);
        assert!((t.snr_db - 18.0).abs() < 1e-5);
        assert!((t.vad_prob - 0.85).abs() < 1e-5);
        assert_eq!(t.latency_ms, Suppression::KrispBalanced.algo_latency_ms());
        assert!(!t.bypass_active);
    }

    #[test]
    fn test_bypass_passes_raw_frame_and_reports_zero_latency() {
        let prefs = ProcessingPrefs::new();
        prefs.set_suppression(Suppression::HybridAdaptive);
        prefs.set_test_bypass(true);
        let mut processor = Processor::new();
        let raw: Frame = std::array::from_fn(|i| 0.3 * (i as f32 * 0.13).sin());
        let mut frame = raw;
        processor.capture(&mut frame, &prefs);
        assert_eq!(frame, raw);
        let t = prefs.telemetry();
        assert!(t.bypass_active);
        assert_eq!(t.latency_ms, 0);
        prefs.set_test_bypass(false);
        assert!(!prefs.telemetry().bypass_active);
        assert_eq!(prefs.telemetry().latency_ms, 30);
    }

    #[test]
    fn all_profiles_run_on_960_sample_48khz_frames_and_keep_hybrid_bounded() {
        let prefs = ProcessingPrefs::new();
        let mut processor = Processor::new();
        for mode in [
            Suppression::RnNoise2Light,
            Suppression::RnNoise2Balanced,
            Suppression::RnNoise2Aggressive,
            Suppression::KrispLight,
            Suppression::KrispBalanced,
            Suppression::KrispAggressive,
            Suppression::KrispStudio,
            Suppression::HybridAdaptive,
            Suppression::TotalIsolation,
        ] {
            prefs.set_suppression(mode);
            let mut frame: Frame = std::array::from_fn(|i| {
                0.25 * (std::f32::consts::TAU * 220.0 * i as f32 / 48_000.0).sin()
            });
            processor.capture(&mut frame, &prefs);
            assert!(
                frame.iter().all(|s| s.is_finite() && s.abs() <= 1.0),
                "{mode:?} emitted invalid sample"
            );
            assert_eq!(prefs.telemetry().latency_ms, mode.algo_latency_ms());
        }
        assert_eq!(
            DeepTuning::CALL.stage(-15.0),
            DeepStage::Both,
            "db09127 lower bound must run Both stages"
        );
        assert_eq!(
            DeepTuning::CALL.stage(35.0),
            DeepStage::Both,
            "db09127 upper bound must run Both stages"
        );
    }
    /// One long stall is not a slow processor; a processor that needs more than its time every frame is.
    #[test]
    fn the_network_is_given_up_only_where_it_cannot_keep_up() {
        let ms = Duration::from_millis;
        let mut behind = Behind::default();
        assert!(!behind.after(ms(5_000)));
        assert!((0..500).all(|_| !behind.after(ms(2))));
        assert!((0..500).all(|_| !behind.after(ms(15))));
        let given_up = (0..500).position(|_| behind.after(ms(30)));
        assert_eq!(given_up, Some(35), "after 0.7 s at half its speed");
        let prefs = ProcessingPrefs::new();
        prefs.set_suppression(Suppression::Dpdfnet);
        let mut processor = Processor::new();
        processor.too_slow = true;
        processor.capture_gated(&mut [0.0; 960], &prefs);
        assert!(processor.network.is_none());
        assert_eq!(
            processor.settings.unwrap().suppression,
            Suppression::Standard
        );
    }

    /// The network loads off the worker, silence going out until then, and turns steady noise down.
    #[test]
    fn the_network_loads_and_turns_noise_down() {
        let prefs = ProcessingPrefs::new();
        prefs.set_suppression(Suppression::Dpdfnet);
        prefs.set_echo_cancellation(false);
        let mut processor = Processor::new();
        let mut first = [0.1f32; 960];
        processor.capture(&mut first, &prefs);
        assert!(
            first.iter().all(|sample| sample.abs() < 0.05),
            "no raw microphone"
        );
        let mut processor = crate::speech_lab::ready_processor(&prefs);
        let mut seed = 7u32;
        let mut noise = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.05
        };
        let mut input = Vec::new();
        let mut output = Vec::new();
        for index in 0..150 {
            let mut frame: Frame = std::array::from_fn(|_| noise());
            let before = frame;
            processor.capture(&mut frame, &prefs);
            if index >= 50 {
                input.push(before);
                output.push(frame);
            }
        }
        let (before, after) = (energy(&input), energy(&output));
        assert!(after < before * 0.01, "noise left: {after} of {before}");
    }

    /// A gap in the microphone (each unmute) starts the network afresh, and the voice keeps its delay.
    #[test]
    fn the_network_keeps_its_delay_across_restarts() {
        let prefs = ProcessingPrefs::new();
        prefs.set_suppression(Suppression::Dpdfnet);
        prefs.set_echo_cancellation(false);
        prefs.set_automatic_gain_control(false);
        let mut processor = crate::speech_lab::ready_processor(&prefs);
        let mut seed = 3u32;
        let mut noise = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.15
        };
        // Half a second of a voiced sound (150 Hz and its harmonics, its loudness wavering) over a noise floor, the
        // processors restarted before each, as an unmute does.
        const FRAMES: usize = 25;
        let mut lags = Vec::new();
        for _ in 0..6 {
            processor.reset();
            let (mut input, mut output) = (Vec::new(), Vec::new());
            for index in 0..FRAMES {
                let mut frame = [0.0f32; 960];
                for (i, sample) in frame.iter_mut().enumerate() {
                    let t = (index * 960 + i) as f32 / 48_000.0;
                    let envelope = 0.15 * (1.0 + (2.0 * std::f32::consts::PI * 3.0 * t).sin());
                    *sample = noise()
                        + envelope
                            * (1..8)
                                .map(|h| {
                                    (2.0 * std::f32::consts::PI * 150.0 * h as f32 * t).sin()
                                        / h as f32
                                })
                                .sum::<f32>();
                }
                input.extend_from_slice(&frame);
                processor.capture(&mut frame, &prefs);
                output.extend_from_slice(&frame);
            }
            // The delay at which the output's loudness best follows the input's, in 10 ms steps up to 400 ms.
            let envelope = |signal: &[f32]| -> Vec<f32> {
                signal
                    .chunks(480)
                    .map(|block| block.iter().map(|s| s * s).sum::<f32>().sqrt())
                    .collect()
            };
            let (a, b) = (envelope(&input), envelope(&output));
            let mean = |x: &[f32]| x.iter().sum::<f32>() / x.len() as f32;
            let (ma, mb) = (mean(&a), mean(&b));
            let best = (0..40)
                .max_by(|&x, &y| {
                    let score = |lag: usize| -> f32 {
                        (0..a.len() - lag)
                            .map(|i| (a[i] - ma) * (b[i + lag] - mb))
                            .sum::<f32>()
                    };
                    score(x).total_cmp(&score(y))
                })
                .unwrap();
            lags.push(best * 10);
        }
        assert!(
            lags.iter().all(|ms| *ms <= 60),
            "the voice fell behind across restarts (ms after each restart): {lags:?}"
        );
    }

    #[test]
    fn advanced_voice_activity_loads_one_detector_on_every_profile() {
        let prefs = ProcessingPrefs::new();
        prefs.set_echo_cancellation(false);
        prefs.set_automatic_gain_control(false);
        let mut processor = Processor::new();
        for mode in Suppression::ALL {
            prefs.set_suppression(mode);
            processor.capture_gated(&mut [0.0; 960], &prefs);
            assert!(processor.network.is_some(), "{mode:?}");
            assert!(processor.settings.unwrap().detector, "{mode:?}");
        }
        processor.reset();
        assert!(processor.listened.is_empty());
        assert!(processor.speech.is_none());
    }

    /// The network runs while it takes the noise out or while the gate listens to it, and not otherwise.
    #[test]
    fn the_network_runs_only_while_something_uses_it() {
        let prefs = ProcessingPrefs::new();
        prefs.set_suppression(Suppression::Dpdfnet);
        let mut processor = Processor::new();
        let mut frame = [0.0f32; 960];
        processor.capture(&mut frame, &prefs);
        assert!(processor.network.is_some());
        prefs.set_suppression(Suppression::Standard);
        processor.capture(&mut frame, &prefs);
        assert!(processor.network.is_none(), "a recording has no gate");
        processor.capture_gated(&mut frame, &prefs);
        assert!(processor.network.is_some(), "Advanced Voice Activity");
        for turn_off in [
            ProcessingPrefs::set_push_to_talk as fn(&ProcessingPrefs, bool),
            |prefs, on| prefs.set_auto_threshold(!on),
            |prefs, on| prefs.set_advanced_voice_activity(!on),
        ] {
            turn_off(&prefs, true);
            processor.capture_gated(&mut frame, &prefs);
            assert!(processor.network.is_none());
            turn_off(&prefs, false);
            processor.capture_gated(&mut frame, &prefs);
            assert!(processor.network.is_some());
        }
    }

    #[test]
    fn set_tx_voice_fx_recipe_keeps_custom_fx_active_when_legacy_is_off() {
        let prefs = ProcessingPrefs::new();
        let compiled = crate::voice_fx::CompiledVoiceFx::from_preset(
            crate::voice_fx::VoiceFxPreset::DeepDemon,
        );
        assert!(!compiled.bypass);
        prefs.set_tx_voice_fx_recipe(&compiled, crate::voice_fx::VoiceFxPreset::Off);
        assert_eq!(prefs.voice_fx(), crate::voice_fx::VoiceFxPreset::Off);

        let mut last_gen = u64::MAX;
        let mut cache = crate::voice_fx::CompiledVoiceFx::bypass();
        prefs.load_tx_voice_fx(&mut last_gen, &mut cache);
        assert!(
            !cache.bypass,
            "custom/online compiled FX must NOT be overwritten by legacy Off!"
        );

        prefs.set_voice_fx_monitor_gain(f32::NAN);
        assert_eq!(prefs.voice_fx_monitor_gain(), 1.0);
        prefs.set_voice_fx_monitor_gain(9.0);
        assert_eq!(prefs.voice_fx_monitor_gain(), 2.0);
        prefs.set_voice_fx_monitor_gain(-1.0);
        assert_eq!(prefs.voice_fx_monitor_gain(), 0.0);

        prefs.set_voice_fx_meter(1.7, true);
        assert_eq!(prefs.voice_fx_meter(), (1.0, true));
        prefs.set_voice_fx_meter(f32::NAN, false);
        assert_eq!(prefs.voice_fx_meter(), (0.0, false));
    }
}
