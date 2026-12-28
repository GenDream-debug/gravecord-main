//! One receive stream per authenticated remote speaker, mixed onto one 20 ms clock. Each speaker's packets go through
//! its own [`NetEq`] (libwebrtc's jitter buffer, as the official engine plays every voice), which decodes, conceals and
//! stretches; the mixer sums what they give, at each user's volume.
//!
//! Adapted from Serein `crates/discord-voice/src/mixer.rs`, MIT OR Apache-2.0. Changes: a table sets each user's gain
//! and local mute, see `set_table`; Serein's fixed 40 ms window (`jitter.rs`) is replaced by the NetEq port.
use crate::Frame;
use crate::dave::MAX_PARTICIPANTS;
use crate::neteq::{NetEq, OUTPUT_SIZE, Stats};

/// Gain follows the previous 10 ms block. Silence holds the gain so background
/// noise between words doesn't raise the level.
#[derive(Clone, Copy)]
struct AutoLevel(f32);

impl AutoLevel {
    fn update(&mut self, rms: f32) {
        if rms.is_finite() && rms > 0.006 {
            let target = (0.12 / rms).clamp(0.35, 2.5);
            let rate = if target < self.0 { 0.15 } else { 0.015 };
            self.0 += (target - self.0) * rate;
        }
    }

    fn apply(self, sample: f32) -> f32 {
        let scaled = sample * self.0;
        if !scaled.is_finite() {
            return 0.;
        }
        let excess = scaled.abs() - 0.8;
        if excess <= 0. {
            scaled
        } else {
            (1. - 0.04 / (0.2 + excess)).copysign(scaled)
        }
    }
}

struct Speaker {
    level: Option<AutoLevel>,
    user: u64,
    ssrc: u32,
    slot: u8,
    gain: f32,
    allow_clips: bool,
    neteq: Box<NetEq>,
    activity: u8,
    half_energy: f32,
    half_ready: bool,
    audio_level: f32,
    clips_buf: Frame,
    clips_active_half: bool,
}

// Discord's `audio_context_settings` stores up to 300 entries (plus local overrides); keep headroom above that.
const MAX_MIX_ENTRIES: usize = 512;

/// Snapshot of one active speaker's mixer/NetEq state for `rtc_stats` without allocating on the RT path.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SpeakerStatsSnapshot {
    pub user: u64,
    pub ssrc: u32,
    pub stats: Stats,
    pub packets_discarded: u64,
    pub target_delay_ms: i32,
    pub jitter_buffer_ms: usize,
    pub audio_level: f32,
    pub decoding_muted_output: bool,
}

/// What the receive streams did since the last report, for the call's debug log every five seconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Report {
    pub speakers: usize,
    /// The largest target delay and buffer level among the speakers now.
    pub target_delay_ms: i32,
    pub buffer_level_ms: usize,
    /// Counters over the interval, all speakers together.
    pub since: Stats,
    /// The mix over the interval while anyone was heard: its energy and samples (at the users' volumes, before the
    /// clamp), and the samples the clamp cut.
    pub mix: MixLevel,
}

/// The mix's loudness over an interval.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct MixLevel {
    pub energy: f64,
    pub samples: u64,
    pub clipped: u64,
}

impl MixLevel {
    pub(crate) fn add(self, other: MixLevel) -> MixLevel {
        MixLevel {
            energy: self.energy + other.energy,
            samples: self.samples + other.samples,
            clipped: self.clipped + other.clipped,
        }
    }
    /// RMS level in dBFS, or -100 when nothing was heard.
    pub(crate) fn db(self) -> f32 {
        if self.samples == 0 || self.energy <= 0.0 {
            return -100.0;
        }
        (10.0 * (self.energy / self.samples as f64).log10()).max(-100.0) as f32
    }
}

#[derive(Default)]
pub(crate) struct Mixer {
    speakers: Vec<Speaker>,
    /// User to (volume as a factor, muted here): fixed-capacity table so RT mix updates never hash-reallocate.
    mix: Vec<(u64, f32, bool)>,
    /// Users whose client announced `ALLOW_VOICE_RECORDING`; fixed-capacity table so RT updates never reallocate.
    clips_allowed: Vec<u64>,
    /// Decodes and mixes in stereo, as every call does, else mono.
    stereo: bool,
    /// Counters of speakers that left, and the totals at the last report.
    retired: Stats,
    reported: Stats,
    /// Slot occupancy bitmask (`0..64`) for the lock-free speaking bitmask.
    slots_in_use: u64,
    next_slot_cursor: u8,
    /// The mix's loudness since the last report.
    mix_level: MixLevel,
    /// Client-side Focus Voice auto-ducker (enabled on voice call mixer, off on stream mixer).
    focus_ducker: crate::ducking::FocusDucker,
    focus_enabled: bool,
}

pub(crate) fn add(a: Stats, b: Stats) -> Stats {
    Stats {
        packets_received: a.packets_received + b.packets_received,
        packets_lost: a.packets_lost + b.packets_lost,
        packets_late: a.packets_late + b.packets_late,
        fec_recovered: a.fec_recovered + b.fec_recovered,
        concealed_samples: a.concealed_samples + b.concealed_samples,
        concealment_events: a.concealment_events + b.concealment_events,
        accelerated_samples: a.accelerated_samples + b.accelerated_samples,
        expanded_samples: a.expanded_samples + b.expanded_samples,
        flushes: a.flushes + b.flushes,
        underrun_samples: a.underrun_samples + b.underrun_samples,
        op_normal: a.op_normal + b.op_normal,
        op_expand: a.op_expand + b.op_expand,
        op_accelerate: a.op_accelerate + b.op_accelerate,
        op_preemptive_expand: a.op_preemptive_expand + b.op_preemptive_expand,
        op_cng: a.op_cng + b.op_cng,
        muted_samples: a.muted_samples + b.muted_samples,
    }
}

fn since(now: Stats, then: Stats) -> Stats {
    Stats {
        packets_received: now.packets_received.saturating_sub(then.packets_received),
        packets_lost: now.packets_lost.saturating_sub(then.packets_lost),
        packets_late: now.packets_late.saturating_sub(then.packets_late),
        fec_recovered: now.fec_recovered.saturating_sub(then.fec_recovered),
        concealed_samples: now.concealed_samples.saturating_sub(then.concealed_samples),
        concealment_events: now
            .concealment_events
            .saturating_sub(then.concealment_events),
        accelerated_samples: now
            .accelerated_samples
            .saturating_sub(then.accelerated_samples),
        expanded_samples: now.expanded_samples.saturating_sub(then.expanded_samples),
        flushes: now.flushes.saturating_sub(then.flushes),
        underrun_samples: now.underrun_samples.saturating_sub(then.underrun_samples),
        op_normal: now.op_normal.saturating_sub(then.op_normal),
        op_expand: now.op_expand.saturating_sub(then.op_expand),
        op_accelerate: now.op_accelerate.saturating_sub(then.op_accelerate),
        op_preemptive_expand: now
            .op_preemptive_expand
            .saturating_sub(then.op_preemptive_expand),
        op_cng: now.op_cng.saturating_sub(then.op_cng),
        muted_samples: now.muted_samples.saturating_sub(then.muted_samples),
    }
}

impl Mixer {
    /// A mixer whose frames are interleaved stereo, as the official engine decodes every speaker (`channels: 2`,
    /// `stereo: "1"` in the audio decoders of module 31595): a soundshare and a music bot send two channels, and a
    /// microphone comes out the same on both.
    pub fn stereo() -> Self {
        Self {
            stereo: true,
            ..Self::default()
        }
    }
    /// Pre-allocates the speaker and mix tables up to the maximum budget so RT paths never allocate.
    pub fn preallocate(&mut self) {
        self.speakers
            .reserve(MAX_PARTICIPANTS.saturating_sub(1 + self.speakers.len()));
        if self.mix.capacity() < MAX_MIX_ENTRIES {
            self.mix
                .reserve_exact(MAX_MIX_ENTRIES - self.mix.capacity());
        }
        if self.clips_allowed.capacity() < MAX_MIX_ENTRIES {
            self.clips_allowed
                .reserve_exact(MAX_MIX_ENTRIES - self.clips_allowed.capacity());
        }
    }
    fn channels(&self) -> usize {
        if self.stereo { 2 } else { 1 }
    }
    /// Replaces the per-user table; users without an entry play at unity.
    #[cfg(test)]
    pub fn set_table(&mut self, table: &std::collections::HashMap<u64, (f32, bool)>) {
        self.mix.clear();
        for (&user, &(volume, muted)) in table.iter().take(MAX_MIX_ENTRIES) {
            self.mix.push((user, volume, muted));
        }
        for speaker in &mut self.speakers {
            speaker.gain = gain_for(&self.mix, speaker.user);
        }
    }
    pub(crate) fn set_focus_enabled(&mut self, on: bool) {
        self.focus_enabled = on;
        if !on {
            self.focus_ducker.reset();
        }
    }
    pub(crate) fn reset_focus_ducker(&mut self) {
        self.focus_ducker.reset();
        if self.focus_enabled {
            crate::audio::prefs().focus_duck.set_telemetry(false, 1.0);
        }
    }
    pub(crate) fn set_auto_level(&mut self, user: u64, enabled: bool) {
        for speaker in &mut self.speakers {
            if speaker.user == user {
                speaker.level = enabled.then_some(AutoLevel(1.));
            }
        }
    }

    /// Updates a single user's volume and mute without heap allocation once preallocated.
    pub fn set_user_mix(&mut self, user: u64, volume: f32, muted: bool) {
        if let Some(entry) = self.mix.iter_mut().find(|(u, _, _)| *u == user) {
            entry.1 = volume;
            entry.2 = muted;
        } else if self.mix.len() < self.mix.capacity()
            || (self.mix.capacity() == 0 && self.mix.len() < MAX_MIX_ENTRIES)
        {
            if self.mix.capacity() == 0 {
                self.mix.reserve_exact(MAX_MIX_ENTRIES);
            }
            self.mix.push((user, volume, muted));
        } else if let Some(slot) = self
            .mix
            .iter()
            .position(|(u, _, _)| !self.speakers.iter().any(|s| s.user == *u))
            .or_else(|| (!self.mix.is_empty()).then_some(0))
        {
            self.mix[slot] = (user, volume, muted);
        }
        let gain = gain_for(&self.mix, user);
        for speaker in &mut self.speakers {
            if speaker.user == user {
                speaker.gain = gain;
            }
        }
    }
    /// Updates whether `user` consents to clip recording (`ALLOW_VOICE_RECORDING`) without RT reallocation.
    pub fn set_user_clips(&mut self, user: u64, allow: bool) {
        if allow {
            if !self.clips_allowed.contains(&user) {
                if self.clips_allowed.len() < self.clips_allowed.capacity()
                    || (self.clips_allowed.capacity() == 0
                        && self.clips_allowed.len() < MAX_MIX_ENTRIES)
                {
                    if self.clips_allowed.capacity() == 0 {
                        self.clips_allowed.reserve_exact(MAX_MIX_ENTRIES);
                    }
                    self.clips_allowed.push(user);
                } else if let Some(slot) = self
                    .clips_allowed
                    .iter()
                    .position(|u| !self.speakers.iter().any(|s| s.user == *u))
                    .or_else(|| (!self.clips_allowed.is_empty()).then_some(0))
                {
                    self.clips_allowed[slot] = user;
                }
            }
        } else if let Some(pos) = self.clips_allowed.iter().position(|u| *u == user) {
            self.clips_allowed.swap_remove(pos);
        }
        for speaker in &mut self.speakers {
            if speaker.user == user {
                speaker.allow_clips = allow;
            }
        }
    }
    fn alloc_slot(&mut self) -> u8 {
        for offset in 0..64u8 {
            let slot = self.next_slot_cursor.wrapping_add(offset) % 64;
            if (self.slots_in_use & (1u64 << slot)) == 0 {
                self.slots_in_use |= 1u64 << slot;
                self.next_slot_cursor = (slot + 1) % 64;
                return slot;
            }
        }
        0
    }
    /// Constructs a preallocated speaker [`NetEq`] off the real-time audio thread.
    pub(crate) fn new_speaker_decoder(stereo: bool) -> Result<Box<NetEq>, &'static str> {
        NetEq::new(stereo).map(Box::new)
    }
    /// Inserts a preallocated speaker decoder without allocating or dropping on the caller thread.
    pub(crate) fn announce_prepared(
        &mut self,
        user: u64,
        ssrc: u32,
        neteq: Box<NetEq>,
        mut retire: impl FnMut(Box<NetEq>),
    ) -> Result<(), &'static str> {
        if self
            .speakers
            .iter()
            .any(|s| s.ssrc == ssrc && s.user != user)
        {
            retire(neteq);
            return Err("Voice SSRC belongs to another participant");
        }
        if self
            .speakers
            .iter()
            .any(|s| s.user == user && s.ssrc == ssrc)
        {
            retire(neteq);
            return Ok(());
        }
        self.remove_with(user, &mut retire);
        if self.speakers.len() >= MAX_PARTICIPANTS - 1 {
            retire(neteq);
            return Err("Voice decoder budget exceeded");
        }
        let slot = self.alloc_slot();
        let gain = gain_for(&self.mix, user);
        let allow_clips = self.clips_allowed.contains(&user);
        self.speakers.push(Speaker {
            user,
            ssrc,
            slot,
            gain,
            level: None,
            allow_clips,
            neteq,
            activity: 0,
            half_energy: 0.0,
            half_ready: false,
            audio_level: 0.0,
            clips_buf: [0.0; 960],
            clips_active_half: false,
        });
        Ok(())
    }
    pub fn announce(&mut self, user: u64, ssrc: u32) -> Result<(), &'static str> {
        if self
            .speakers
            .iter()
            .any(|s| s.ssrc == ssrc && s.user != user)
        {
            return Err("Voice SSRC belongs to another participant");
        }
        if self
            .speakers
            .iter()
            .any(|s| s.user == user && s.ssrc == ssrc)
        {
            return Ok(());
        }
        if self.speakers.len() >= MAX_PARTICIPANTS - 1
            && !self.speakers.iter().any(|s| s.user == user)
        {
            return Err("Voice decoder budget exceeded");
        }
        let neteq = Self::new_speaker_decoder(self.stereo)?;
        self.announce_prepared(user, ssrc, neteq, drop)
    }
    /// Removes a user's speaker without dropping its decoder on the caller thread.
    pub(crate) fn remove_with(&mut self, user: u64, mut retire: impl FnMut(Box<NetEq>)) {
        let mut retired = self.retired;
        let mut slots_in_use = self.slots_in_use;
        while let Some(pos) = self.speakers.iter().position(|s| s.user == user) {
            let speaker = self.speakers.swap_remove(pos);
            retired = add(retired, speaker.neteq.stats());
            slots_in_use &= !(1u64 << speaker.slot);
            retire(speaker.neteq);
        }
        self.retired = retired;
        self.slots_in_use = slots_in_use;
    }
    pub fn remove(&mut self, user: u64) {
        self.remove_with(user, drop);
    }
    /// Removes every speaker without dropping decoders on the caller thread; keeps per-user volume and mute.
    pub(crate) fn remove_all_with(&mut self, mut retire: impl FnMut(Box<NetEq>)) {
        let mut retired = self.retired;
        for speaker in self.speakers.drain(..) {
            retired = add(retired, speaker.neteq.stats());
            retire(speaker.neteq);
        }
        self.retired = retired;
        self.slots_in_use = 0;
        self.next_slot_cursor = 0;
        self.clips_allowed.clear();
    }
    pub fn user(&self, ssrc: u32) -> Option<u64> {
        self.speakers
            .iter()
            .find(|s| s.ssrc == ssrc)
            .map(|s| s.user)
    }
    pub fn slot_of(&self, user: u64) -> Option<u8> {
        self.speakers
            .iter()
            .find(|s| s.user == user)
            .map(|s| s.slot)
    }
    /// One received Opus packet of `ssrc`, by its RTP sequence number and timestamp.
    pub fn push(&mut self, ssrc: u32, sequence: u16, timestamp: u32, opus: &[u8]) {
        if let Some(speaker) = self.speakers.iter_mut().find(|s| s.ssrc == ssrc) {
            speaker.neteq.insert_packet(sequence, timestamp, opus);
        }
    }
    pub fn clear(&mut self) {
        for speaker in &mut self.speakers {
            speaker.neteq.flush();
            speaker.activity = 0;
            speaker.half_energy = 0.0;
            speaker.half_ready = false;
            speaker.audio_level = 0.0;
            speaker.clips_buf.fill(0.0);
            speaker.clips_active_half = false;
        }
    }
    pub fn clear_user(&mut self, user: u64) {
        for speaker in &mut self.speakers {
            if speaker.user == user {
                speaker.neteq.flush();
                speaker.activity = 0;
                speaker.half_energy = 0.0;
                speaker.half_ready = false;
                speaker.audio_level = 0.0;
                speaker.clips_buf.fill(0.0);
                speaker.clips_active_half = false;
            }
        }
    }
    /// Bitmask indexed by active speaker roster slot (`0..64`) for lock-free speaking publication.
    pub fn speaking_mask(&self) -> u64 {
        let mut mask = 0u64;
        for speaker in &self.speakers {
            if speaker.activity > 0 {
                mask |= 1u64 << speaker.slot;
            }
        }
        mask
    }
    /// Copies active speakers' NetEq statistics into `out` (zero allocation when `out` is reused).
    pub fn snapshot_speakers(&self, out: &mut Vec<SpeakerStatsSnapshot>) {
        out.clear();
        for speaker in &self.speakers {
            let (discarded_primary, discarded_secondary) = speaker.neteq.packets_discarded();
            out.push(SpeakerStatsSnapshot {
                user: speaker.user,
                ssrc: speaker.ssrc,
                stats: speaker.neteq.stats(),
                packets_discarded: discarded_primary + discarded_secondary,
                target_delay_ms: speaker.neteq.target_delay_ms(),
                jitter_buffer_ms: speaker.neteq.buffer_level_ms(),
                audio_level: speaker.audio_level,
                decoding_muted_output: speaker.neteq.is_muted(),
            });
        }
    }
    /// Users whose decoded audio crossed the activity level within the last 200 ms.
    #[cfg(test)]
    pub fn speaking(&self) -> impl Iterator<Item = u64> + '_ {
        self.speakers
            .iter()
            .filter(|s| s.activity > 0)
            .map(|s| s.user)
    }
    /// The receive streams since the last call of this (no user ids: counts and levels only).
    pub fn report(&mut self) -> Report {
        let total = self
            .speakers
            .iter()
            .fold(self.retired, |sum, s| add(sum, s.neteq.stats()));
        let report = Report {
            speakers: self.speakers.len(),
            target_delay_ms: self
                .speakers
                .iter()
                .map(|s| s.neteq.target_delay_ms())
                .max()
                .unwrap_or(0),
            buffer_level_ms: self
                .speakers
                .iter()
                .map(|s| s.neteq.buffer_level_ms())
                .max()
                .unwrap_or(0),
            since: since(total, self.reported),
            mix: self.mix_level,
        };
        self.reported = total;
        self.mix_level = MixLevel::default();
        report
    }
    /// Mix one 20 ms mono frame.
    #[cfg(test)]
    pub fn pop(&mut self) -> Option<Frame> {
        debug_assert!(!self.stereo);
        let mut output = [0.0; 960];
        self.mix_into(&mut output).then_some(output)
    }
    /// Mix one 20 ms frame of a stereo mixer, interleaved.
    pub fn pop_stereo(&mut self) -> Option<crate::Stereo> {
        debug_assert!(self.stereo);
        let mut output = [0.0; 1920];
        self.mix_into(&mut output).then_some(output)
    }
    /// Mixes one 10 ms block (`OUTPUT_SIZE * channels` samples) into `output` with zero heap allocations.
    pub fn mix_10ms(&mut self, output: &mut [f32]) -> bool {
        self.mix_10ms_with_clips(output, None).0
    }
    /// Mixes one 10 ms block into `output`, and when `clips_out` is provided, mixes unmuted consented speakers
    /// (`allow_clips && gain > 0.0`) into it in mono: the mean of a speaker's channels.
    pub fn mix_10ms_with_clips(
        &mut self,
        output: &mut [f32],
        clips_out: Option<&mut [f32]>,
    ) -> (bool, bool) {
        self.mix_10ms_with_user_clips(output, clips_out, 0, false, |_, _| {})
    }
    /// Mixes one 10 ms block into `output` with zero RT allocations, optionally collecting a combined
    /// `clips_out` mix AND per-user 20 ms mono clip frames (`on_user_clip`) on `clips_half == 1`.
    pub fn mix_10ms_with_user_clips(
        &mut self,
        output: &mut [f32],
        clips_out: Option<&mut [f32]>,
        clips_half: usize,
        collect_user_clips: bool,
        on_user_clip: impl FnMut(u64, &Frame),
    ) -> (bool, bool) {
        let focus_prefs = self
            .focus_enabled
            .then(|| &crate::audio::prefs().focus_duck);
        self.mix_10ms_inner(
            output,
            clips_out,
            clips_half,
            collect_user_clips,
            on_user_clip,
            focus_prefs,
        )
    }

    fn mix_10ms_inner(
        &mut self,
        output: &mut [f32],
        mut clips_out: Option<&mut [f32]>,
        clips_half: usize,
        collect_user_clips: bool,
        mut on_user_clip: impl FnMut(u64, &Frame),
        focus_prefs: Option<&crate::ducking::FocusDuckPrefs>,
    ) -> (bool, bool) {
        let channels = self.channels();
        debug_assert_eq!(output.len(), OUTPUT_SIZE * channels);
        output.fill(0.0);
        if let Some(clips) = clips_out.as_deref_mut() {
            debug_assert_eq!(clips.len(), OUTPUT_SIZE);
            clips.fill(0.0);
        }
        let use_focus =
            focus_prefs.is_some_and(|fp| fp.has_focused() || self.focus_ducker.current() < 0.9999);
        let mut focused_bus = [0.0f32; OUTPUT_SIZE * 2];
        let mut others_bus = [0.0f32; OUTPUT_SIZE * 2];
        let mut any_focused_speaking = false;
        let (focus_threshold_sq, clarity_boost) = if let (true, Some(fp)) = (use_focus, focus_prefs)
        {
            let thr = fp.speech_threshold();
            (thr * thr, fp.clarity_boost_linear())
        } else {
            if let Some(fp) = focus_prefs {
                fp.set_telemetry(false, 1.0);
            }
            (0.0, 1.0)
        };

        let mut active = false;
        let mut clips_active = false;
        let mut block = [0.0f32; OUTPUT_SIZE * 2];
        let block = &mut block[..OUTPUT_SIZE * channels];
        let samples_per_20ms = (OUTPUT_SIZE * 2) as f32;
        let half_start = (clips_half & 1) * OUTPUT_SIZE;
        for speaker in &mut self.speakers {
            speaker.neteq.get_audio(block);
            let mut energy = 0.0f32;
            let is_focused = use_focus && focus_prefs.is_some_and(|fp| fp.is_focused(speaker.user));
            let user_record = collect_user_clips && speaker.allow_clips && speaker.gain > 0.0;
            if user_record {
                speaker.clips_buf[half_start..half_start + OUTPUT_SIZE].fill(0.0);
            } else {
                speaker.clips_active_half = false;
            }
            if !speaker.neteq.is_muted() {
                active = true;
                let gain = speaker.gain;
                let record_clips = speaker.allow_clips && gain > 0.0;
                let mut clip_slot = clips_out.as_deref_mut().filter(|_| record_clips);
                if clip_slot.is_some() {
                    clips_active = true;
                }
                if user_record {
                    speaker.clips_active_half = true;
                }
                let target_bus: &mut [f32] = if use_focus {
                    if is_focused {
                        &mut focused_bus[..OUTPUT_SIZE * channels]
                    } else {
                        &mut others_bus[..OUTPUT_SIZE * channels]
                    }
                } else {
                    output
                };
                let boost = if is_focused { clarity_boost } else { 1.0 };
                for (mixed, sample) in target_bus.iter_mut().zip(block.iter_mut()) {
                    if !sample.is_finite() {
                        *sample = 0.0;
                    }
                    let raw = *sample * gain;
                    let leveled = speaker.level.map_or(raw, |level| level.apply(raw));
                    *mixed += leveled * boost;
                    // Speaking indicators follow the voice itself, not the local volume.
                    energy += *sample * *sample;
                }
                // The energy of one channel: a voice reads the same decoded to one channel or to two.
                energy /= channels as f32;
                if is_focused && gain > 0.0 && (energy / OUTPUT_SIZE as f32) >= focus_threshold_sq {
                    any_focused_speaking = true;
                }
                if clip_slot.is_some() || user_record {
                    for (i, frame) in block.chunks_exact(channels).enumerate() {
                        let raw = frame.iter().sum::<f32>() / channels as f32 * gain;
                        let weighted = speaker.level.map_or(raw, |level| level.apply(raw));
                        if let Some(clips) = clip_slot.as_deref_mut() {
                            clips[i] += weighted;
                        }
                        if user_record {
                            speaker.clips_buf[half_start + i] = weighted.clamp(-1.0, 1.0);
                        }
                    }
                }
            }
            if user_record && (clips_half & 1) == 1 {
                if speaker.clips_active_half {
                    on_user_clip(speaker.user, &speaker.clips_buf);
                }
                speaker.clips_active_half = false;
            }
            if let Some(level) = &mut speaker.level {
                level.update((energy / OUTPUT_SIZE as f32).sqrt());
            }
            if speaker.half_ready {
                let energy_20ms = speaker.half_energy + energy;
                speaker.audio_level = (energy_20ms / samples_per_20ms).sqrt().clamp(0.0, 1.0);
                speaker.activity = crate::activity::hold(energy_20ms, speaker.activity);
                speaker.half_energy = 0.0;
                speaker.half_ready = false;
            } else {
                speaker.half_energy = energy;
                speaker.half_ready = true;
            }
        }
        if use_focus && let Some(fp) = focus_prefs {
            let (g_start, g_end) = self.focus_ducker.step_10ms(any_focused_speaking, fp);
            let inv_len = 1.0 / OUTPUT_SIZE as f32;
            let delta = g_end - g_start;
            if channels == 2 {
                for i in 0..OUTPUT_SIZE {
                    let g = g_start + delta * (i as f32 * inv_len);
                    output[i * 2] = focused_bus[i * 2] + others_bus[i * 2] * g;
                    output[i * 2 + 1] = focused_bus[i * 2 + 1] + others_bus[i * 2 + 1] * g;
                }
            } else {
                for i in 0..OUTPUT_SIZE {
                    let g = g_start + delta * (i as f32 * inv_len);
                    output[i] = focused_bus[i] + others_bus[i] * g;
                }
            }
        }
        if active {
            let mut energy = 0.0f64;
            let mut clipped = 0u64;
            for sample in output.iter() {
                energy += f64::from(*sample) * f64::from(*sample);
                clipped += u64::from(sample.abs() > 1.0);
            }
            self.mix_level.energy += energy;
            self.mix_level.samples += output.len() as u64;
            self.mix_level.clipped += clipped;
        }
        // Serein: hard limiting bounds simultaneous speakers.
        for sample in output.iter_mut() {
            *sample = sample.clamp(-1.0, 1.0);
        }
        if let Some(clips) = clips_out {
            for sample in clips.iter_mut() {
                *sample = sample.clamp(-1.0, 1.0);
            }
        }
        (active, clips_active)
    }
    /// Mixes 20 ms into `output` (960 samples per channel): two 10 ms blocks of every speaker's NetEq. False when
    /// nobody had anything but muted output.
    fn mix_into(&mut self, output: &mut [f32]) -> bool {
        let channels = self.channels();
        let mut active = false;
        for half in output.chunks_exact_mut(OUTPUT_SIZE * channels) {
            active |= self.mix_10ms(half);
        }
        active
    }
}

#[test]
fn rx_level_holds_silence_bounds_peaks_and_preserves_mute() {
    let mut level = AutoLevel(1.);
    for _ in 0..500 {
        level.update(0.02);
    }
    assert!(level.0 > 2. && level.0 <= 2.5);
    let held = level.0;
    for rms in [0., f32::NAN, f32::INFINITY] {
        level.update(rms);
        assert_eq!(level.0, held);
    }
    for _ in 0..100 {
        level.update(0.7);
    }
    assert!(level.0 < 0.5);
    assert_eq!(level.apply(0.), 0.);
    assert_eq!(level.apply(f32::NAN), 0.);
    assert!(level.apply(100.) <= 1.);
    assert_eq!(level.apply(-100.), -level.apply(100.));
}

fn gain_for(mix: &[(u64, f32, bool)], user: u64) -> f32 {
    match mix.iter().find(|&&(entry_user, _, _)| entry_user == user) {
        Some((_, _, true)) => 0.0,
        Some((_, volume, false)) => volume.clamp(0.0, crate::MAX_USER_GAIN),
        None => 1.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus2::{Application, Channels, Decoder, Encoder};

    fn opus(frequency: f32) -> Vec<u8> {
        let mut encoder = Encoder::new(48_000, Channels::Mono, Application::Voip).unwrap();
        let pcm: Frame = std::array::from_fn(|i| (i as f32 * frequency).sin() * 0.2);
        let mut encoded = [0; 1275];
        let length = encoder.encode_float(&pcm, &mut encoded).unwrap();
        encoded[..length].to_vec()
    }

    #[test]
    fn a_user_can_be_muted_or_turned_down_here() {
        let mut full = Mixer::default();
        let mut half = Mixer::default();
        let mut muted = Mixer::default();
        for mixer in [&mut full, &mut half, &mut muted] {
            mixer.announce(1, 11).unwrap();
            mixer.push(11, 7, 7 * 960, &opus(0.05));
        }
        half.set_table(&[(1, (0.5, false))].into());
        muted.set_table(&[(1, (1.0, true))].into());
        let (a, b, c) = (
            full.pop().unwrap(),
            half.pop().unwrap(),
            muted.pop().unwrap(),
        );
        assert!(a.iter().any(|s| s.abs() > 0.01));
        for i in 0..960 {
            assert!((b[i] - a[i] * 0.5).abs() < 0.0001);
            assert_eq!(c[i], 0.0);
        }
        // The speaking indicator still sees the voice.
        assert_eq!(muted.speaking().count(), 1);
    }

    #[test]
    fn independent_streams_mix_on_one_clock_and_release_on_leave() {
        let mut together = Mixer::default();
        let mut alice = Mixer::default();
        let mut bob = Mixer::default();
        for (user, ssrc, single, frequency) in [(1, 11, &mut alice, 0.03), (2, 22, &mut bob, 0.08)]
        {
            together.announce(user, ssrc).unwrap();
            single.announce(user, ssrc).unwrap();
            // Same sequence from separate SSRCs must never collide or share decoder state.
            let packet = opus(frequency);
            together.push(ssrc, 7, 6720, &packet);
            single.push(ssrc, 7, 6720, &packet);
        }
        assert!(together.announce(3, 11).is_err(), "SSRC owned by user 1");
        let mixed = together.pop().unwrap();
        let a = alice.pop().unwrap();
        let b = bob.pop().unwrap();
        assert!(a.iter().any(|s| s.abs() > 0.01));
        assert!(b.iter().any(|s| s.abs() > 0.01));
        for i in 0..960 {
            assert!((mixed[i] - (a[i] + b[i]).clamp(-1.0, 1.0)).abs() < 0.0001);
        }
        assert_eq!(together.speaking().count(), 2);
        let report = together.report();
        assert_eq!(report.speakers, 2);
        assert_eq!(report.since.packets_received, 2);
        together.remove(1);
        assert_eq!(together.user(11), None);
        assert_eq!(together.report().since.packets_received, 0, "counted once");
        together.clear();
        assert!(together.pop().is_none());
        for user in 3..65 {
            together.announce(user, user as u32 + 100).unwrap();
        }
        assert!(together.announce(65, 165).is_err(), "decoder budget");
    }

    /// The volumes the engine takes are factors, as the desktop client hands its native engine `volume / 100`
    /// (`setOutputVolume`, `setInputVolume`, module 31595): 100 % is 1.0, so the defaults are
    /// unity. A person without a local volume is at 1.0, a muted one at 0, and a factor is held to
    /// 0..[`crate::MAX_USER_GAIN`].
    #[test]
    fn volumes_are_unity_factors_at_the_defaults() {
        let prefs = crate::audio::prefs();
        assert_eq!(prefs.output_gain(), 1.0);
        assert_eq!(prefs.input_gain(), 1.0);
        let mix = [
            (1, 0.5, false),
            (2, 1.0, true),
            (3, 9_999.0, false),
            (4, -1.0, false),
        ];
        assert_eq!(gain_for(&mix, 1), 0.5);
        assert_eq!(gain_for(&mix, 2), 0.0);
        assert_eq!(gain_for(&mix, 3), crate::MAX_USER_GAIN);
        assert_eq!(gain_for(&mix, 4), 0.0);
        assert_eq!(gain_for(&mix, 5), 1.0);
        // A UI sound at 100 % output and its own volume 1 plays at 1; output never boosts it past 1.
        assert_eq!(crate::sound::gain(1.0, 1.0), 1.0);
        assert_eq!(crate::sound::gain(2.0, 1.0), 1.0);
        assert_eq!(crate::sound::gain(0.5, 0.4), 0.2);
    }

    /// One, two or six talkers at default volume: each reaches the mix at its decoded level and the mix is their
    /// plain sum, with no scaling by the number of talkers.
    #[test]
    fn talkers_mix_at_unity_whatever_their_number() {
        let encode = |frequency: f32| {
            let mut encoder = Encoder::new(48_000, Channels::Mono, Application::Voip).unwrap();
            let pcm: Frame = std::array::from_fn(|i| (i as f32 * frequency).sin() * 0.05);
            let mut encoded = [0; 1275];
            let length = encoder.encode_float(&pcm, &mut encoded).unwrap();
            encoded[..length].to_vec()
        };
        let decode = |packet: &[u8]| {
            let mut decoder = Decoder::new(48_000, Channels::Mono).unwrap();
            let mut pcm = [0.0f32; 960];
            decoder.decode_float(packet, &mut pcm, false).unwrap();
            pcm
        };
        let frequencies = [0.021, 0.034, 0.047, 0.059, 0.072, 0.088];
        for count in [1usize, 2, 6] {
            let mut mixer = Mixer::default();
            let mut sum = [0.0f32; 960];
            for (n, frequency) in frequencies.iter().take(count).enumerate() {
                let packet = encode(*frequency);
                let ssrc = 11 + n as u32;
                mixer.announce(n as u64 + 1, ssrc).unwrap();
                mixer.push(ssrc, 7, 6720, &packet);
                for (total, sample) in sum.iter_mut().zip(decode(&packet)) {
                    *total += sample;
                }
            }
            let mixed = mixer.pop().unwrap();
            assert!(sum.iter().any(|s| s.abs() > 0.01));
            assert!(
                sum.iter().all(|s| s.abs() < 1.0),
                "the sum stays clear of the clamp"
            );
            for i in 0..960 {
                assert!(
                    (mixed[i] - sum[i]).abs() < 0.0001,
                    "{count} talkers: sample {i} mixed {} against the sum {}",
                    mixed[i],
                    sum[i]
                );
            }
        }
    }

    #[test]
    fn short_and_long_packets_and_a_lost_one_keep_realtime_ticks() {
        for samples in [240usize, 2880] {
            let mut mixer = Mixer::default();
            mixer.announce(1, 11).unwrap();
            let mut encoder = Encoder::new(48_000, Channels::Mono, Application::Audio).unwrap();
            let mut reference = Decoder::new(48_000, Channels::Mono).unwrap();
            let packets = 2 * 48_000 / samples;
            let mut frames = 0;
            let mut time = 0;
            for sequence in 0..packets {
                let input: Vec<f32> = (0..samples)
                    .map(|i| ((sequence * samples + i) as f32 * 0.037).sin() * 0.2)
                    .collect();
                let mut encoded = [0; 1275];
                let len = encoder.encode_float(&input, &mut encoded).unwrap();
                let mut decoded = vec![0.0; samples];
                assert_eq!(
                    reference
                        .decode_float(&encoded[..len], &mut decoded, false)
                        .unwrap(),
                    samples
                );
                if sequence != 3 {
                    mixer.push(
                        11,
                        sequence as u16,
                        (sequence * samples) as u32,
                        &encoded[..len],
                    );
                }
                // The receiver's clock: one 20 ms frame per 20 ms of sent audio.
                time += samples;
                while time >= 960 {
                    time -= 960;
                    let frame = mixer.pop().expect("one 20 ms frame per playout tick");
                    frames += 1;
                    if frames > 10 {
                        assert!(
                            frame.iter().any(|s| s.abs() > 0.01),
                            "duration {samples}: frame {frames} silent"
                        );
                    }
                }
            }
            assert_eq!(frames, packets * samples / 960);
        }
    }

    /// The same voice decoded to one channel and to two: as loud in each ear, in the recorded clip and on the meter,
    /// at a volume under and over 100 %. The microphone comes as one channel, or as the same samples on both.
    #[test]
    fn a_mono_voice_is_as_loud_in_stereo_as_in_mono() {
        for (channels, volume) in [
            (Channels::Mono, 1.0),
            (Channels::Mono, 1.8),
            (Channels::Stereo, 1.0),
            (Channels::Stereo, 0.4),
        ] {
            let mut encoder = Encoder::new(48_000, channels, Application::Voip).unwrap();
            encoder.set_bitrate(opus2::Bitrate::Bits(64_000)).unwrap();
            let sides = if channels == Channels::Mono { 1 } else { 2 };
            let mut mono = Mixer::default();
            let mut stereo = Mixer::stereo();
            for mixer in [&mut mono, &mut stereo] {
                mixer.announce(1, 11).unwrap();
                mixer.set_user_mix(1, volume, false);
                mixer.set_user_clips(1, true);
            }
            // [mono mix, left, right, mono's clip, stereo's clip, mono's own clip, stereo's own clip]
            let mut energy = [0.0f64; 7];
            let mut add = |at: usize, samples: &mut dyn Iterator<Item = f32>| {
                energy[at] += samples.map(|s| f64::from(s) * f64::from(s)).sum::<f64>();
            };
            for k in 0..50usize {
                let pcm: Vec<f32> = (0..960 * sides)
                    .map(|i| ((k * 960 + i / sides) as f32 * 0.05).sin() * 0.2)
                    .collect();
                let mut encoded = [0; 1275];
                let n = encoder.encode_float(&pcm, &mut encoded).unwrap();
                for half in 0..2 {
                    if half == 0 {
                        mono.push(11, k as u16, (k * 960) as u32, &encoded[..n]);
                        stereo.push(11, k as u16, (k * 960) as u32, &encoded[..n]);
                    }
                    let mut one = [0.0f32; OUTPUT_SIZE];
                    let mut two = [0.0f32; OUTPUT_SIZE * 2];
                    let mut clip = [0.0f32; OUTPUT_SIZE];
                    let mut own = [0.0f32; 960];
                    mono.mix_10ms_with_user_clips(&mut one, Some(&mut clip), half, true, |_, f| {
                        own = *f
                    });
                    add(0, &mut one.into_iter());
                    add(3, &mut clip.into_iter());
                    add(5, &mut own.into_iter());
                    own.fill(0.0);
                    stereo.mix_10ms_with_user_clips(
                        &mut two,
                        Some(&mut clip),
                        half,
                        true,
                        |_, f| own = *f,
                    );
                    add(1, &mut two.into_iter().step_by(2));
                    add(2, &mut two.into_iter().skip(1).step_by(2));
                    add(4, &mut clip.into_iter());
                    add(6, &mut own.into_iter());
                }
            }
            assert!(energy[0] > 10.0);
            for (at, value) in energy.iter().enumerate() {
                let db = 10.0 * (value / energy[0]).log10();
                assert!(
                    db.abs() < 0.05,
                    "{channels:?} at {volume}: level {at} is {db:+.3} dB off"
                );
            }
            let level = |mixer: &Mixer| {
                let mut speakers = Vec::new();
                mixer.snapshot_speakers(&mut speakers);
                speakers[0].audio_level
            };
            assert!((level(&mono) - level(&stereo)).abs() < 0.001);
            let (mono, stereo) = (mono.report().mix.db(), stereo.report().mix.db());
            assert!((mono - stereo).abs() < 0.05, "{mono} against {stereo} dBFS");
        }
    }

    /// A voice with sound on the left only: the clip gets the mean of both sides, once.
    #[test]
    fn a_stereo_voice_is_recorded_as_the_mean_of_its_channels() {
        let mut encoder = Encoder::new(48_000, Channels::Stereo, Application::Audio).unwrap();
        let mut mixer = Mixer::stereo();
        mixer.announce(1, 11).unwrap();
        mixer.set_user_clips(1, true);
        let mut heard = 0.0f32;
        for k in 0..20usize {
            let pcm: crate::Stereo = std::array::from_fn(|i| {
                if i % 2 == 0 {
                    ((k * 960 + i / 2) as f32 * 0.05).sin() * 0.4
                } else {
                    0.0
                }
            });
            let mut encoded = [0; 1275];
            let n = encoder.encode_float(&pcm, &mut encoded).unwrap();
            mixer.push(11, k as u16, (k * 960) as u32, &encoded[..n]);
            let mut played = [0.0f32; 1920];
            let mut own: Option<Frame> = None;
            for (half, out) in played
                .as_chunks_mut::<{ OUTPUT_SIZE * 2 }>()
                .0
                .iter_mut()
                .enumerate()
            {
                let mut clip = [0.0f32; OUTPUT_SIZE];
                mixer.mix_10ms_with_user_clips(out, Some(&mut clip), half, true, |_, f| {
                    own = Some(*f)
                });
                for (pair, sample) in out.as_chunks::<2>().0.iter().zip(clip) {
                    assert!(((pair[0] + pair[1]) * 0.5 - sample).abs() < 1e-6);
                }
            }
            let own = own.expect("a 20 ms frame of the voice alone");
            for (pair, sample) in played.as_chunks::<2>().0.iter().zip(own) {
                assert!(((pair[0] + pair[1]) * 0.5 - sample).abs() < 1e-6);
                heard = heard.max(sample.abs());
            }
        }
        assert!(heard > 0.15, "{heard}");
    }

    #[test]
    fn unconsented_speaker_excluded_until_set_user_clips_allows_them() {
        let mut mixer = Mixer::default();
        mixer.preallocate();
        mixer.announce(1, 11).unwrap();
        mixer.announce(2, 22).unwrap();
        let pkt_a = opus(0.05);
        let pkt_b = opus(0.09);
        for seq in 0..4u16 {
            let ts = u32::from(seq) * 960;
            mixer.push(11, seq, ts, &pkt_a);
            mixer.push(22, seq, ts, &pkt_b);
        }

        let mut out = [0.0f32; OUTPUT_SIZE];
        let mut clips = [0.0f32; OUTPUT_SIZE];
        let mut saw_playback = false;
        for _ in 0..8 {
            let (play_active, clips_active) = mixer.mix_10ms_with_clips(&mut out, Some(&mut clips));
            saw_playback |= play_active;
            assert!(
                !clips_active,
                "unconsented voices must stay out of clip mix"
            );
            assert!(clips.iter().all(|&s| s == 0.0));
        }
        assert!(saw_playback);

        mixer.set_user_clips(1, true);
        let mut solo = Mixer::default();
        solo.announce(1, 11).unwrap();
        for seq in 4..8u16 {
            let ts = u32::from(seq) * 960;
            mixer.push(11, seq, ts, &pkt_a);
            mixer.push(22, seq, ts, &pkt_b);
            solo.push(11, seq, ts, &pkt_a);
        }

        let mut solo_out = [0.0f32; OUTPUT_SIZE];
        let mut saw_clips = false;
        for _ in 0..4 {
            let _ = solo.mix_10ms(&mut solo_out);
            let (_, clips_active) = mixer.mix_10ms_with_clips(&mut out, Some(&mut clips));
            saw_clips |= clips_active;
            if clips_active {
                assert!(clips.iter().any(|&s| s.abs() > 0.001));
                assert!(
                    clips
                        .iter()
                        .zip(out.iter())
                        .any(|(c, o)| (c - o).abs() > 0.001),
                    "unconsented second speaker stays in playback but not clip mix"
                );
            }
        }
        assert!(saw_clips);

        mixer.set_user_clips(1, false);
        let (_, clips_after_revoke) = mixer.mix_10ms_with_clips(&mut out, Some(&mut clips));
        assert!(!clips_after_revoke);
        assert!(clips.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn focus_voice_ducks_others_and_never_ducks_co_focused_speakers() {
        let mut mixer = Mixer::default();
        mixer.preallocate();
        mixer.announce(1, 11).unwrap(); // focused A
        mixer.announce(2, 22).unwrap(); // focused B
        mixer.announce(3, 33).unwrap(); // non-focused C

        let fp = crate::ducking::FocusDuckPrefs::new();
        fp.apply(crate::ducking::FocusVoiceSnapshot {
            duck_db: -18.0,
            release_speed: crate::ducking::FocusReleaseSpeed::Snappy,
            attack_ms: 10.0,
            clarity_boost_db: 0.0,
            speech_threshold: 0.01,
            clear_on_leave: true,
        });
        fp.set_focused_users(&[1, 2]);

        let pkt_a = opus(0.03);
        let pkt_b = opus(0.06);
        let pkt_c = opus(0.11);

        // Baseline: only C speaking (no focused speaking).
        let mut out = [0.0f32; OUTPUT_SIZE];
        let mut rms_c_solo = 0.0f32;
        for seq in 0..8u16 {
            mixer.push(33, seq, u32::from(seq) * 960, &pkt_c);
            let _ = mixer.mix_10ms_inner(&mut out, None, 0, false, |_, _| {}, Some(&fp));
            let _ = mixer.mix_10ms_inner(&mut out, None, 1, false, |_, _| {}, Some(&fp));
            rms_c_solo = crate::ducking::slice_rms(&out);
        }
        assert!(rms_c_solo > 0.05, "C baseline rms={rms_c_solo}");
        assert!(!fp.is_actively_ducking());

        // Compare focused A + B together vs with C added while focused A speaks.
        let mut ref_mixer = Mixer::default();
        ref_mixer.preallocate();
        ref_mixer.announce(1, 11).unwrap();
        ref_mixer.announce(2, 22).unwrap();
        let mut ref_out = [0.0f32; OUTPUT_SIZE];
        let mut c_residual_rms = 0.0f32;
        let mut ref_rms = 0.0f32;
        for seq in 8..24u16 {
            let ts = u32::from(seq) * 960;
            mixer.push(11, seq, ts, &pkt_a);
            mixer.push(22, seq, ts, &pkt_b);
            mixer.push(33, seq, ts, &pkt_c);
            ref_mixer.push(11, seq, ts, &pkt_a);
            ref_mixer.push(22, seq, ts, &pkt_b);
            for half in 0..2 {
                let _ = mixer.mix_10ms_inner(&mut out, None, half, false, |_, _| {}, Some(&fp));
                let _ =
                    ref_mixer.mix_10ms_inner(&mut ref_out, None, half, false, |_, _| {}, Some(&fp));
            }
            let diff: [f32; OUTPUT_SIZE] = std::array::from_fn(|i| out[i] - ref_out[i]);
            c_residual_rms = crate::ducking::slice_rms(&diff);
            ref_rms = crate::ducking::slice_rms(&ref_out);
        }
        assert!(fp.is_actively_ducking());
        assert!(
            ref_rms > 0.08,
            "co-focused speakers must stay loud ({ref_rms})"
        );
        assert!(
            c_residual_rms < rms_c_solo * 0.28,
            "non-focused C must be ducked: residual={c_residual_rms} vs solo={rms_c_solo}"
        );
    }
}
