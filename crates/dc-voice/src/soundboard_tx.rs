//! Multi-layer, session-scoped soundboard TX mixer, ear-only local preview, and audio decode/encode helpers.
use crate::{
    Controls,
    capture::Captured,
    sound::{self, Handle},
};
use std::{
    collections::VecDeque,
    io::Cursor,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
};

/// Canonical internal sample rate for soundboard mixing and Opus transport.
pub(crate) const SAMPLE_RATE: u32 = 48_000;
/// Maximum number of concurrent non-fading soundboard layers mixed onto outgoing voice audio.
pub(crate) const MAX_LAYERS: usize = 4;
/// 5 ms smooth de-click fade-out ramp at 48 kHz.
pub(crate) const DECLICK_SAMPLES: usize = 240;
/// 20 ms mono Opus frame size at 48 kHz.
const OPUS_FRAME_SAMPLES: usize = 960;
/// Maximum Opus packet size in bytes.
const MAX_OPUS_PACKET: usize = 1275;
/// Maximum segments per Ogg page.
const MAX_OGG_SEGMENTS: usize = 255;
/// Maximum decoded clip duration in seconds (15 minutes at 48 kHz = 43.2M mono samples),
/// guarding against unbounded memory growth while supporting long clips seamlessly.
pub const MAX_DECODE_SECONDS: usize = 900;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SoundboardMixMode {
    #[default]
    Replace,
    Overlap,
}

#[derive(Clone, Debug)]
pub struct SoundboardPlaySpec {
    pub sound_id: String,
    pub name: String,
    pub trim_start_ms: u32,
    pub trim_end_ms: Option<u32>,
    pub fade_in_ms: u16,
    pub fade_out_ms: u16,
    pub gain: f32,
    pub loop_enabled: bool,
    pub mix_mode: SoundboardMixMode,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ActiveSoundInfo {
    pub sound_id: String,
    pub name: String,
    pub progress: f32,
    pub looping: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SoundboardTelemetry {
    pub active: Vec<ActiveSoundInfo>,
}

impl SoundboardTelemetry {
    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }
}

/// Handle for an ear-only local preview played strictly on `sound::Output::Voice`.
pub struct LocalPreviewHandle {
    sound_id: String,
    name: String,
    handle: Handle,
    progress_bits: Arc<AtomicU32>,
    active: Arc<AtomicBool>,
}

impl LocalPreviewHandle {
    pub fn sound_id(&self) -> &str {
        &self.sound_id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn progress(&self) -> f32 {
        f32::from_bits(self.progress_bits.load(Ordering::Acquire)).clamp(0.0, 1.0)
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
            && !self.handle.is_finished()
            && !self.handle.is_stopped()
    }

    pub fn stop(&self) {
        self.handle.stop();
        self.active.store(false, Ordering::Release);
    }
}

pub(crate) enum BoardCmd {
    Play {
        pcm: Arc<[f32]>,
        spec: SoundboardPlaySpec,
        cancel: Handle,
    },
    StopImmediate,
    StopSmooth,
    StopId(String),
}

/// Thread-safe command queue, immediate-stop generation counter, and telemetry snapshot shared between
/// `Controls` and the voice session's `SoundboardTx` mixer.
pub(crate) struct BoardChannel {
    queue: Mutex<VecDeque<BoardCmd>>,
    stop_gen: AtomicU64,
    tx_ready: AtomicBool,
    telemetry: Mutex<SoundboardTelemetry>,
}

impl Default for BoardChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl BoardChannel {
    pub(crate) fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::with_capacity(MAX_LAYERS * 2)),
            stop_gen: AtomicU64::new(0),
            tx_ready: AtomicBool::new(false),
            telemetry: Mutex::new(SoundboardTelemetry {
                active: Vec::with_capacity(MAX_LAYERS),
            }),
        }
    }

    pub(crate) fn set_tx_ready(&self, ready: bool) {
        self.tx_ready.store(ready, Ordering::Release);
    }

    pub(crate) fn tx_ready(&self) -> bool {
        self.tx_ready.load(Ordering::Acquire)
    }

    pub(crate) fn push(&self, cmd: BoardCmd) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.push_back(cmd);
    }

    pub(crate) fn drain_into(&self, out: &mut VecDeque<BoardCmd>) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        debug_assert!(out.is_empty());
        std::mem::swap(out, &mut *q);
    }

    pub(crate) fn bump_stop_gen(&self) {
        self.stop_gen.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn stop_gen(&self) -> u64 {
        self.stop_gen.load(Ordering::Acquire)
    }

    pub(crate) fn clear_telemetry(&self) {
        self.telemetry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .clear();
    }

    pub(crate) fn telemetry(&self) -> SoundboardTelemetry {
        self.telemetry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Controls {
    /// Immediately clears all active soundboard layers and bumps `stop_gen` so in-flight frames
    /// queued before an awaited op-5 speaking transition are dropped.
    pub fn stop_soundboard(&self) {
        self.board.bump_stop_gen();
        self.board.push(BoardCmd::StopImmediate);
    }

    /// Triggers a smooth 5 ms (240-sample at 48 kHz) de-click fade-out ramp on all active layers.
    pub fn stop_soundboard_smooth(&self) {
        self.board.push(BoardCmd::StopSmooth);
    }

    /// Smoothly fades out (5 ms) any active or looping layer matching `sound_id`.
    pub fn stop_soundboard_id(&self, sound_id: &str) {
        self.board.push(BoardCmd::StopId(sound_id.to_string()));
    }

    /// Backward-compatible single replace clip entry point.
    pub fn send_soundboard(&self, decoded: &sound::Decoded, gain: f32, cancel: Handle) {
        self.send_soundboard_named(decoded, gain, String::new(), String::new(), cancel);
    }

    /// Single replace clip entry point that populates real `sound_id` and `name` telemetry.
    pub fn send_soundboard_named(
        &self,
        decoded: &sound::Decoded,
        gain: f32,
        sound_id: String,
        name: String,
        cancel: Handle,
    ) {
        if !gain.is_finite() || gain <= 0. || decoded.rate == 0 {
            return;
        }
        let pcm = sound::render(decoded, SAMPLE_RATE, 1, gain.min(1.));
        if pcm.is_empty() {
            return;
        }
        let spec = SoundboardPlaySpec {
            sound_id,
            name,
            trim_start_ms: 0,
            trim_end_ms: None,
            fade_in_ms: 0,
            fade_out_ms: 0,
            gain: 1.0, // Already applied by sound::render.
            loop_enabled: false,
            mix_mode: SoundboardMixMode::Replace,
        };
        let state = self.state.borrow();
        if !state.self_mute && !state.self_deaf && !state.disconnect && !cancel.is_stopped() {
            self.board.push(BoardCmd::Play {
                pcm: pcm.into(),
                spec,
                cancel,
            });
        }
    }

    /// True when the voice transport mixer is ready to accept outgoing soundboard PCM without blocking.
    pub fn soundboard_tx_ready(&self) -> bool {
        let state = self.state.borrow();
        self.board.tx_ready() && !state.self_mute && !state.self_deaf && !state.disconnect
    }

    /// Enqueues pre-decoded 48 kHz mono PCM onto the multi-layer TX mixer and returns `true`
    /// only if the mixer is ready and accepted the clip without blocking.
    #[must_use]
    pub fn try_send_soundboard_pcm(
        &self,
        pcm_48k_mono: Arc<[f32]>,
        spec: SoundboardPlaySpec,
        cancel: Handle,
    ) -> bool {
        if !spec.gain.is_finite()
            || spec.gain <= 0.0
            || pcm_48k_mono.is_empty()
            || cancel.is_stopped()
            || !self.soundboard_tx_ready()
        {
            return false;
        }
        let (start_idx, end_idx) =
            trim_bounds(pcm_48k_mono.len(), spec.trim_start_ms, spec.trim_end_ms);
        if end_idx <= start_idx {
            return false;
        }
        self.board.push(BoardCmd::Play {
            pcm: pcm_48k_mono,
            spec,
            cancel,
        });
        true
    }

    /// Enqueues pre-decoded 48 kHz mono PCM onto the multi-layer TX mixer.
    pub fn send_soundboard_pcm(
        &self,
        pcm_48k_mono: Arc<[f32]>,
        spec: SoundboardPlaySpec,
        cancel: Handle,
    ) {
        if !spec.gain.is_finite() || spec.gain <= 0.0 || pcm_48k_mono.is_empty() {
            return;
        }
        let state = self.state.borrow();
        if !state.self_mute && !state.self_deaf && !state.disconnect && !cancel.is_stopped() {
            self.board.push(BoardCmd::Play {
                pcm: pcm_48k_mono,
                spec,
                cancel,
            });
        }
    }

    /// Returns a snapshot of currently active (non-fading) soundboard layers on the TX mixer.
    pub fn soundboard_telemetry(&self) -> SoundboardTelemetry {
        self.board.telemetry()
    }
}

#[inline]
fn raised_cosine(t: f32) -> f32 {
    0.5 * (1.0 - (std::f32::consts::PI * t.clamp(0.0, 1.0)).cos())
}

#[inline]
fn ms_to_samples(ms: u32) -> usize {
    ((u64::from(ms) * u64::from(SAMPLE_RATE)) / 1000) as usize
}

fn trim_bounds(pcm_len: usize, trim_start_ms: u32, trim_end_ms: Option<u32>) -> (usize, usize) {
    if pcm_len == 0 {
        return (0, 0);
    }
    let start_idx = ms_to_samples(trim_start_ms).min(pcm_len);
    let end_idx = match trim_end_ms {
        Some(ms) => ms_to_samples(ms).clamp(start_idx, pcm_len),
        None => pcm_len,
    };
    (start_idx, end_idx)
}

struct ActiveLayer {
    sound_id: String,
    name: String,
    pcm: Arc<[f32]>,
    cancel: Handle,
    start_idx: usize,
    end_idx: usize,
    cursor: usize,
    fade_in_samples: usize,
    fade_out_samples: usize,
    gain: f32,
    loop_enabled: bool,
    mix_mode: SoundboardMixMode,
    /// `(remaining, total)` samples for the 5 ms de-click fade-out ramp when stopping or replacing.
    fade_stop: Option<(usize, usize)>,
}

impl ActiveLayer {
    fn new(pcm: Arc<[f32]>, spec: SoundboardPlaySpec, cancel: Handle) -> Option<Self> {
        let (start_idx, end_idx) = trim_bounds(pcm.len(), spec.trim_start_ms, spec.trim_end_ms);
        if end_idx <= start_idx || !spec.gain.is_finite() {
            return None;
        }
        let gain = spec.gain.clamp(0.0, 2.0);
        if gain <= 0.0 {
            return None;
        }
        Some(Self {
            sound_id: spec.sound_id,
            name: spec.name,
            pcm,
            cancel,
            start_idx,
            end_idx,
            cursor: 0,
            fade_in_samples: ms_to_samples(u32::from(spec.fade_in_ms)),
            fade_out_samples: ms_to_samples(u32::from(spec.fade_out_ms)),
            gain,
            loop_enabled: spec.loop_enabled,
            mix_mode: spec.mix_mode,
            fade_stop: None,
        })
    }

    fn start_fade_stop(&mut self) {
        if self.fade_stop.is_none() {
            self.fade_stop = Some((DECLICK_SAMPLES, DECLICK_SAMPLES));
        }
    }

    fn is_done(&self) -> bool {
        if self.cancel.is_stopped() {
            return true;
        }
        if matches!(self.fade_stop, Some((0, _))) {
            return true;
        }
        let len = self.end_idx.saturating_sub(self.start_idx);
        len == 0 || self.cursor >= len
    }

    fn next_sample(&mut self) -> Option<f32> {
        if self.is_done() {
            return None;
        }
        let len = self.end_idx.saturating_sub(self.start_idx);
        let stop_env = if let Some((rem, total)) = self.fade_stop.as_mut() {
            if *rem == 0 {
                return None;
            }
            *rem -= 1;
            raised_cosine(*rem as f32 / (*total).max(1) as f32)
        } else {
            1.0
        };
        let raw = self.pcm[self.start_idx + self.cursor];
        let sample = if raw.is_finite() { raw } else { 0.0 };
        let fade_in = if self.fade_in_samples > 0 && self.cursor < self.fade_in_samples {
            raised_cosine(self.cursor as f32 / self.fade_in_samples as f32)
        } else {
            1.0
        };
        let rem_end = len.saturating_sub(self.cursor);
        let fade_out = if self.fade_out_samples > 0 && rem_end <= self.fade_out_samples {
            raised_cosine((rem_end - 1) as f32 / self.fade_out_samples as f32)
        } else {
            1.0
        };
        self.cursor += 1;
        if self.cursor >= len && self.loop_enabled && self.fade_stop.is_none() {
            self.cursor = 0;
        }
        Some(sample * self.gain * fade_in * fade_out * stop_env)
    }
}

pub(crate) struct SoundboardTx {
    layers: Vec<ActiveLayer>,
    cmds: VecDeque<BoardCmd>,
    mic_duck: crate::ducking::DuckEnv,
    fx_scratch: crate::Frame,
}

impl Default for SoundboardTx {
    fn default() -> Self {
        Self {
            layers: Vec::with_capacity(MAX_LAYERS * 2 + 1),
            cmds: VecDeque::with_capacity(MAX_LAYERS * 2),
            mic_duck: crate::ducking::DuckEnv::new(),
            fx_scratch: [0.0; OPUS_FRAME_SAMPLES],
        }
    }
}

impl SoundboardTx {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn update(&mut self, board: &BoardChannel, allowed: bool) {
        self.update_session(board, allowed, !allowed);
    }

    /// Updates mixer state for a voice session tick.
    ///
    /// When `hard_flush || !can_mix`, all queued commands are drained and discarded (stopping
    /// their cancel handles), all active layers are flushed, and telemetry is cleared so no
    /// un-drainable silent layers ever remain in `self.layers`.
    pub fn update_session(&mut self, board: &BoardChannel, can_mix: bool, hard_flush: bool) {
        board.set_tx_ready(can_mix && !hard_flush);
        self.cmds.clear();
        board.drain_into(&mut self.cmds);
        if hard_flush || !can_mix {
            for cmd in self.cmds.drain(..) {
                if let BoardCmd::Play { cancel, .. } = cmd {
                    cancel.stop();
                }
            }
            self.flush();
            board.clear_telemetry();
            return;
        }
        let mut cmds = std::mem::take(&mut self.cmds);
        for cmd in cmds.drain(..) {
            match cmd {
                BoardCmd::StopImmediate => {
                    self.flush();
                }
                BoardCmd::StopSmooth => {
                    for layer in &mut self.layers {
                        layer.start_fade_stop();
                    }
                }
                BoardCmd::StopId(id) => {
                    for layer in &mut self.layers {
                        if layer.sound_id == id {
                            layer.start_fade_stop();
                        }
                    }
                }
                BoardCmd::Play { pcm, spec, cancel } => {
                    if cancel.is_stopped() || !spec.gain.is_finite() || spec.gain <= 0.0 {
                        cancel.stop();
                        continue;
                    }
                    let Some(layer) = ActiveLayer::new(pcm, spec, cancel) else {
                        continue;
                    };
                    match layer.mix_mode {
                        SoundboardMixMode::Replace => {
                            for existing in &mut self.layers {
                                existing.start_fade_stop();
                            }
                        }
                        SoundboardMixMode::Overlap => {
                            // Never stack duplicate instances of the same sound_id.
                            for existing in &mut self.layers {
                                if existing.fade_stop.is_none()
                                    && !existing.is_done()
                                    && existing.sound_id == layer.sound_id
                                {
                                    existing.start_fade_stop();
                                }
                            }
                            let non_fading = self
                                .layers
                                .iter()
                                .filter(|l| l.fade_stop.is_none() && !l.is_done())
                                .count();
                            if non_fading >= MAX_LAYERS
                                && let Some(oldest) = self
                                    .layers
                                    .iter_mut()
                                    .find(|l| l.fade_stop.is_none() && !l.is_done())
                            {
                                oldest.start_fade_stop();
                            }
                        }
                    }
                    self.layers.push(layer);
                    // Prevent rapid-fire Replace/Overlap calls from accumulating excessive fading tails.
                    while self.layers.len() > MAX_LAYERS * 2 {
                        if let Some(pos) = self.layers.iter().position(|l| l.fade_stop.is_some()) {
                            self.layers.remove(pos);
                        } else {
                            break;
                        }
                    }
                }
            }
        }
        self.cmds = cmds;
        self.layers.retain(|l| !l.is_done());
        crate::audio::prefs()
            .ducking
            .set_soundboard_tx_active(!self.layers.is_empty());
        self.publish_telemetry(board);
    }

    pub fn queued(&self) -> bool {
        self.layers.iter().any(|l| !l.is_done())
    }

    /// Immediately clear all queued/active soundboard layers.
    pub fn flush(&mut self) {
        for layer in self.layers.drain(..) {
            layer.cancel.stop();
        }
        self.mic_duck.reset();
        crate::audio::prefs()
            .ducking
            .set_soundboard_tx_active(false);
    }

    /// Reuse the snapshot across frames. The mixer already enforces a single
    /// non-fading instance per ID. Skip a busy UI reader for one tick.
    pub fn publish_telemetry(&self, board: &BoardChannel) {
        let mut snapshot = match board.telemetry.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(err)) => err.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        let mut count = 0;
        for layer in self
            .layers
            .iter()
            .filter(|l| !l.is_done() && l.fade_stop.is_none())
        {
            let len = layer.end_idx.saturating_sub(layer.start_idx).max(1);
            if snapshot.active.len() == count {
                snapshot.active.push(ActiveSoundInfo::default());
            }
            let info = &mut snapshot.active[count];
            if info.sound_id != layer.sound_id {
                info.sound_id.clone_from(&layer.sound_id);
            }
            if info.name != layer.name {
                info.name.clone_from(&layer.name);
            }
            info.progress = (layer.cursor as f32 / len as f32).clamp(0.0, 1.0);
            info.looping = layer.loop_enabled;
            count += 1;
        }
        snapshot.active.truncate(count);
    }

    pub fn mix(&mut self, captured: &mut Captured) {
        self.layers.retain(|l| !l.is_done());
        if self.layers.is_empty() {
            self.mic_duck.reset();
            crate::audio::prefs()
                .ducking
                .set_soundboard_tx_active(false);
            return;
        }
        // Never open the microphone as a side effect of playing a sound, even on the last partial frame.
        let mic_open = captured.open;
        if !mic_open {
            captured.frame.fill(0.);
        }
        let mut produced_len = 0usize;
        for dst in self.fx_scratch.iter_mut() {
            let mut fx_sum = 0.0f32;
            let mut produced = false;
            for layer in &mut self.layers {
                if let Some(fx) = layer.next_sample() {
                    fx_sum += fx;
                    produced = true;
                }
            }
            if !produced {
                break;
            }
            *dst = fx_sum;
            produced_len += 1;
        }
        if produced_len > 0 {
            let duck_prefs = &crate::audio::prefs().ducking;
            if duck_prefs.duck_sb_on_mic_enabled() || self.mic_duck.current() < 0.9999 {
                let mic_rms = if mic_open {
                    crate::ducking::slice_rms(&captured.frame)
                } else {
                    0.0
                };
                let target = duck_prefs.soundboard_tx_target_gain(mic_open, mic_rms);
                let attack_ms = duck_prefs.attack_ms();
                let release_ms = duck_prefs.release_ms();
                self.mic_duck.apply_slice(
                    &mut self.fx_scratch[..produced_len],
                    target,
                    SAMPLE_RATE,
                    attack_ms,
                    release_ms,
                );
            }
            // Contiguous auto-vectorizable mix loop over the produced slice.
            for (dst, &fx) in captured.frame[..produced_len]
                .iter_mut()
                .zip(self.fx_scratch[..produced_len].iter())
            {
                *dst = mix_sample(*dst, fx);
            }
            captured.open = true;
        }
        self.layers.retain(|l| !l.is_done());
        crate::audio::prefs()
            .ducking
            .set_soundboard_tx_active(!self.layers.is_empty());
    }
}

/// Smooth soft-knee limiter keeping combined voice + soundboard peaks strictly bounded within `[-1.0, 1.0]`.
#[inline]
pub(crate) fn soft_limit(x: f32) -> f32 {
    if !x.is_finite() {
        0.0
    } else if x.abs() <= 0.9 {
        x
    } else {
        // C1-continuous rational soft knee (slope 1.0 at |x| = 0.9, asymptotically approaches ±1.0).
        let excess = (x.abs() - 0.9) * 10.0;
        x.signum() * (0.9 + 0.1 * excess / (1.0 + excess))
    }
}

/// Mix a single voice sample and soundboard FX sample through the soft-knee limiter.
#[inline]
pub(crate) fn mix_sample(voice: f32, fx: f32) -> f32 {
    soft_limit(voice + fx)
}

/// Renders a trimmed, faded, gain-adjusted copy of 48 kHz mono PCM using raised-cosine fades
/// and sanitized finite output values.
pub fn render_trimmed_pcm(pcm_48k_mono: &[f32], spec: &SoundboardPlaySpec) -> Vec<f32> {
    let (start_idx, end_idx) =
        trim_bounds(pcm_48k_mono.len(), spec.trim_start_ms, spec.trim_end_ms);
    let len = end_idx.saturating_sub(start_idx);
    if len == 0 {
        return Vec::new();
    }
    let gain = if spec.gain.is_finite() {
        spec.gain.clamp(0.0, 2.0)
    } else {
        0.0
    };
    if gain <= 0.0 {
        return vec![0.0; len];
    }
    let fade_in_samples = ms_to_samples(u32::from(spec.fade_in_ms));
    let fade_out_samples = ms_to_samples(u32::from(spec.fade_out_ms));
    let mut out = Vec::with_capacity(len);
    for (cursor, &raw) in pcm_48k_mono[start_idx..end_idx].iter().enumerate() {
        let sample = if raw.is_finite() { raw } else { 0.0 };
        let fade_in = if fade_in_samples > 0 && cursor < fade_in_samples {
            raised_cosine(cursor as f32 / fade_in_samples as f32)
        } else {
            1.0
        };
        let rem_end = len.saturating_sub(cursor);
        let fade_out = if fade_out_samples > 0 && rem_end <= fade_out_samples {
            raised_cosine((rem_end - 1) as f32 / fade_out_samples as f32)
        } else {
            1.0
        };
        out.push(soft_limit(sample * gain * fade_in * fade_out));
    }
    out
}

/// Plays an ear-only local preview strictly through `sound::Output::Voice`.
/// Never interacts with `Controls` or `SoundboardTx`.
pub fn play_local_preview(
    pcm_48k_mono: Arc<[f32]>,
    spec: SoundboardPlaySpec,
    volume: f32,
) -> LocalPreviewHandle {
    let sound_id = spec.sound_id.clone();
    let name = spec.name.clone();
    let looping = spec.loop_enabled;
    let rendered = render_trimmed_pcm(&pcm_48k_mono, &spec);
    let handle = Handle::new();
    let progress_bits = Arc::new(AtomicU32::new(0.0_f32.to_bits()));
    let active = Arc::new(AtomicBool::new(!rendered.is_empty()));
    let vol = if volume.is_finite() {
        volume.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if rendered.is_empty() || vol <= 0.0 {
        active.store(false, Ordering::Release);
        handle.stop();
        return LocalPreviewHandle {
            sound_id,
            name,
            handle,
            progress_bits,
            active,
        };
    }
    let duration_secs = (rendered.len() as f64 / f64::from(SAMPLE_RATE)).max(0.001);
    let decoded = Arc::new(sound::Decoded {
        rate: SAMPLE_RATE,
        channels: 1,
        samples: rendered,
    });
    if looping {
        sound::play_looped(decoded, vol, sound::Output::Voice, &handle);
    } else {
        sound::play(decoded, vol, sound::Output::Voice, &handle);
    }
    let tracker_handle = handle.clone();
    let tracker_progress = Arc::clone(&progress_bits);
    let tracker_active = Arc::clone(&active);
    static LOCAL_PREVIEWS_ACTIVE: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);
    struct LocalPreviewDuckGuard;
    impl Drop for LocalPreviewDuckGuard {
        fn drop(&mut self) {
            let prev = LOCAL_PREVIEWS_ACTIVE.fetch_sub(1, Ordering::AcqRel);
            if prev <= 1 {
                crate::audio::prefs()
                    .ducking
                    .set_soundboard_local_active(false);
            }
        }
    }
    LOCAL_PREVIEWS_ACTIVE.fetch_add(1, Ordering::AcqRel);
    crate::audio::prefs()
        .ducking
        .set_soundboard_local_active(true);
    let spawned = std::thread::Builder::new()
        .name("dc-voice-sb-preview".into())
        .spawn(move || {
            let _duck_guard = LocalPreviewDuckGuard;
            let started = std::time::Instant::now();
            while !tracker_handle.is_stopped() && !tracker_handle.is_finished() {
                let elapsed = started.elapsed().as_secs_f64();
                let p = if looping {
                    (elapsed / duration_secs).fract() as f32
                } else {
                    (elapsed / duration_secs).min(1.0) as f32
                };
                tracker_progress.store(p.clamp(0.0, 1.0).to_bits(), Ordering::Release);
                if !looping && elapsed >= duration_secs {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            if !looping && !tracker_handle.is_stopped() {
                tracker_progress.store(1.0_f32.to_bits(), Ordering::Release);
            }
            tracker_active.store(false, Ordering::Release);
        });
    if spawned.is_err() {
        let prev = LOCAL_PREVIEWS_ACTIVE.fetch_sub(1, Ordering::AcqRel);
        if prev <= 1 {
            crate::audio::prefs()
                .ducking
                .set_soundboard_local_active(false);
        }
    }
    LocalPreviewHandle {
        sound_id,
        name,
        handle,
        progress_bits,
        active,
    }
}

/// Decodes `.mp3`, `.wav`, `.ogg`, `.opus`, `.flac`, `.m4a`, `.aac`, or `.webm` audio (capped at
/// [`MAX_DECODE_SECONDS`] as an OOM guard), mixes down to mono, and linearly resamples to 48 kHz.
pub fn decode_audio_to_48k_mono(
    bytes: &[u8],
    ext_hint: Option<&str>,
) -> Result<Vec<f32>, &'static str> {
    use symphonia::core::{
        audio::SampleBuffer,
        codecs::{CODEC_TYPE_NULL, CODEC_TYPE_OPUS, DecoderOptions},
        errors::Error as DecodeError,
        formats::FormatOptions,
        io::MediaSourceStream,
        meta::MetadataOptions,
        probe::Hint,
    };

    if bytes.is_empty() {
        return Err("The audio file is empty");
    }

    let mut hint = Hint::new();
    if let Some(ext) = ext_hint {
        let trimmed = ext.trim().trim_start_matches('.');
        if !trimmed.is_empty() {
            hint.with_extension(trimmed);
        }
    }

    let owned = bytes.to_vec();
    let source = MediaSourceStream::new(Box::new(Cursor::new(owned)), Default::default());
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            source,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|_| "Not a supported audio file")?;
    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or("The file has no audio track")?;
    let track_id = track.id;

    if track.codec_params.codec == CODEC_TYPE_OPUS {
        let channel_count = track
            .codec_params
            .channels
            .map(|c| c.count())
            .filter(|&c| c == 1 || c == 2)
            .unwrap_or(2);
        let layout = if channel_count == 1 {
            opus2::Channels::Mono
        } else {
            opus2::Channels::Stereo
        };
        let pre_skip = track.codec_params.delay.unwrap_or(0) as usize;
        let max_output_samples = MAX_DECODE_SECONDS.saturating_mul(SAMPLE_RATE as usize);
        let max_raw_samples = max_output_samples.saturating_add(pre_skip);
        let mut decoder = opus2::Decoder::new(SAMPLE_RATE, layout)
            .map_err(|_| "The Opus decoder is unavailable")?;
        let mut frame = vec![0f32; 5760 * channel_count];
        let mut mono = Vec::new();
        loop {
            if mono.len() >= max_raw_samples {
                break;
            }
            let packet = match format.next_packet() {
                Ok(packet) => packet,
                Err(DecodeError::IoError(_)) | Err(DecodeError::ResetRequired) => break,
                Err(_) => return Err("The audio file is damaged"),
            };
            if packet.track_id() != track_id {
                continue;
            }
            if let Ok(count) = decoder.decode_float(&packet.data, &mut frame, false) {
                if channel_count == 1 {
                    mono.extend(frame[..count].iter().map(|&s| {
                        if s.is_finite() {
                            s.clamp(-1.0, 1.0)
                        } else {
                            0.0
                        }
                    }));
                } else {
                    for pair in frame[..count * 2].chunks_exact(2) {
                        let s = (pair[0] + pair[1]) * 0.5;
                        mono.push(if s.is_finite() {
                            s.clamp(-1.0, 1.0)
                        } else {
                            0.0
                        });
                    }
                }
            }
        }
        if pre_skip > 0 && pre_skip < mono.len() {
            mono.drain(..pre_skip);
        }
        mono.truncate(max_output_samples);
        if mono.is_empty() {
            return Err("The audio file holds no audio");
        }
        return Ok(mono);
    }

    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|_| "The audio codec is unavailable")?;
    let max_output_samples = MAX_DECODE_SECONDS.saturating_mul(SAMPLE_RATE as usize);
    let mut rate = 0u32;
    let mut max_source_samples: Option<usize> = None;
    let mut interleaved_mono = Vec::new();
    loop {
        if let Some(limit) = max_source_samples
            && interleaved_mono.len() >= limit
        {
            break;
        }
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(DecodeError::IoError(_)) | Err(DecodeError::ResetRequired) => break,
            Err(_) => return Err("The audio file is damaged"),
        };
        if packet.track_id() != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(buffer) => {
                let spec = *buffer.spec();
                let mut converted = SampleBuffer::<f32>::new(buffer.capacity() as u64, spec);
                converted.copy_interleaved_ref(buffer);
                rate = spec.rate;
                if rate > 0 {
                    max_source_samples = Some(MAX_DECODE_SECONDS.saturating_mul(rate as usize));
                }
                let channels = spec.channels.count().max(1);
                for frame in converted.samples().chunks_exact(channels) {
                    if let Some(limit) = max_source_samples
                        && interleaved_mono.len() >= limit
                    {
                        break;
                    }
                    let sum: f32 = frame.iter().copied().sum();
                    let avg = sum / channels as f32;
                    interleaved_mono.push(if avg.is_finite() {
                        avg.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    });
                }
            }
            Err(DecodeError::DecodeError(_)) => continue,
            Err(_) => return Err("The audio file is damaged"),
        }
    }
    if rate == 0 || interleaved_mono.is_empty() {
        return Err("The audio file holds no audio");
    }
    if rate == SAMPLE_RATE {
        interleaved_mono.truncate(max_output_samples);
        return Ok(interleaved_mono);
    }
    let step = f64::from(rate) / f64::from(SAMPLE_RATE);
    let out_len = ((interleaved_mono.len() as f64 / step).floor() as usize).min(max_output_samples);
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * step;
        let first = (pos.floor() as usize).min(interleaved_mono.len() - 1);
        let second = (first + 1).min(interleaved_mono.len() - 1);
        let frac = (pos - first as f64) as f32;
        let (a, b) = (interleaved_mono[first], interleaved_mono[second]);
        let s = a + (b - a) * frac;
        out.push(if s.is_finite() {
            s.clamp(-1.0, 1.0)
        } else {
            0.0
        });
    }
    Ok(out)
}

/// Ogg page CRC-32 (polynomial `0x04C1_1DB7`, no reflection, zero init/xor).
fn ogg_crc(bytes: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut table = [0u32; 256];
        for (index, slot) in table.iter_mut().enumerate() {
            let mut value = (index as u32) << 24;
            for _ in 0..8 {
                value = if value & 0x8000_0000 != 0 {
                    (value << 1) ^ 0x04C1_1DB7
                } else {
                    value << 1
                };
            }
            *slot = value;
        }
        table
    });
    let mut value = 0u32;
    for byte in bytes {
        value = (value << 8) ^ table[((value >> 24) as u8 ^ byte) as usize];
    }
    value
}

fn ogg_page(kind: u8, granule: i64, serial: u32, sequence: u32, packets: &[&[u8]]) -> Vec<u8> {
    let mut lacing = Vec::new();
    for packet in packets {
        let mut left = packet.len();
        while left >= 255 {
            lacing.push(255u8);
            left -= 255;
        }
        lacing.push(left as u8);
    }
    let mut out =
        Vec::with_capacity(27 + lacing.len() + packets.iter().map(|p| p.len()).sum::<usize>());
    out.extend_from_slice(b"OggS");
    out.push(0);
    out.push(kind);
    out.extend_from_slice(&granule.to_le_bytes());
    out.extend_from_slice(&serial.to_le_bytes());
    out.extend_from_slice(&sequence.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.push(lacing.len() as u8);
    out.extend_from_slice(&lacing);
    for packet in packets {
        out.extend_from_slice(packet);
    }
    let sum = ogg_crc(&out);
    out[22..26].copy_from_slice(&sum.to_le_bytes());
    out
}

fn opus_head(channels: u8, pre_skip: u16) -> Vec<u8> {
    let mut out = Vec::from(*b"OpusHead");
    out.push(1);
    out.push(channels);
    out.extend_from_slice(&pre_skip.to_le_bytes());
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&0i16.to_le_bytes());
    out.push(0);
    out
}

fn opus_tags() -> Vec<u8> {
    let vendor = b"gravecord";
    let mut out = Vec::from(*b"OpusTags");
    out.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    out.extend_from_slice(vendor);
    out.extend_from_slice(&0u32.to_le_bytes());
    out
}

/// Encodes 48 kHz mono `f32` PCM into a valid RFC 7845 Ogg Opus stream.
/// Bitrate is clamped to `24_000..=192_000` bps.
pub fn encode_ogg_opus_48k_mono(
    pcm_48k_mono: &[f32],
    bitrate_bps: i32,
) -> Result<Vec<u8>, &'static str> {
    let mut encoder = opus2::Encoder::new(
        SAMPLE_RATE,
        opus2::Channels::Mono,
        opus2::Application::Audio,
    )
    .map_err(|_| "The Opus encoder is unavailable")?;
    encoder
        .set_bitrate(opus2::Bitrate::Bits(bitrate_bps.clamp(24_000, 192_000)))
        .map_err(|_| "The Opus encoder refused its bit rate")?;
    let pre_skip = encoder
        .get_lookahead()
        .ok()
        .and_then(|lookahead| u16::try_from(lookahead).ok())
        .unwrap_or(312);

    let total_samples = pcm_48k_mono.len() as u64;
    let mut packets: Vec<Vec<u8>> = Vec::new();
    let mut frame = vec![0.0f32; OPUS_FRAME_SAMPLES];
    let mut offset = 0usize;
    while offset < pcm_48k_mono.len() {
        let take = (pcm_48k_mono.len() - offset).min(OPUS_FRAME_SAMPLES);
        for (dst, &src) in frame[..take]
            .iter_mut()
            .zip(&pcm_48k_mono[offset..offset + take])
        {
            *dst = if src.is_finite() {
                src.clamp(-1.0, 1.0)
            } else {
                0.0
            };
        }
        frame[take..].fill(0.0);
        let mut packet = vec![0u8; MAX_OPUS_PACKET];
        let len = encoder
            .encode_float(&frame, &mut packet)
            .map_err(|_| "Opus encoding failed")?;
        packet.truncate(len);
        packets.push(packet);
        offset += take;
    }

    // Pad trailing silence until decoder output covers pre-skip plus every input sample.
    let needed = i64::from(pre_skip) + total_samples as i64;
    frame.fill(0.0);
    while total_samples > 0 && ((packets.len() * OPUS_FRAME_SAMPLES) as i64) < needed {
        let mut packet = vec![0u8; MAX_OPUS_PACKET];
        match encoder.encode_float(&frame, &mut packet) {
            Ok(len) => {
                packet.truncate(len);
                packets.push(packet);
            }
            Err(_) => break,
        }
    }

    let serial = 0x6772_6163u32; // "grac"
    let mut file = Vec::new();
    file.extend(ogg_page(2, 0, serial, 0, &[&opus_head(1, pre_skip)]));
    file.extend(ogg_page(0, 0, serial, 1, &[&opus_tags()]));
    let end = i64::from(pre_skip) + total_samples as i64;
    let mut sequence = 2u32;
    let per_page = 50usize.min(MAX_OGG_SEGMENTS);
    let page_count = packets.chunks(per_page).count();
    for (index, chunk) in packets.chunks(per_page).enumerate() {
        let last = index + 1 == page_count;
        let granule = if last {
            end
        } else {
            ((index + 1) * per_page * OPUS_FRAME_SAMPLES) as i64
        };
        let refs: Vec<&[u8]> = chunk.iter().map(Vec::as_slice).collect();
        file.extend(ogg_page(
            if last { 4 } else { 0 },
            granule,
            serial,
            sequence,
            &refs,
        ));
        sequence += 1;
    }
    if packets.is_empty() {
        file.extend(ogg_page(4, end, serial, sequence, &[]));
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_spec(id: &str, mode: SoundboardMixMode) -> SoundboardPlaySpec {
        SoundboardPlaySpec {
            sound_id: id.into(),
            name: format!("Sound {id}"),
            trim_start_ms: 0,
            trim_end_ms: None,
            fade_in_ms: 0,
            fade_out_ms: 0,
            gain: 1.0,
            loop_enabled: false,
            mix_mode: mode,
        }
    }

    #[test]
    fn every_profile_leaves_soundboard_pcm_untouched_after_capture() {
        use crate::{
            NoiseSuppressionMode,
            capture::SendPacer,
            process::{ProcessingPrefs, Processor},
        };
        let mut processor = Processor::new();
        let prefs = ProcessingPrefs::new();
        let pcm: crate::Frame = std::array::from_fn(|i| 0.25 * (i as f32 * 0.41).sin());
        for mode in NoiseSuppressionMode::ALL {
            prefs.set_suppression(mode);
            let mut frame = [0.05; 960];
            processor.capture(&mut frame, &prefs);
            let (send, input) = std::sync::mpsc::channel();
            send.send(Captured { frame, open: false }).unwrap();
            let mut board = SoundboardTx::default();
            let layer = ActiveLayer::new(
                pcm.into(),
                test_spec("test", SoundboardMixMode::Replace),
                Handle::new(),
            )
            .unwrap();
            board.layers.push(layer);
            let sent = SendPacer::new(0).tick_with_board(
                &input,
                true,
                std::time::Instant::now(),
                &mut vec![],
                &mut board,
            );
            assert_eq!(sent, Some(pcm), "{mode:?}");
        }
    }

    #[test]
    fn soundboard_pacer_starts_and_closes_without_mic_or_ptt() {
        use crate::capture::{CLOSING_SILENCE, SendPacer, Step};
        use std::time::{Duration, Instant};
        let c = Controls::new();
        let mut tx = SoundboardTx::default();
        let mut pacer = SendPacer::new(0);
        let (sender, input) = std::sync::mpsc::channel();
        let clip = sound::Decoded {
            rate: 48000,
            channels: 1,
            samples: vec![0.25; 960],
        };
        c.send_soundboard(&clip, 1., Handle::new());
        tx.update(&c.board, true);
        let now = Instant::now();
        let mut steps = Vec::new();
        pacer.tick_with_board(&input, true, now, &mut steps, &mut tx);
        assert!(matches!(
            steps.as_slice(),
            [Step::Speaking(true), Step::Voice { timestamp: 0, .. }]
        ));
        assert!(!tx.queued());
        for i in 1..=CLOSING_SILENCE {
            sender
                .send(Captured {
                    frame: [0.85; 960],
                    open: false,
                })
                .unwrap();
            pacer.tick_with_board(
                &input,
                true,
                now + Duration::from_millis(u64::from(i) * 20),
                &mut steps,
                &mut tx,
            );
        }
        assert_eq!(steps.last(), Some(&Step::Speaking(false)));
        assert_eq!(
            steps
                .iter()
                .filter(|s| matches!(s, Step::Voice { .. }))
                .count(),
            1
        );
        c.send_soundboard(&clip, 1., Handle::new());
        tx.update(&c.board, false);
        assert!(!tx.queued());
        c.set_self_deaf(true);
        c.send_soundboard(&clip, 1., Handle::new());
        tx.update(&c.board, true);
        assert!(!tx.queued());
    }

    #[test]
    fn soundboard_closed_gate_never_leaks_mic_and_mute_cancels() {
        let controls = Controls::new();
        let mut tx = SoundboardTx::default();
        let clip = sound::Decoded {
            rate: 24000,
            channels: 2,
            samples: vec![0.4; 970],
        };
        controls.send_soundboard(&clip, 0.5, Handle::new());
        tx.update(&controls.board, true);
        let mut c = Captured {
            frame: [0.6; 960],
            open: false,
        };
        tx.mix(&mut c);
        assert!(c.open && c.frame.iter().all(|v| (*v - 0.2).abs() < 0.0001));
        c.open = false;
        c.frame.fill(0.8);
        tx.mix(&mut c);
        assert!(
            c.open && c.frame[9] > 0. && c.frame[10..].iter().all(|v| *v == 0.) && !tx.queued()
        );
        controls.send_soundboard(&clip, 1., Handle::new());
        tx.update(&controls.board, true);
        c.frame.fill(0.9);
        tx.mix(&mut c);
        assert!(c.frame.iter().all(|v| *v > 0.9 && *v <= 1.));
        controls.set_self_mute(true);
        tx.update(&controls.board, true);
        assert!(!tx.queued());
        controls.send_soundboard(&clip, 1., Handle::new());
        tx.update(&controls.board, true);
        assert!(!tx.queued());
    }

    #[test]
    fn soft_limiter_prevents_hard_clipping_and_handles_non_finite() {
        assert_eq!(soft_limit(f32::NAN), 0.0);
        assert_eq!(soft_limit(f32::INFINITY), 0.0);
        assert_eq!(soft_limit(f32::NEG_INFINITY), 0.0);
        assert_eq!(soft_limit(0.5), 0.5);
        assert_eq!(soft_limit(-0.9), -0.9);
        let peak = soft_limit(2.5);
        assert!(peak > 0.9 && peak < 1.0, "soft_limit(2.5) = {peak}");
        let neg = soft_limit(-2.5);
        assert!(neg < -0.9 && neg > -1.0, "soft_limit(-2.5) = {neg}");
        assert!((peak + neg).abs() < 1e-6, "limiter must be odd-symmetric");
        assert!(mix_sample(0.85, 0.85) < 1.0);
        assert!(mix_sample(-0.85, -0.85) > -1.0);
    }

    #[test]
    fn soundboard_stop_flush_and_split_tx_gain() {
        let controls = Controls::new();
        let mut tx = SoundboardTx::default();
        let clip = sound::Decoded {
            rate: 48_000,
            channels: 1,
            samples: vec![0.8; 1920],
        };
        // Zero TX gain must not queue outgoing soundboard audio.
        controls.send_soundboard(&clip, 0.0, Handle::new());
        tx.update(&controls.board, true);
        assert!(!tx.queued());

        // Split TX gain scales outgoing PCM independently of local monitor gain.
        controls.send_soundboard(&clip, 0.25, Handle::new());
        tx.update(&controls.board, true);
        assert!(tx.queued());
        let mut c = Captured {
            frame: [0.0; 960],
            open: false,
        };
        tx.mix(&mut c);
        assert!(c.open);
        assert!(c.frame.iter().all(|&s| (s - 0.2).abs() < 1e-4));

        // Explicit flush (Stop Sound / Stage upgrade / reconnect) clears remaining samples immediately.
        assert!(tx.queued());
        tx.flush();
        assert!(!tx.queued());
        assert!(tx.layers.is_empty());

        // Controls::stop_soundboard cancels queued clip and bumps stop_gen.
        let gen_before = controls.board.stop_gen();
        controls.send_soundboard(&clip, 0.5, Handle::new());
        tx.update(&controls.board, true);
        assert!(tx.queued());
        controls.stop_soundboard();
        assert!(controls.board.stop_gen() > gen_before);
        tx.update(&controls.board, true);
        assert!(!tx.queued());
    }

    #[test]
    fn overlap_mixes_four_layers_and_replace_fades_out_old() {
        let controls = Controls::new();
        let mut tx = SoundboardTx::default();
        let pcm: Arc<[f32]> = vec![0.1; 1920].into();
        for i in 0..4 {
            controls.send_soundboard_pcm(
                Arc::clone(&pcm),
                test_spec(&format!("s{i}"), SoundboardMixMode::Overlap),
                Handle::new(),
            );
        }
        tx.update(&controls.board, true);
        assert_eq!(controls.soundboard_telemetry().active.len(), 4);
        let mut frame = Captured {
            frame: [0.0; 960],
            open: false,
        };
        tx.mix(&mut frame);
        assert!(frame.frame.iter().all(|&s| (s - 0.4).abs() < 1e-4));

        // 5th overlap sound puts oldest into 5 ms fade-out so only 4 remain non-fading.
        controls.send_soundboard_pcm(
            Arc::clone(&pcm),
            test_spec("s4", SoundboardMixMode::Overlap),
            Handle::new(),
        );
        tx.update(&controls.board, true);
        let tel = controls.soundboard_telemetry();
        assert_eq!(tel.active.len(), 4);
        assert!(!tel.active.iter().any(|a| a.sound_id == "s0"));
        assert!(tel.active.iter().any(|a| a.sound_id == "s4"));

        // Replace mode fades out all existing layers over 240 samples and keeps only the new one active.
        let replacement: Arc<[f32]> = vec![0.25; 1920].into();
        controls.send_soundboard_pcm(
            replacement,
            test_spec("rep", SoundboardMixMode::Replace),
            Handle::new(),
        );
        tx.update(&controls.board, true);
        let tel = controls.soundboard_telemetry();
        assert_eq!(tel.active.len(), 1);
        assert_eq!(tel.active[0].sound_id, "rep");
        let mut replace_frame = Captured {
            frame: [0.0; 960],
            open: false,
        };
        tx.mix(&mut replace_frame);
        // After the 240-sample fade-out, only the replacement layer contributes (0.25).
        assert!(replace_frame.frame[0] > 0.25);
        assert!(
            replace_frame.frame[300..]
                .iter()
                .all(|&s| (s - 0.25).abs() < 1e-4)
        );
    }

    #[test]
    fn soft_limit_handles_four_loud_layered_sounds() {
        let controls = Controls::new();
        let mut tx = SoundboardTx::default();
        let loud: Arc<[f32]> = vec![1.0; 960].into();
        for i in 0..4 {
            let mut spec = test_spec(&format!("l{i}"), SoundboardMixMode::Overlap);
            spec.gain = 2.0;
            controls.send_soundboard_pcm(Arc::clone(&loud), spec, Handle::new());
        }
        tx.update(&controls.board, true);
        let mut c = Captured {
            frame: [0.9; 960],
            open: true,
        };
        tx.mix(&mut c);
        assert!(
            c.frame
                .iter()
                .all(|&s| s.is_finite() && (-1.0..=1.0).contains(&s))
        );
        assert!(c.frame.iter().all(|&s| s > 0.9 && s < 1.0));
    }

    #[test]
    fn trim_fade_in_fade_out_and_loop_bounds() {
        // 100 ms at 48 kHz = 4800 samples.
        let mut raw = vec![0.0; 4800];
        for s in &mut raw[960..2880] {
            *s = 0.5;
        }
        let spec = SoundboardPlaySpec {
            sound_id: "trim".into(),
            name: "Trim".into(),
            trim_start_ms: 20,     // sample 960
            trim_end_ms: Some(60), // sample 2880
            fade_in_ms: 5,         // 240 samples
            fade_out_ms: 5,        // 240 samples
            gain: 1.0,
            loop_enabled: true,
            mix_mode: SoundboardMixMode::Replace,
        };
        let rendered = render_trimmed_pcm(&raw, &spec);
        assert_eq!(rendered.len(), 1920);
        assert!(rendered[0].abs() < 1e-6);
        assert!((rendered[960] - 0.5).abs() < 1e-4);
        assert!(rendered[1919].abs() < 1e-6);

        // Looping wraps seamlessly across the trimmed region.
        let controls = Controls::new();
        let mut tx = SoundboardTx::default();
        controls.send_soundboard_pcm(raw.into(), spec, Handle::new());
        tx.update(&controls.board, true);
        let mut buf = Captured {
            frame: [0.0; 960],
            open: false,
        };
        for _ in 0..3 {
            tx.mix(&mut buf);
        }
        assert!(
            tx.queued(),
            "looping layer must remain active past one cycle"
        );
        tx.update(&controls.board, true);
        let tel = controls.soundboard_telemetry();
        assert_eq!(tel.active.len(), 1);
        assert!(tel.active[0].looping);
        assert!((0.0..=1.0).contains(&tel.active[0].progress));
    }

    #[test]
    fn smooth_stop_declicks_while_self_mute_cancels_immediately() {
        let controls = Controls::new();
        let mut tx = SoundboardTx::default();
        let pcm: Arc<[f32]> = vec![0.5; 4800].into();
        controls.send_soundboard_pcm(
            Arc::clone(&pcm),
            test_spec("smooth", SoundboardMixMode::Replace),
            Handle::new(),
        );
        tx.update(&controls.board, true);
        let gen_before = controls.board.stop_gen();
        controls.stop_soundboard_smooth();
        assert_eq!(
            controls.board.stop_gen(),
            gen_before,
            "smooth stop must not bump immediate stop_gen"
        );
        tx.update(&controls.board, true);
        let mut c = Captured {
            frame: [0.0; 960],
            open: false,
        };
        tx.mix(&mut c);
        // Smooth ramp starts near 0.5 and decays to 0.0 within 240 samples.
        assert!(c.frame[0] > 0.45);
        assert!(c.frame[239] < 0.01);
        assert!(c.frame[240..].iter().all(|&s| s == 0.0));
        assert!(!tx.queued());

        // Self-mute immediately cancels and bumps stop_gen.
        controls.send_soundboard_pcm(
            pcm,
            test_spec("mute", SoundboardMixMode::Replace),
            Handle::new(),
        );
        tx.update(&controls.board, true);
        assert!(tx.queued());
        controls.set_self_mute(true);
        assert!(controls.board.stop_gen() > gen_before);
        tx.update(&controls.board, true);
        assert!(!tx.queued());
    }

    #[test]
    fn local_preview_has_zero_tx_leakage() {
        let controls = Controls::new();
        let mut tx = SoundboardTx::default();
        let pcm: Arc<[f32]> = vec![0.2; 960].into();
        let handle = play_local_preview(pcm, test_spec("prev", SoundboardMixMode::Replace), 0.0);
        assert_eq!(handle.sound_id(), "prev");
        assert_eq!(handle.name(), "Sound prev");
        assert!(!handle.is_active());
        tx.update(&controls.board, true);
        assert!(!tx.queued());
        assert!(controls.soundboard_telemetry().is_empty());
        handle.stop();
    }

    #[test]
    fn update_session_flushes_on_not_can_mix_and_hard_flush() {
        let controls = Controls::new();
        let mut tx = SoundboardTx::default();
        let pcm: Arc<[f32]> = vec![0.2; 4800].into();
        controls.send_soundboard_pcm(
            Arc::clone(&pcm),
            test_spec("long", SoundboardMixMode::Replace),
            Handle::new(),
        );
        // Active tick drains and publishes telemetry.
        tx.update_session(&controls.board, true, false);
        assert!(tx.queued());
        assert_eq!(controls.soundboard_telemetry().active_count(), 1);
        assert!(!controls.soundboard_telemetry().is_empty());

        // `!can_mix` flushes active layers and clears telemetry so no silent layers remain.
        let queued_cancel = Handle::new();
        controls.send_soundboard_pcm(
            pcm,
            test_spec("queued_during_rekey", SoundboardMixMode::Overlap),
            queued_cancel.clone(),
        );
        tx.update_session(&controls.board, false, false);
        assert!(!tx.queued());
        assert!(queued_cancel.is_stopped());
        assert!(controls.soundboard_telemetry().is_empty());

        // `hard_flush` also clears everything and stops queued play handles.
        let hard_cancel = Handle::new();
        controls.send_soundboard_pcm(
            vec![0.2; 4800].into(),
            test_spec("hard", SoundboardMixMode::Replace),
            hard_cancel.clone(),
        );
        tx.update_session(&controls.board, true, true);
        assert!(!tx.queued());
        assert!(hard_cancel.is_stopped());
        assert!(controls.soundboard_telemetry().is_empty());
    }

    #[test]
    fn send_soundboard_named_populates_telemetry() {
        let controls = Controls::new();
        let mut tx = SoundboardTx::default();
        let clip = sound::Decoded {
            rate: 48_000,
            channels: 1,
            samples: vec![0.3; 1920],
        };
        controls.send_soundboard_named(
            &clip,
            0.5,
            "srv_123".into(),
            "Airhorn".into(),
            Handle::new(),
        );
        tx.update_session(&controls.board, true, false);
        let tel = controls.soundboard_telemetry();
        assert_eq!(tel.active_count(), 1);
        assert_eq!(tel.active[0].sound_id, "srv_123");
        assert_eq!(tel.active[0].name, "Airhorn");
    }

    #[test]
    fn telemetry_progress_stays_normalized() {
        let controls = Controls::new();
        let mut tx = SoundboardTx::default();
        let pcm: Arc<[f32]> = vec![0.1; 1920].into();
        controls.send_soundboard_pcm(
            pcm,
            test_spec("tel", SoundboardMixMode::Replace),
            Handle::new(),
        );
        tx.update(&controls.board, true);
        let t0 = controls.soundboard_telemetry();
        assert_eq!(t0.active.len(), 1);
        assert_eq!(t0.active[0].progress, 0.0);

        let mut c = Captured {
            frame: [0.0; 960],
            open: false,
        };
        tx.mix(&mut c);
        tx.update(&controls.board, true);
        let t1 = controls.soundboard_telemetry();
        assert_eq!(t1.active.len(), 1);
        assert!((t1.active[0].progress - 0.5).abs() < 1e-4);

        tx.mix(&mut c);
        tx.update(&controls.board, true);
        assert!(controls.soundboard_telemetry().active.is_empty());
    }

    #[test]
    fn encode_and_decode_ogg_opus_round_trip() {
        let input: Vec<f32> = (0..48_000)
            .map(|i| 0.4 * (std::f32::consts::TAU * 440.0 * i as f32 / 48_000.0).sin())
            .collect();
        let encoded = encode_ogg_opus_48k_mono(&input, 64_000).expect("encode ogg opus");
        assert_eq!(&encoded[..4], b"OggS");
        assert_eq!(&encoded[28..36], b"OpusHead");

        let decoded = decode_audio_to_48k_mono(&encoded, Some("ogg")).expect("decode ogg opus");
        assert!(!decoded.is_empty());
        assert!(
            decoded
                .iter()
                .all(|s| s.is_finite() && (-1.0..=1.0).contains(s))
        );
        // Verify signal energy survived round-trip.
        let energy = decoded.iter().map(|s| s * s).sum::<f32>() / decoded.len().max(1) as f32;
        assert!(energy > 0.03 && energy < 0.15, "round-trip energy {energy}");
    }

    #[test]
    fn try_send_soundboard_pcm_checks_tx_ready_mute_deaf_and_inputs() {
        let controls = Controls::new();
        let pcm: Arc<[f32]> = vec![0.25; 960].into();
        let spec = test_spec("ce", SoundboardMixMode::Replace);

        // Not ready yet: rejected.
        assert!(!controls.soundboard_tx_ready());
        assert!(!controls.try_send_soundboard_pcm(pcm.clone(), spec.clone(), Handle::new()));

        // Ready + valid: accepted.
        controls.board.set_tx_ready(true);
        assert!(controls.soundboard_tx_ready());
        assert!(controls.try_send_soundboard_pcm(pcm.clone(), spec.clone(), Handle::new()));

        // Self mute / deaf reject.
        controls.set_self_mute(true);
        assert!(!controls.try_send_soundboard_pcm(pcm.clone(), spec.clone(), Handle::new()));
        controls.set_self_mute(false);
        controls.set_self_deaf(true);
        assert!(!controls.try_send_soundboard_pcm(pcm.clone(), spec.clone(), Handle::new()));
        controls.set_self_deaf(false);

        // Empty PCM or zero gain rejected.
        assert!(!controls.try_send_soundboard_pcm(Arc::from([]), spec.clone(), Handle::new()));
        let mut zero_gain = spec.clone();
        zero_gain.gain = 0.0;
        assert!(!controls.try_send_soundboard_pcm(pcm.clone(), zero_gain, Handle::new()));

        // Invalid trim range rejected.
        let mut bad_trim = spec;
        bad_trim.trim_start_ms = 500;
        bad_trim.trim_end_ms = Some(100);
        assert!(!controls.try_send_soundboard_pcm(pcm, bad_trim, Handle::new()));
    }
}
