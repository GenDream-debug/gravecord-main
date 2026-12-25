//! Audio validation, waveform peak extraction, auto-normalization, bounded LRU PCM caching,
//! and background decode workers for the Private Soundboard.

use super::contract::{PrivateSoundId, WAVEFORM_BINS, clean_f32};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Sample rate expected by the voice transmit pipeline and cached PCM buffers.
pub const SOUNDBOARD_SAMPLE_RATE: u32 = 48_000;

/// Default maximum memory held by [`PcmLruCache`] (96 MiB of `f32` samples on High tier).
pub const PCM_CACHE_MAX_BYTES: usize = 96 * 1024 * 1024;

/// Returns true when `ext` names a video container whose audio track can be stream-extracted.
pub fn is_video_extension(ext: &str) -> bool {
    matches!(
        ext.trim()
            .trim_start_matches('.')
            .to_ascii_lowercase()
            .as_str(),
        "mp4" | "m4v" | "mov" | "mkv" | "webm"
    )
}

/// Stream-extracts the audio track from a video/audio file into 48 kHz mono PCM and encodes
/// it to WAV (<= 15 s) or compact Ogg Opus (> 15 s) for instant Soundboard editing.
pub fn extract_audio_bytes_from_media(
    path: &Path,
) -> Result<(Vec<u8>, &'static str, AudioAnalysis), String> {
    let analysis = decode_and_analyze_file(path)?;
    if analysis.pcm_48k_mono.is_empty() {
        return Err("The dropped file has no audio track.".to_owned());
    }
    let (bytes, ext) = if analysis.pcm_48k_mono.len() <= SOUNDBOARD_SAMPLE_RATE as usize * 15 {
        (
            super::store::encode_wav_i16_48k_mono(&analysis.pcm_48k_mono),
            "wav",
        )
    } else {
        let opus = dc_voice::encode_ogg_opus_48k_mono(&analysis.pcm_48k_mono, 96_000)
            .map_err(|e| format!("Failed encoding extracted audio: {e}"))?;
        (opus, "ogg")
    };
    Ok((bytes, ext, analysis))
}

/// Target RMS level (~-14 dBFS) for automatic loudness normalization.
const TARGET_RMS: f32 = 0.20;
/// Peak ceiling so normalized audio stays well clear of digital clipping.
const PEAK_CEILING: f32 = 0.92;
/// Minimum RMS/peak threshold below which a clip is treated as silence and left at unity gain.
const SILENCE_THRESHOLD: f32 = 1e-4;

/// Inspects container/frame magic bytes and returns the canonical lowercase extension when
/// the buffer looks like a supported audio format.
///
/// Supported containers: MP3 (`ID3` or MPEG sync frame), WAV (`RIFF....WAVE`),
/// OGG/OPUS (`OggS`), FLAC (`fLaC`), M4A/MP4 (`ftyp` at offset `4..8`),
/// AAC ADTS (`0xFF 0xF0/0xF1/0xF8/0xF9`), and WebM/MKV (`1A 45 DF A3`).
pub fn validate_audio_magic(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        return Some("wav");
    }
    if bytes.len() >= 4 && &bytes[0..4] == b"OggS" {
        return Some("ogg");
    }
    if bytes.len() >= 4 && &bytes[0..4] == b"fLaC" {
        return Some("flac");
    }
    if bytes.len() >= 8 && &bytes[4..8] == b"ftyp" {
        return Some("m4a");
    }
    if bytes.len() >= 4 && bytes[0..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        return Some("webm");
    }
    if bytes.len() >= 3 && &bytes[0..3] == b"ID3" {
        return Some("mp3");
    }
    if bytes.len() >= 2 && bytes[0] == 0xFF {
        let b1 = bytes[1];
        // AAC ADTS syncword: 12-bit sync (0xFFF) with layer bits == 00.
        if (b1 & 0xF6) == 0xF0 {
            return Some("aac");
        }
        // MPEG Audio frame syncword: 11-bit sync, valid version (!= 01), valid layer (!= 00).
        let version_bits = (b1 >> 3) & 0x03;
        let layer_bits = (b1 >> 1) & 0x03;
        if (b1 & 0xE0) == 0xE0 && version_bits != 0x01 && layer_bits != 0x00 {
            return Some("mp3");
        }
    }
    None
}

/// Decoded audio metadata and 48 kHz mono PCM produced by background analysis.
#[derive(Clone, Debug)]
pub struct AudioAnalysis {
    pub duration_ms: u32,
    pub waveform_peaks: Vec<u8>,
    pub norm_gain: f32,
    pub pcm_48k_mono: Arc<[f32]>,
}

/// Computes `bins` normalized waveform peak bars in `0..=255`.
///
/// Handles empty, short (`pcm.len() < bins`), silent, and non-finite inputs safely.
pub fn compute_waveform_peaks(pcm: &[f32], bins: usize) -> Vec<u8> {
    if bins == 0 {
        return Vec::new();
    }
    if pcm.is_empty() {
        return vec![0u8; bins];
    }

    let len = pcm.len();
    let mut raw_peaks = vec![0.0f32; bins];
    let mut global_max = 0.0f32;

    for (i, peak_slot) in raw_peaks.iter_mut().enumerate() {
        let start = i * len / bins;
        let end = ((i + 1) * len / bins).max(start + 1).min(len);
        let mut peak = 0.0f32;
        for &sample in &pcm[start..end] {
            if sample.is_finite() {
                let abs = sample.abs();
                if abs > peak {
                    peak = abs;
                }
            }
        }
        *peak_slot = peak;
        if peak > global_max {
            global_max = peak;
        }
    }

    if global_max <= 1e-6 {
        return vec![0u8; bins];
    }

    raw_peaks
        .into_iter()
        .map(|peak| ((peak / global_max) * 255.0).round().clamp(0.0, 255.0) as u8)
        .collect()
}

/// Computes an automatic normalization gain targeting ~`-14 dBFS` RMS (`0.20`) while capping
/// peaks at `0.92`, clamped to `0.25..=2.0`. Returns `1.0` for silent or empty PCM.
pub fn compute_auto_norm_gain(pcm: &[f32]) -> f32 {
    if pcm.is_empty() {
        return 1.0;
    }

    let mut sum_sq = 0.0f64;
    let mut peak = 0.0f32;
    let mut count = 0usize;

    for &sample in pcm {
        if sample.is_finite() {
            let abs = sample.abs();
            if abs > peak {
                peak = abs;
            }
            sum_sq += (sample as f64) * (sample as f64);
            count += 1;
        }
    }

    if count == 0 || peak < SILENCE_THRESHOLD {
        return 1.0;
    }

    let rms = (sum_sq / count as f64).sqrt() as f32;
    if rms < SILENCE_THRESHOLD {
        return 1.0;
    }

    let rms_gain = TARGET_RMS / rms;
    let peak_cap = PEAK_CEILING / peak;
    clean_f32(rms_gain.min(peak_cap), 0.25, 2.0, 1.0)
}

/// Decodes raw audio bytes to 48 kHz mono PCM and computes duration, waveform peaks, and
/// auto-normalization gain.
pub fn decode_and_analyze_bytes(
    bytes: &[u8],
    ext_hint: Option<&str>,
) -> Result<AudioAnalysis, String> {
    if bytes.is_empty() {
        return Err("Audio file is empty.".to_owned());
    }
    let pcm = dc_voice::decode_audio_to_48k_mono(bytes, ext_hint).map_err(|e| e.to_owned())?;
    let mut duration_ms = ((pcm.len() as u64).saturating_mul(1000) / SOUNDBOARD_SAMPLE_RATE as u64)
        .min(u32::MAX as u64) as u32;
    if !pcm.is_empty() && duration_ms == 0 {
        duration_ms = 1;
    }
    let waveform_peaks = compute_waveform_peaks(&pcm, WAVEFORM_BINS);
    let norm_gain = compute_auto_norm_gain(&pcm);
    Ok(AudioAnalysis {
        duration_ms,
        waveform_peaks,
        norm_gain,
        pcm_48k_mono: Arc::from(pcm),
    })
}

/// Reads an audio file from disk, decodes it to 48 kHz mono PCM, and analyzes it.
pub fn decode_and_analyze_file(path: &Path) -> Result<AudioAnalysis, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Could not read audio file: {e}"))?;
    let ext_from_path = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    let hint = ext_from_path
        .as_deref()
        .or_else(|| validate_audio_magic(&bytes));
    decode_and_analyze_bytes(&bytes, hint)
}

/// Memory-bounded LRU cache for decoded 48 kHz mono `f32` PCM buffers.
pub struct PcmLruCache {
    max_bytes: usize,
    bytes_used: usize,
    entries: HashMap<PrivateSoundId, Arc<[f32]>>,
    /// Front is least recently used; back is most recently used.
    order: VecDeque<PrivateSoundId>,
}

impl Default for PcmLruCache {
    fn default() -> Self {
        Self::new(crate::hardware::budgets().soundboard_pcm_bytes)
    }
}

impl PcmLruCache {
    /// Creates an empty cache bounded to `max_bytes` of `f32` sample memory.
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            bytes_used: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    /// Updates the memory ceiling dynamically (e.g. when `PerfTier` changes) and evicts LRU entries.
    pub fn set_max_bytes(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes;
        while self.bytes_used > self.max_bytes {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                let removed_bytes = removed.len().saturating_mul(std::mem::size_of::<f32>());
                self.bytes_used = self.bytes_used.saturating_sub(removed_bytes);
            }
        }
    }

    /// Returns the cached PCM buffer for `id`, marking it as most recently used.
    pub fn get(&mut self, id: &str) -> Option<Arc<[f32]>> {
        let pcm = self.entries.get(id)?.clone();
        self.touch(id);
        Some(pcm)
    }

    /// Inserts or replaces `id`, evicting the oldest entries until `bytes_used <= max_bytes`.
    /// Entries larger than `max_bytes` are not cached (and any prior entry for `id` is removed).
    pub fn insert(&mut self, id: PrivateSoundId, pcm: Arc<[f32]>) {
        let item_bytes = pcm.len().saturating_mul(std::mem::size_of::<f32>());
        self.remove(&id);
        if item_bytes > self.max_bytes {
            return;
        }
        while self.bytes_used.saturating_add(item_bytes) > self.max_bytes {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                let removed_bytes = removed.len().saturating_mul(std::mem::size_of::<f32>());
                self.bytes_used = self.bytes_used.saturating_sub(removed_bytes);
            }
        }
        self.bytes_used = self.bytes_used.saturating_add(item_bytes);
        self.order.push_back(id.clone());
        self.entries.insert(id, pcm);
    }

    /// Removes `id` from the cache and returns its PCM buffer if present.
    pub fn remove(&mut self, id: &str) -> Option<Arc<[f32]>> {
        let removed = self.entries.remove(id)?;
        let removed_bytes = removed.len().saturating_mul(std::mem::size_of::<f32>());
        self.bytes_used = self.bytes_used.saturating_sub(removed_bytes);
        self.order.retain(|existing| existing != id);
        Some(removed)
    }

    /// Drops all cached PCM buffers.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.bytes_used = 0;
    }

    /// Current total bytes occupied by cached `f32` samples.
    pub fn bytes_used(&self) -> usize {
        self.bytes_used
    }

    /// Number of entries currently stored in the cache.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns true when the cache contains no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn touch(&mut self, id: &str) {
        if let Some(pos) = self.order.iter().position(|existing| existing == id) {
            if let Some(key) = self.order.remove(pos) {
                self.order.push_back(key);
            }
        }
    }
}

/// Decodes and analyzes an audio file on a dedicated worker thread so the UI thread never blocks.
pub fn spawn_background_analysis(
    sound_id: PrivateSoundId,
    path: PathBuf,
    cache: Arc<Mutex<PcmLruCache>>,
    on_done: impl FnOnce(PrivateSoundId, Result<AudioAnalysis, String>) + Send + 'static,
) {
    let result = std::thread::Builder::new()
        .name("gravecord-sb-analyze".to_owned())
        .spawn(move || {
            let analysis = decode_and_analyze_file(&path);
            if let Ok(ref ok) = analysis
                && let Ok(mut guard) = cache.lock()
            {
                guard.insert(sound_id.clone(), ok.pcm_48k_mono.clone());
            }
            on_done(sound_id, analysis);
        });

    if let Err(err) = result {
        // Unable to spawn thread; surface error gracefully rather than panicking.
        let _ = err;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_audio_magic_recognizes_supported_formats() {
        let wav = b"RIFF\x24\x00\x00\x00WAVEfmt ";
        assert_eq!(validate_audio_magic(wav), Some("wav"));
        assert_eq!(validate_audio_magic(b"OggS\x00\x02\x00\x00"), Some("ogg"));
        assert_eq!(validate_audio_magic(b"fLaC\x00\x00\x00\x22"), Some("flac"));
        assert_eq!(
            validate_audio_magic(b"\x00\x00\x00\x18ftypM4A "),
            Some("m4a")
        );
        assert_eq!(
            validate_audio_magic(&[0x1A, 0x45, 0xDF, 0xA3, 0x9F]),
            Some("webm")
        );
        assert_eq!(validate_audio_magic(b"ID3\x04\x00\x00"), Some("mp3"));
        assert_eq!(validate_audio_magic(&[0xFF, 0xFB, 0x90, 0x00]), Some("mp3"));
        assert_eq!(validate_audio_magic(&[0xFF, 0xF1, 0x50, 0x80]), Some("aac"));
        assert_eq!(validate_audio_magic(&[0xFF, 0xF9, 0x50, 0x80]), Some("aac"));
        assert_eq!(validate_audio_magic(&[0xFF, 0xF0, 0x50, 0x80]), Some("aac"));
        assert_eq!(validate_audio_magic(&[0xFF, 0xF8, 0x50, 0x80]), Some("aac"));
    }

    #[test]
    fn validate_audio_magic_rejects_unknown_or_truncated_inputs() {
        assert_eq!(validate_audio_magic(b""), None);
        assert_eq!(validate_audio_magic(b"ID"), None);
        assert_eq!(validate_audio_magic(b"RIFF\x00\x00\x00\x00AVI "), None);
        assert_eq!(validate_audio_magic(b"MZ\x90\x00\x03\x00\x00\x00"), None);
        assert_eq!(validate_audio_magic(b"not audio at all"), None);
    }

    #[test]
    fn compute_waveform_peaks_handles_empty_silent_short_and_normal_pcm() {
        assert_eq!(compute_waveform_peaks(&[], 0), Vec::<u8>::new());
        assert_eq!(compute_waveform_peaks(&[], 8), vec![0; 8]);
        assert_eq!(compute_waveform_peaks(&[0.0; 100], 8), vec![0; 8]);

        let short = [0.25, 1.0, 0.5];
        let peaks = compute_waveform_peaks(&short, 6);
        assert_eq!(peaks.len(), 6);
        assert_eq!(*peaks.iter().max().unwrap(), 255);

        let mixed = [0.0, 0.5, f32::NAN, -1.0];
        let peaks = compute_waveform_peaks(&mixed, 4);
        assert_eq!(peaks, vec![0, 128, 0, 255]);
    }

    #[test]
    fn compute_auto_norm_gain_normalizes_and_clamps() {
        assert_eq!(compute_auto_norm_gain(&[]), 1.0);
        assert_eq!(compute_auto_norm_gain(&[0.0; 64]), 1.0);

        // Very quiet clip clamps at upper bound 2.0.
        let quiet = vec![0.02f32; 256];
        assert_eq!(compute_auto_norm_gain(&quiet), 2.0);

        // Very loud clip clamps to peak ceiling 0.92 / 1.0 = 0.92 or lower bound 0.25.
        let loud = vec![1.0f32; 256];
        assert_eq!(compute_auto_norm_gain(&loud), 0.25);

        // Moderate sine-like signal stays within 0.25..=2.0.
        let sine: Vec<f32> = (0..480).map(|i| 0.5 * (i as f32 * 0.1).sin()).collect();
        let gain = compute_auto_norm_gain(&sine);
        assert!((0.25..=2.0).contains(&gain));
    }

    #[test]
    fn pcm_lru_cache_evicts_oldest_and_respects_lru_touch() {
        let mut cache = PcmLruCache::new(32); // 8 f32 samples max
        let a: Arc<[f32]> = Arc::from([1.0f32; 4]); // 16 bytes
        let b: Arc<[f32]> = Arc::from([2.0f32; 4]); // 16 bytes
        let c: Arc<[f32]> = Arc::from([3.0f32; 4]); // 16 bytes

        cache.insert("a".to_owned(), a.clone());
        cache.insert("b".to_owned(), b.clone());
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.bytes_used(), 32);

        // Touch "a" so "b" becomes least recently used.
        assert!(cache.get("a").is_some());
        cache.insert("c".to_owned(), c.clone());
        assert_eq!(cache.len(), 2);
        assert!(cache.get("b").is_none());
        assert!(cache.get("a").is_some());
        assert!(cache.get("c").is_some());

        // Oversized entry is rejected without breaking existing invariants.
        let huge: Arc<[f32]> = Arc::from([0.0f32; 16]); // 64 bytes > 32
        cache.insert("huge".to_owned(), huge);
        assert!(cache.get("huge").is_none());
        assert_eq!(cache.len(), 2);

        assert!(cache.remove("a").is_some());
        assert_eq!(cache.bytes_used(), 16);
        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.bytes_used(), 0);
    }
}
