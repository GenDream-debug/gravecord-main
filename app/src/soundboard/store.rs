//! Unlimited local persistence, safe atomic file storage, CRUD helpers, and orphan pruning
//! for the Private Soundboard library.

use super::audio_io::validate_audio_magic;
use super::contract::{
    ACCENT_PALETTE, CALL_EVENTS_DIR_NAME, CallEventSlotKind, CallEventSoundSlot,
    DEFAULT_CATEGORIES, MAX_CALL_EVENT_PCM_SAMPLES, OnlineSoundItem, PRIVATE_SOUNDBOARD_DIR_NAME,
    PRIVATE_SOUNDBOARD_STORAGE_KEY, PrivateSoundEditDraft, PrivateSoundEntry, PrivateSoundLibrary,
    SUPPORTED_AUDIO_EXTENSIONS, is_builtin_category, isolate_library_json, local_sound_identity,
};
use std::collections::HashSet;
use std::io::{Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// Returns `%LOCALAPPDATA%\gravecord\private_soundboard` (or profile/capture equivalent).
pub fn private_soundboard_dir() -> Option<PathBuf> {
    crate::storage::data_dir().map(|d| d.join(PRIVATE_SOUNDBOARD_DIR_NAME))
}

/// Returns `%LOCALAPPDATA%\gravecord\private_soundboard\call_events` (or profile/capture equivalent).
pub fn call_events_dir() -> Option<PathBuf> {
    private_soundboard_dir().map(|d| d.join(CALL_EVENTS_DIR_NAME))
}

/// Safely resolves `call_events_dir/<cached_file>` only when `cached_file` passes [`is_safe_rel_filename`].
pub fn resolve_call_event_path(dir: &Path, cached_file: &str) -> Option<PathBuf> {
    if !is_safe_rel_filename(cached_file) {
        return None;
    }
    Some(dir.join(cached_file))
}

/// Loads the persisted [`PrivateSoundLibrary`] from `storage.json` and sanitizes all fields.
/// Isolates malformed `call_event_sounds` slot data before deserializing so sibling fields are preserved.
/// Also migrates away any legacy `"Search"` category entries once and persists the cleanup.
pub fn load_library() -> PrivateSoundLibrary {
    let mut lib: PrivateSoundLibrary = crate::storage::get(PRIVATE_SOUNDBOARD_STORAGE_KEY)
        .map(isolate_library_json)
        .and_then(|value| serde_json::from_value::<PrivateSoundLibrary>(value).ok())
        .unwrap_or_default();
    let had_legacy_search = lib
        .categories
        .iter()
        .any(|c| c.trim().eq_ignore_ascii_case("Search"))
        || lib
            .sounds
            .iter()
            .any(|s| s.category.trim().eq_ignore_ascii_case("Search"));
    lib.sanitized();
    if had_legacy_search {
        save_library(&lib);
    }
    lib
}

/// Encodes mono 48 kHz `f32` PCM into a compact 16-bit PCM WAV byte buffer for independent call-event snapshots.
pub fn encode_wav_i16_48k_mono(pcm: &[f32]) -> Vec<u8> {
    let sample_rate: u32 = super::audio_io::SOUNDBOARD_SAMPLE_RATE;
    let num_channels: u16 = 1;
    let bits_per_sample: u16 = 16;
    let block_align: u16 = num_channels * (bits_per_sample / 8);
    let byte_rate: u32 = sample_rate * u32::from(block_align);
    let data_bytes = (pcm.len().saturating_mul(2)).min(u32::MAX as usize) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);

    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&num_channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &sample in pcm.iter().take((data_bytes / 2) as usize) {
        let clamped = if sample.is_finite() {
            sample.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let s16 = (clamped * 32_767.0).round().clamp(-32_768.0, 32_767.0) as i16;
        out.extend_from_slice(&s16.to_le_bytes());
    }
    out
}

/// Computes duration in milliseconds from a decoded 48 kHz mono PCM buffer.
fn pcm_duration_ms(pcm: &[f32]) -> u32 {
    if pcm.is_empty() {
        return 0;
    }
    let ms = ((pcm.len() as u64).saturating_mul(1000)
        / u64::from(super::audio_io::SOUNDBOARD_SAMPLE_RATE))
    .min(u32::MAX as u64) as u32;
    ms.max(1)
}

/// Caps decoded PCM to [`MAX_CALL_EVENT_PCM_SAMPLES`] for bounded background preload memory.
fn bound_call_event_pcm(mut pcm: Vec<f32>) -> Arc<[f32]> {
    if pcm.len() > MAX_CALL_EVENT_PCM_SAMPLES {
        pcm.truncate(MAX_CALL_EVENT_PCM_SAMPLES);
    }
    Arc::from(pcm)
}

/// Validates magic bytes and atomically writes a unique call-event audio file inside `dir`.
pub fn write_call_event_bytes_atomic(
    dir: &Path,
    slot: CallEventSlotKind,
    ext: &str,
    bytes: &[u8],
) -> Result<String, String> {
    let Some(magic_ext) = validate_audio_magic(bytes) else {
        return Err("Invalid audio data.".to_owned());
    };
    let final_ext = if magic_ext == "ogg" && ext.eq_ignore_ascii_case("opus") {
        "opus"
    } else {
        magic_ext
    };
    let filename = format!("{}-{}.{}", slot.key(), uuid::Uuid::new_v4(), final_ext);
    if !is_safe_rel_filename(&filename) {
        return Err("Generated invalid cache filename.".to_owned());
    }
    write_bytes_atomic(dir, &filename, bytes)?;
    Ok(filename)
}

/// Removes `cached_file` from `dir` only if it is a safe relative filename and neither slot references it.
pub fn remove_call_event_file_if_unreferenced(
    lib: &PrivateSoundLibrary,
    dir: &Path,
    cached_file: &str,
) -> bool {
    if !is_safe_rel_filename(cached_file) || lib.call_event_sounds.references_file(cached_file) {
        return false;
    }
    let Some(path) = resolve_call_event_path(dir, cached_file) else {
        return false;
    };
    if !path.is_file() {
        return false;
    }
    std::fs::remove_file(path).is_ok()
}

/// Validates, decodes, bounds, and atomically caches an online sound for a call-event slot.
pub fn cache_online_call_event_sound(
    dir: &Path,
    slot: CallEventSlotKind,
    item: &OnlineSoundItem,
    bytes: &[u8],
    ext: &str,
) -> Result<(CallEventSoundSlot, Arc<[f32]>), String> {
    if bytes.is_empty() {
        return Err("Downloaded audio is empty.".to_owned());
    }
    if bytes.len() > super::contract::MAX_ONLINE_DOWNLOAD_BYTES {
        return Err("Audio exceeds 10 MiB limit.".to_owned());
    }
    let Some(magic_ext) = validate_audio_magic(bytes) else {
        return Err("Downloaded response is not valid audio.".to_owned());
    };
    let pcm_raw = dc_voice::decode_audio_to_48k_mono(
        bytes,
        Some(if ext.is_empty() { magic_ext } else { ext }),
    )
    .map_err(|e| e.to_owned())?;
    if pcm_raw.is_empty() {
        return Err("Audio contains no playable samples.".to_owned());
    }
    let duration_ms = pcm_duration_ms(&pcm_raw);
    let pcm = bound_call_event_pcm(pcm_raw);
    let cached_file = write_call_event_bytes_atomic(dir, slot, ext, bytes)?;
    // Never persist short-lived signed URLs or endpoints.
    let source_url = if item.signed_url_endpoint.is_none() && !item.audio_url.trim().is_empty() {
        Some(item.audio_url.clone())
    } else {
        None
    };
    let mut cfg = CallEventSoundSlot {
        enabled: true,
        sound_id: Some(item.fingerprint()),
        title: item.title.clone(),
        source_url,
        cached_file: Some(cached_file),
        duration_ms,
        gain: 1.0,
    };
    cfg.sanitized();
    Ok((cfg, pcm))
}

/// Caches an independent snapshot of a local My Sounds entry honoring trim, fades, and effective gain.
/// Plays once even if the source loops; leaves the source file untouched; avoids double gain/norm.
pub fn cache_private_call_event_snapshot(
    dir: &Path,
    private_dir: &Path,
    slot: CallEventSlotKind,
    entry: &PrivateSoundEntry,
) -> Result<(CallEventSoundSlot, Arc<[f32]>), String> {
    let src_path = resolve_sound_path(private_dir, entry)
        .ok_or_else(|| "Invalid source sound path.".to_owned())?;
    let analysis = super::audio_io::decode_and_analyze_file(&src_path)?;
    let spec = dc_voice::SoundboardPlaySpec {
        sound_id: entry.id.clone(),
        name: entry.name.clone(),
        trim_start_ms: entry.trim_start_ms,
        trim_end_ms: entry.trim_end_ms,
        fade_in_ms: entry.fade_in_ms,
        fade_out_ms: entry.fade_out_ms,
        gain: entry.effective_gain(),
        loop_enabled: false,
        mix_mode: dc_voice::SoundboardMixMode::Replace,
    };
    let rendered = dc_voice::render_trimmed_pcm(&analysis.pcm_48k_mono, &spec);
    if rendered.is_empty() {
        return Err("Selected audio trim is empty.".to_owned());
    }
    let duration_ms = pcm_duration_ms(&rendered);
    // Use lossless PCM WAV for short clips (<= 15 s) and compact Ogg Opus for longer clips.
    let (bytes, ext) = if rendered.len() <= super::audio_io::SOUNDBOARD_SAMPLE_RATE as usize * 15 {
        (encode_wav_i16_48k_mono(&rendered), "wav")
    } else {
        let opus = dc_voice::encode_ogg_opus_48k_mono(&rendered, 96_000)
            .map_err(|e| format!("Could not encode snapshot: {e}"))?;
        (opus, "ogg")
    };
    let cached_file = write_call_event_bytes_atomic(dir, slot, ext, &bytes)?;
    let pcm = bound_call_event_pcm(rendered);
    let mut cfg = CallEventSoundSlot {
        enabled: true,
        sound_id: Some(local_sound_identity(&entry.id)),
        title: entry.name.clone(),
        source_url: None,
        cached_file: Some(cached_file),
        duration_ms,
        // Effective gain and auto-normalization are already baked into the snapshot.
        gain: 1.0,
    };
    cfg.sanitized();
    Ok((cfg, pcm))
}

/// Loads and decodes a cached call-event audio file from `dir` without touching the network.
pub fn load_call_event_pcm(dir: &Path, slot: &CallEventSoundSlot) -> Result<Arc<[f32]>, String> {
    let filename = slot
        .cached_file
        .as_deref()
        .ok_or_else(|| "No cached call-event file.".to_owned())?;
    let path = resolve_call_event_path(dir, filename)
        .ok_or_else(|| "Unsafe call-event cache path.".to_owned())?;
    let bytes = std::fs::read(&path).map_err(|e| format!("Could not read cached sound: {e}"))?;
    let ext = path.extension().and_then(|e| e.to_str());
    let pcm_raw = dc_voice::decode_audio_to_48k_mono(&bytes, ext).map_err(|e| e.to_owned())?;
    if pcm_raw.is_empty() {
        return Err("Cached audio is empty.".to_owned());
    }
    Ok(bound_call_event_pcm(pcm_raw))
}

/// Persists `lib` into `storage.json` under [`PRIVATE_SOUNDBOARD_STORAGE_KEY`].
pub fn save_library(lib: &PrivateSoundLibrary) {
    if let Ok(value) = serde_json::to_value(lib) {
        crate::storage::set(PRIVATE_SOUNDBOARD_STORAGE_KEY, value);
    }
}

/// Returns true only when `rel` is a single safe filename with no directory traversal,
/// separators, drive colons, or NUL bytes.
pub fn is_safe_rel_filename(rel: &str) -> bool {
    if rel.is_empty()
        || rel == "."
        || rel == ".."
        || rel.contains('/')
        || rel.contains('\\')
        || rel.contains(':')
        || rel.contains('\0')
        || rel.contains("..")
    {
        return false;
    }
    let mut comps = Path::new(rel).components();
    matches!(comps.next(), Some(Component::Normal(name)) if name == rel) && comps.next().is_none()
}

/// Safely resolves `dir/<entry.file_rel_path>` only if `entry.file_rel_path` passes
/// [`is_safe_rel_filename`].
pub fn resolve_sound_path(dir: &Path, entry: &PrivateSoundEntry) -> Option<PathBuf> {
    if !is_safe_rel_filename(&entry.file_rel_path) {
        return None;
    }
    Some(dir.join(&entry.file_rel_path))
}

fn is_supported_ext(ext: &str) -> bool {
    SUPPORTED_AUDIO_EXTENSIONS
        .iter()
        .any(|supported| supported.eq_ignore_ascii_case(ext))
}

fn now_unix_secs() -> u64 {
    chrono::Utc::now().timestamp().max(0) as u64
}

fn write_bytes_atomic(dir: &Path, dest_name: &str, bytes: &[u8]) -> Result<(), String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("Could not create private soundboard folder: {e}"))?;
    let dest = dir.join(dest_name);
    let tmp = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, &dest)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("Could not save audio file: {err}"));
    }
    Ok(())
}

fn copy_file_atomic(src: &Path, dir: &Path, dest_name: &str) -> Result<(), String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("Could not create private soundboard folder: {e}"))?;
    let dest = dir.join(dest_name);
    let tmp = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));

    let copy_res = (|| -> Result<(), std::io::Error> {
        let mut reader = std::fs::File::open(src)?;
        let mut writer = std::fs::File::create(&tmp)?;
        std::io::copy(&mut reader, &mut writer)?;
        writer.flush()?;
        writer.sync_all()?;
        drop(writer);
        std::fs::rename(&tmp, &dest)?;
        Ok(())
    })();

    if let Err(err) = copy_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("Could not copy audio file: {err}"));
    }
    Ok(())
}

fn choose_extension(
    magic_ext: Option<&'static str>,
    hint_ext: Option<&str>,
) -> Result<String, String> {
    if let Some(magic) = magic_ext {
        if magic == "ogg" && hint_ext.is_some_and(|e| e.eq_ignore_ascii_case("opus")) {
            return Ok("opus".to_owned());
        }
        return Ok(magic.to_owned());
    }
    if let Some(hint) = hint_ext {
        let lower = hint.to_ascii_lowercase();
        if is_supported_ext(&lower) {
            return Ok(lower);
        }
    }
    Err("Unsupported audio file format.".to_owned())
}

/// Imports an audio file from disk into `dir` using an atomic copy so deleting the original
/// file never breaks the entry. No count or duration limits are enforced.
pub fn import_audio_file(
    lib: &mut PrivateSoundLibrary,
    dir: &Path,
    src_path: &Path,
    category: Option<&str>,
) -> Result<PrivateSoundEntry, String> {
    if !src_path.is_file() {
        return Err("Selected path is not a valid file.".to_owned());
    }

    if src_path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gcsound"))
    {
        let limit = super::contract::MAX_SHARE_DOWNLOAD_BYTES + 65_536 + 64;
        let mut bytes = Vec::new();
        std::fs::File::open(src_path)
            .and_then(|file| file.take(limit as u64 + 1).read_to_end(&mut bytes))
            .map_err(|e| format!("Could not read sound bundle: {e}"))?;
        if bytes.len() > limit {
            return Err("Sound bundle is too large.".into());
        }
        let (payload, audio, ext) = super::share::import_gcsound_bundle(&bytes)?;
        let mut entry = super::share::payload_to_entry(&payload, None);
        if let Some(category) = category {
            entry.category = category.to_owned();
        }
        return import_audio_bytes(lib, dir, &audio, ext, entry);
    }

    if src_path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gcpack"))
    {
        let (pack_cat, imported, skipped) =
            super::pack::import_gcpack_file(lib, dir, src_path, None)?;
        if let Some(last) = lib
            .sounds
            .iter()
            .rev()
            .find(|s| s.category.eq_ignore_ascii_case(&pack_cat))
            .cloned()
        {
            return Ok(last);
        }
        return Err(format!(
            "Sound pack '{pack_cat}' imported {imported} sounds ({skipped} duplicates skipped)."
        ));
    }

    if src_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(super::audio_io::is_video_extension)
    {
        let (audio_bytes, out_ext, analysis) =
            super::audio_io::extract_audio_bytes_from_media(src_path)?;
        let name = src_path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Extracted Clip")
            .to_owned();
        let resolved_category = category
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| lib.categories.first().map(String::as_str))
            .unwrap_or(DEFAULT_CATEGORIES[0])
            .to_owned();
        let template = PrivateSoundEntry {
            name,
            category: resolved_category,
            duration_ms: analysis.duration_ms,
            waveform_peaks: analysis.waveform_peaks,
            norm_gain: analysis.norm_gain,
            ..PrivateSoundEntry::default()
        };
        return import_audio_bytes(lib, dir, &audio_bytes, out_ext, template);
    }

    let mut head = [0u8; 64];
    let head_len = {
        let mut file =
            std::fs::File::open(src_path).map_err(|e| format!("Could not open audio file: {e}"))?;
        file.read(&mut head)
            .map_err(|e| format!("Could not read audio header: {e}"))?
    };

    let src_ext = src_path.extension().and_then(|e| e.to_str());
    let ext = choose_extension(validate_audio_magic(&head[..head_len]), src_ext)?;

    let id = uuid::Uuid::new_v4().to_string();
    let file_rel_path = format!("{id}.{ext}");
    copy_file_atomic(src_path, dir, &file_rel_path)?;

    let name = src_path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Untitled Sound")
        .to_owned();

    let resolved_category = category
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| lib.categories.first().map(String::as_str))
        .unwrap_or(DEFAULT_CATEGORIES[0])
        .to_owned();

    let accent_color = ACCENT_PALETTE[lib.sounds.len() % ACCENT_PALETTE.len()];

    let mut entry = PrivateSoundEntry {
        id,
        name,
        accent_color,
        category: resolved_category,
        file_rel_path,
        created_at: now_unix_secs(),
        ..PrivateSoundEntry::default()
    };
    entry.sanitized();
    lib.sounds.push(entry.clone());
    Ok(entry)
}

/// Saves a freshly recorded Ogg Opus microphone clip atomically into `lib` and returns the
/// new entry with duration, waveform peaks, and auto-normalization pre-computed.
pub fn import_recorded_clip(
    lib: &mut PrivateSoundLibrary,
    dir: &Path,
    ogg_bytes: &[u8],
    category: Option<&str>,
    name: Option<&str>,
) -> Result<PrivateSoundEntry, String> {
    let analysis = super::audio_io::decode_and_analyze_bytes(ogg_bytes, Some("ogg"))?;
    let resolved_category = category
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| lib.categories.first().map(String::as_str))
        .unwrap_or(DEFAULT_CATEGORIES[0])
        .to_owned();
    let clip_name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Mic Clip {}", lib.sounds.len() + 1));
    let template = PrivateSoundEntry {
        name: clip_name,
        emoji: Some("🎙".to_owned()),
        category: resolved_category,
        duration_ms: analysis.duration_ms,
        waveform_peaks: analysis.waveform_peaks,
        norm_gain: analysis.norm_gain,
        ..PrivateSoundEntry::default()
    };
    import_audio_bytes(lib, dir, ogg_bytes, "ogg", template)
}

/// Validates magic bytes, writes `bytes` atomically into `dir`, assigns a fresh `id`,
/// `file_rel_path`, and `created_at` on `entry_template`, and appends it to `lib`.
pub fn import_audio_bytes(
    lib: &mut PrivateSoundLibrary,
    dir: &Path,
    bytes: &[u8],
    ext: &str,
    mut entry_template: PrivateSoundEntry,
) -> Result<PrivateSoundEntry, String> {
    let Some(magic_ext) = validate_audio_magic(bytes) else {
        return Err("Unsupported or invalid audio data.".to_owned());
    };
    let final_ext = if magic_ext == "ogg" && ext.eq_ignore_ascii_case("opus") {
        "opus"
    } else {
        magic_ext
    };

    let id = uuid::Uuid::new_v4().to_string();
    let file_rel_path = format!("{id}.{final_ext}");
    write_bytes_atomic(dir, &file_rel_path, bytes)?;

    entry_template.id = id;
    entry_template.file_rel_path = file_rel_path;
    entry_template.created_at = now_unix_secs();
    if entry_template.accent_color & 0x00FF_FFFF == 0 {
        entry_template.accent_color = ACCENT_PALETTE[lib.sounds.len() % ACCENT_PALETTE.len()];
    }
    entry_template.sanitized();
    lib.sounds.push(entry_template.clone());
    Ok(entry_template)
}

/// Applies an edit draft to an existing sound entry and returns the updated clone.
pub fn apply_edit(
    lib: &mut PrivateSoundLibrary,
    draft: &PrivateSoundEditDraft,
) -> Option<PrivateSoundEntry> {
    let entry = lib.find_mut(&draft.id)?;
    entry.name = draft.name.clone();
    entry.emoji = draft.emoji.clone();
    entry.accent_color = draft.accent_color;
    entry.category = draft.category.clone();
    entry.trim_start_ms = draft.trim_start_ms;
    entry.trim_end_ms = draft.trim_end_ms;
    entry.fade_in_ms = draft.fade_in_ms;
    entry.fade_out_ms = draft.fade_out_ms;
    entry.gain = draft.gain;
    entry.auto_normalize = draft.auto_normalize;
    entry.loop_enabled = draft.loop_enabled;
    entry.hotkey = draft.hotkey.clone();
    entry.sanitized();
    Some(entry.clone())
}

/// Removes a sound entry from `lib` and deletes only its validated file inside `dir`.
pub fn delete_sound(
    lib: &mut PrivateSoundLibrary,
    dir: &Path,
    id: &str,
) -> Option<PrivateSoundEntry> {
    let idx = lib.sounds.iter().position(|s| s.id == id)?;
    let removed = lib.sounds.remove(idx);
    if let Some(path) = resolve_sound_path(dir, &removed) {
        let _ = std::fs::remove_file(path);
    }
    Some(removed)
}

/// Duplicates an existing sound entry and its backing audio file with a fresh UUID,
/// `" (Copy)"` appended to its name, and its hotkey cleared to avoid conflicts.
pub fn duplicate_sound(
    lib: &mut PrivateSoundLibrary,
    dir: &Path,
    id: &str,
) -> Result<PrivateSoundEntry, String> {
    let source = lib
        .find(id)
        .cloned()
        .ok_or_else(|| "Sound not found.".to_owned())?;
    let src_path = resolve_sound_path(dir, &source)
        .ok_or_else(|| "Sound has an invalid file path.".to_owned())?;
    if !src_path.is_file() {
        return Err("Original audio file is missing.".to_owned());
    }

    let ext = Path::new(&source.file_rel_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .filter(|e| is_supported_ext(e))
        .unwrap_or_else(|| "mp3".to_owned());

    let new_id = uuid::Uuid::new_v4().to_string();
    let new_rel = format!("{new_id}.{ext}");
    copy_file_atomic(&src_path, dir, &new_rel)?;

    let suffix = " (Copy)";
    let max_base_chars = 64usize.saturating_sub(suffix.chars().count());
    let base_name: String = source.name.chars().take(max_base_chars).collect();

    let mut copy = source;
    copy.id = new_id;
    copy.name = format!("{base_name}{suffix}");
    copy.file_rel_path = new_rel;
    copy.hotkey = None;
    copy.created_at = now_unix_secs();
    copy.sanitized();
    lib.sounds.push(copy.clone());
    Ok(copy)
}

/// Toggles the favorite flag for `id` and returns the new state.
pub fn toggle_favorite(lib: &mut PrivateSoundLibrary, id: &str) -> Option<bool> {
    let entry = lib.find_mut(id)?;
    entry.favorite = !entry.favorite;
    Some(entry.favorite)
}

/// Moves `id` into `category`. Returns false if the sound does not exist or category is empty.
pub fn move_category(lib: &mut PrivateSoundLibrary, id: &str, category: &str) -> bool {
    let clean: String = category.trim().chars().take(32).collect();
    if clean.is_empty() || clean.eq_ignore_ascii_case("All") {
        return false;
    }
    let Some(entry) = lib.find_mut(id) else {
        return false;
    };
    entry.category = clean;
    entry.sanitized();
    true
}

/// Adds a new category to `lib.categories` if non-empty, not `"All"`, and not a duplicate
/// (case-insensitive). Returns the stored category name.
pub fn add_category(lib: &mut PrivateSoundLibrary, name: &str) -> Option<String> {
    let clean: String = name.trim().chars().take(32).collect();
    if clean.is_empty()
        || clean.eq_ignore_ascii_case("All")
        || lib
            .categories
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&clean))
    {
        return None;
    }
    lib.categories.push(clean.clone());
    Some(clean)
}

/// Removes a user-created custom category from `lib.categories` and reassigns any sounds in it
/// to [`DEFAULT_CATEGORIES`]`[0]` (`"Memes"`) without deleting the sounds.
/// Built-in categories are protected and always return `false`.
pub fn delete_category(lib: &mut PrivateSoundLibrary, name: &str) -> bool {
    let clean = name.trim();
    if clean.is_empty() || is_builtin_category(clean) {
        return false;
    }
    let before = lib.categories.len();
    lib.categories
        .retain(|existing| !existing.eq_ignore_ascii_case(clean));
    let removed_cat = lib.categories.len() != before;
    let fallback = DEFAULT_CATEGORIES[0].to_owned();
    let mut reassigned_any = false;
    for sound in &mut lib.sounds {
        if sound.category.trim().eq_ignore_ascii_case(clean) {
            sound.category = fallback.clone();
            reassigned_any = true;
        }
    }
    removed_cat || reassigned_any
}

/// Renames a user-created custom category, merging cleanly into an existing target category
/// if the new name matches one case-insensitively. Built-in categories are protected.
pub fn rename_category(
    lib: &mut PrivateSoundLibrary,
    old_name: &str,
    new_name: &str,
) -> Option<String> {
    let old_clean = old_name.trim();
    let new_clean: String = new_name.trim().chars().take(32).collect();
    if old_clean.is_empty()
        || is_builtin_category(old_clean)
        || new_clean.is_empty()
        || new_clean.eq_ignore_ascii_case("All")
        || new_clean.eq_ignore_ascii_case("Search")
        || new_clean.eq_ignore_ascii_case("Trending")
    {
        return None;
    }
    let existing_target = lib
        .categories
        .iter()
        .find(|c| c.eq_ignore_ascii_case(&new_clean) && !c.eq_ignore_ascii_case(old_clean))
        .cloned();
    let target = if let Some(existing) = existing_target {
        lib.categories
            .retain(|c| !c.eq_ignore_ascii_case(old_clean));
        existing
    } else if let Some(pos) = lib
        .categories
        .iter()
        .position(|c| c.eq_ignore_ascii_case(old_clean))
    {
        lib.categories[pos] = new_clean.clone();
        new_clean
    } else {
        lib.categories.push(new_clean.clone());
        new_clean
    };
    for sound in &mut lib.sounds {
        if sound.category.trim().eq_ignore_ascii_case(old_clean) {
            sound.category = target.clone();
        }
    }
    Some(target)
}

/// Finds an existing sound entry matching `source_fingerprint`.
pub fn find_by_fingerprint<'a>(
    lib: &'a PrivateSoundLibrary,
    fingerprint: &str,
) -> Option<&'a PrivateSoundEntry> {
    lib.sounds
        .iter()
        .find(|s| s.source_fingerprint.as_deref() == Some(fingerprint))
}

/// Saves a downloaded [`OnlineSoundItem`] into the local Private Soundboard library.
///
/// Returns `Ok((existing, false))` if an entry with the same `item.fingerprint()` already exists,
/// otherwise writes the audio atomically, applies optional [`super::audio_io::AudioAnalysis`]
/// metadata, and returns `Ok((entry, true))`.
pub fn save_online_sound_to_library(
    lib: &mut PrivateSoundLibrary,
    dir: &Path,
    item: &OnlineSoundItem,
    bytes: &[u8],
    ext: &str,
    analysis: Option<&super::audio_io::AudioAnalysis>,
) -> Result<(PrivateSoundEntry, bool), String> {
    let fingerprint = item.fingerprint();
    if let Some(existing) = find_by_fingerprint(lib, &fingerprint) {
        return Ok((existing.clone(), false));
    }

    let raw_cat = item.category.trim();
    let mapped_cat: String = if raw_cat.is_empty()
        || raw_cat.eq_ignore_ascii_case("Search")
        || raw_cat.eq_ignore_ascii_case("Trending")
        || raw_cat.eq_ignore_ascii_case("All")
    {
        "Memes".to_owned()
    } else {
        raw_cat.chars().take(32).collect()
    };

    let category = if let Some(existing) = lib
        .categories
        .iter()
        .find(|c| c.eq_ignore_ascii_case(&mapped_cat))
    {
        existing.clone()
    } else {
        add_category(lib, &mapped_cat).unwrap_or_else(|| "Memes".to_owned())
    };

    let mut template = PrivateSoundEntry {
        name: item.title.clone(),
        accent_color: item.accent_color,
        category,
        source_fingerprint: Some(fingerprint),
        ..PrivateSoundEntry::default()
    };

    let fallback_analysis = if analysis.is_none() {
        super::audio_io::decode_and_analyze_bytes(bytes, Some(ext)).ok()
    } else {
        None
    };
    if let Some(a) = analysis.or(fallback_analysis.as_ref()) {
        template.duration_ms = a.duration_ms;
        template.waveform_peaks = a.waveform_peaks.clone();
        template.norm_gain = a.norm_gain;
    }

    let entry = import_audio_bytes(lib, dir, bytes, ext, template)?;
    Ok((entry, true))
}

/// Move old unreferenced app-generated audio to a unique recovery directory.
/// Never touch recent imports, arbitrary user files or existing recovery folders.
pub fn archive_orphans(lib: &PrivateSoundLibrary, dir: &Path) -> usize {
    let recovery = dir.join(format!("recovered-{}", uuid::Uuid::new_v4()));
    let mut created = false;
    visit_orphans(lib, dir, |path| {
        if !path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| uuid::Uuid::parse_str(s).is_ok())
        {
            return false;
        }
        let Some(age) = path
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|time| time.elapsed().ok())
        else {
            return false;
        };
        if age.as_secs() < 86_400 {
            return false;
        }
        let Some(name) = path.file_name() else {
            return false;
        };
        if !created {
            if std::fs::create_dir(&recovery).is_err() {
                return false;
            }
            created = true;
        }
        std::fs::rename(path, recovery.join(name)).is_ok()
    })
}

pub fn prune_orphan_files(lib: &PrivateSoundLibrary, dir: &Path) -> usize {
    visit_orphans(lib, dir, |path| std::fs::remove_file(path).is_ok())
}

fn visit_orphans(
    lib: &PrivateSoundLibrary,
    dir: &Path,
    mut visit: impl FnMut(&Path) -> bool,
) -> usize {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return 0;
    };
    let referenced: HashSet<String> = lib
        .sounds
        .iter()
        .filter(|s| is_safe_rel_filename(&s.file_rel_path))
        .map(|s| s.file_rel_path.to_ascii_lowercase())
        .collect();

    let mut removed = 0usize;
    for entry in read_dir.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            continue;
        };
        if !is_safe_rel_filename(name_str) {
            continue;
        }
        if referenced.contains(&name_str.to_ascii_lowercase()) {
            continue;
        }
        let Some(ext) = Path::new(name_str).extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !is_supported_ext(ext) {
            continue;
        }
        if visit(&entry.path()) {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gc-sb-store-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const FAKE_WAV: &[u8] = b"RIFF\x24\x00\x00\x00WAVEfmt \x10\x00\x00\x00";
    const FAKE_OGG: &[u8] = b"OggS\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00";

    #[test]
    fn is_safe_rel_filename_blocks_traversal_and_separators() {
        assert!(is_safe_rel_filename("abc-123.mp3"));
        assert!(is_safe_rel_filename("clip.opus"));
        assert!(!is_safe_rel_filename(""));
        assert!(!is_safe_rel_filename("."));
        assert!(!is_safe_rel_filename(".."));
        assert!(!is_safe_rel_filename("../secret.mp3"));
        assert!(!is_safe_rel_filename("sub/clip.mp3"));
        assert!(!is_safe_rel_filename("sub\\clip.mp3"));
        assert!(!is_safe_rel_filename("C:clip.mp3"));
        assert!(!is_safe_rel_filename("clip\0.mp3"));
        assert!(!is_safe_rel_filename("a..b.mp3"));
    }

    #[test]
    fn import_file_copies_independently_and_survives_source_deletion() {
        let root = temp_dir("import-file");
        let src_dir = root.join("downloads");
        let lib_dir = root.join("private_soundboard");
        std::fs::create_dir_all(&src_dir).unwrap();
        let src = src_dir.join("airhorn.wav");
        std::fs::write(&src, FAKE_WAV).unwrap();

        let mut lib = PrivateSoundLibrary::default();
        let entry = import_audio_file(&mut lib, &lib_dir, &src, Some("Memes")).unwrap();
        assert_eq!(entry.name, "airhorn");
        assert_eq!(entry.category, "Memes");
        assert!(entry.file_rel_path.ends_with(".wav"));
        assert!(is_safe_rel_filename(&entry.file_rel_path));
        assert_eq!(lib.sounds.len(), 1);

        // Deleting original source file must leave managed copy intact.
        std::fs::remove_file(&src).unwrap();
        let managed = resolve_sound_path(&lib_dir, &entry).unwrap();
        assert_eq!(std::fs::read(managed).unwrap(), FAKE_WAV);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn import_audio_bytes_validates_magic_and_preserves_opus() {
        let dir = temp_dir("import-bytes");
        let mut lib = PrivateSoundLibrary::default();

        assert!(
            import_audio_bytes(
                &mut lib,
                &dir,
                b"not audio",
                "mp3",
                PrivateSoundEntry::default()
            )
            .is_err()
        );

        let template = PrivateSoundEntry {
            name: "Friend Clip".to_owned(),
            ..PrivateSoundEntry::default()
        };
        let entry = import_audio_bytes(&mut lib, &dir, FAKE_OGG, "opus", template).unwrap();
        assert!(entry.file_rel_path.ends_with(".opus"));
        assert!(resolve_sound_path(&dir, &entry).unwrap().is_file());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crud_duplicate_edit_favorite_category_and_delete() {
        let dir = temp_dir("crud");
        let mut lib = PrivateSoundLibrary::default();
        let entry = import_audio_bytes(
            &mut lib,
            &dir,
            FAKE_WAV,
            "wav",
            PrivateSoundEntry {
                name: "Boom".to_owned(),
                hotkey: Some(vec![[0, 0x61, 0]]),
                ..PrivateSoundEntry::default()
            },
        )
        .unwrap();

        let copy = duplicate_sound(&mut lib, &dir, &entry.id).unwrap();
        assert_ne!(copy.id, entry.id);
        assert_eq!(copy.name, "Boom (Copy)");
        assert_eq!(copy.hotkey, None);
        assert!(resolve_sound_path(&dir, &copy).unwrap().is_file());

        let draft = PrivateSoundEditDraft {
            id: entry.id.clone(),
            name: "Big Boom".to_owned(),
            emoji: Some("💥".to_owned()),
            accent_color: 0xED4245,
            category: "Clips".to_owned(),
            trim_start_ms: 0,
            trim_end_ms: None,
            fade_in_ms: 10,
            fade_out_ms: 20,
            gain: 1.2,
            auto_normalize: true,
            loop_enabled: true,
            hotkey: Some(vec![[0, 0x62, 0]]),
        };
        let edited = apply_edit(&mut lib, &draft).unwrap();
        assert_eq!(edited.name, "Big Boom");
        assert!(edited.loop_enabled);

        assert_eq!(toggle_favorite(&mut lib, &entry.id), Some(true));
        assert_eq!(add_category(&mut lib, "All"), None);
        assert_eq!(add_category(&mut lib, "memes"), None);
        assert_eq!(add_category(&mut lib, "Gaming"), Some("Gaming".to_owned()));
        assert!(move_category(&mut lib, &entry.id, "Gaming"));
        assert_eq!(lib.find(&entry.id).unwrap().category, "Gaming");

        let deleted = delete_sound(&mut lib, &dir, &entry.id).unwrap();
        assert!(!resolve_sound_path(&dir, &deleted).unwrap().exists());
        assert!(resolve_sound_path(&dir, &copy).unwrap().exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bundle_file_import_preserves_metadata_and_allocates_fresh_id() {
        let dir = temp_dir("bundle");
        let original = PrivateSoundEntry {
            id: "original".to_owned(),
            name: "Chime".to_owned(),
            ..Default::default()
        };
        let path = dir.join("sound.GCSOUND");
        let bytes = crate::soundboard::share::export_gcsound_bundle(&original, FAKE_OGG).unwrap();
        std::fs::write(&path, bytes).unwrap();
        let mut library = PrivateSoundLibrary::default();
        let added = import_audio_file(&mut library, &dir, &path, None).unwrap();
        assert_ne!(added.id, original.id);
        assert_eq!(added.name, original.name);
        assert_eq!(
            std::fs::read(dir.join(added.file_rel_path)).unwrap(),
            FAKE_OGG
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn archive_orphans_preserves_new_imports_and_user_files() {
        let dir = temp_dir("archive");
        let recent = dir.join(format!("{}.ogg", uuid::Uuid::new_v4()));
        std::fs::write(&recent, b"OggS").unwrap();
        std::fs::write(dir.join("manual.wav"), b"RIFF").unwrap();
        assert_eq!(archive_orphans(&PrivateSoundLibrary::default(), &dir), 0);
        assert!(recent.exists() && dir.join("manual.wav").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn prune_orphan_files_only_removes_unreferenced_audio_files() {
        let dir = temp_dir("prune");
        let mut lib = PrivateSoundLibrary::default();
        let kept = import_audio_bytes(
            &mut lib,
            &dir,
            FAKE_WAV,
            "wav",
            PrivateSoundEntry::default(),
        )
        .unwrap();

        let orphan = dir.join("orphan.mp3");
        std::fs::write(&orphan, b"ID3\x03\x00").unwrap();
        let notes = dir.join("notes.txt");
        std::fs::write(&notes, b"keep me").unwrap();
        let subdir = dir.join("nested");
        std::fs::create_dir_all(&subdir).unwrap();
        let nested_audio = subdir.join("inside.wav");
        std::fs::write(&nested_audio, FAKE_WAV).unwrap();

        assert_eq!(prune_orphan_files(&lib, &dir), 1);
        assert!(!orphan.exists());
        assert!(notes.exists());
        assert!(nested_audio.exists());
        assert!(resolve_sound_path(&dir, &kept).unwrap().exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_online_sound_to_library_deduplicates_maps_category_and_applies_analysis() {
        let dir = temp_dir("online-save");
        let mut lib = PrivateSoundLibrary::default();
        let item = OnlineSoundItem {
            id: "mi:vine-boom-123".to_owned(),
            provider: super::super::contract::OnlineProviderKind::MyInstants,
            title: "Vine Boom".to_owned(),
            category: "Trending".to_owned(),
            author: None,
            accent_color: 0xEB459E,
            audio_url: "https://www.myinstants.com/media/sounds/vine-boom.mp3".to_owned(),
            signed_url_endpoint: None,
            plays: None,
            duration_ms: None,
        };
        let analysis = super::super::audio_io::AudioAnalysis {
            duration_ms: 1450,
            waveform_peaks: vec![12, 128, 255, 64],
            norm_gain: 0.85,
            pcm_48k_mono: std::sync::Arc::from(Vec::<f32>::new()),
        };

        let (saved, created) =
            save_online_sound_to_library(&mut lib, &dir, &item, FAKE_WAV, "wav", Some(&analysis))
                .unwrap();
        assert!(created);
        assert_eq!(saved.name, "Vine Boom");
        assert_eq!(saved.category, "Memes");
        assert_eq!(saved.accent_color, 0xEB459E);
        assert_eq!(
            saved.source_fingerprint.as_deref(),
            Some("online:mi:vine-boom-123")
        );
        assert_eq!(saved.duration_ms, 1450);
        assert_eq!(saved.waveform_peaks, vec![12, 128, 255, 64]);
        assert!((saved.norm_gain - 0.85).abs() < 1e-4);
        assert!(find_by_fingerprint(&lib, "online:mi:vine-boom-123").is_some());

        // Second save with same fingerprint returns existing entry without duplicating.
        let (dup, created_again) =
            save_online_sound_to_library(&mut lib, &dir, &item, FAKE_WAV, "wav", None).unwrap();
        assert!(!created_again);
        assert_eq!(dup.id, saved.id);
        assert_eq!(lib.sounds.len(), 1);

        // New custom category is added automatically.
        let anime_item = OnlineSoundItem {
            id: "osb:99".to_owned(),
            provider: super::super::contract::OnlineProviderKind::OnlineSoundboard,
            title: "Anime Wow".to_owned(),
            category: "Anime".to_owned(),
            author: Some("tester".to_owned()),
            accent_color: 0x00B0F4,
            audio_url: String::new(),
            signed_url_endpoint: Some("https://online-soundboard.com/api/signed-url/99".to_owned()),
            plays: Some(500),
            duration_ms: None,
        };
        let (anime_saved, anime_created) =
            save_online_sound_to_library(&mut lib, &dir, &anime_item, FAKE_OGG, "ogg", None)
                .unwrap();
        assert!(anime_created);
        assert_eq!(anime_saved.category, "Anime");
        assert!(lib.categories.iter().any(|c| c == "Anime"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_category_is_never_saved_and_legacy_search_sanitizes_to_memes() {
        let dir = temp_dir("no-search-cat");
        let mut lib = PrivateSoundLibrary::default();
        lib.categories.push("Search".to_owned());
        lib.sounds.push(PrivateSoundEntry {
            id: "legacy-1".to_owned(),
            name: "Legacy Clip".to_owned(),
            category: "Search".to_owned(),
            file_rel_path: "legacy-1.wav".to_owned(),
            ..PrivateSoundEntry::default()
        });

        lib.sanitized();
        assert!(
            !lib.categories
                .iter()
                .any(|c| c.eq_ignore_ascii_case("Search"))
        );
        assert_eq!(lib.sounds[0].category, "Memes");

        let search_item = OnlineSoundItem {
            id: "tuna:search-1".to_owned(),
            provider: super::super::contract::OnlineProviderKind::VoicemodTuna,
            title: "Found Sound".to_owned(),
            category: "Search".to_owned(),
            author: None,
            accent_color: 0x5865F2,
            audio_url: "https://tuna.voicemod.net/sounds/found.mp3".to_owned(),
            signed_url_endpoint: None,
            plays: None,
            duration_ms: Some(1200),
        };
        let (saved, created) =
            save_online_sound_to_library(&mut lib, &dir, &search_item, FAKE_WAV, "wav", None)
                .unwrap();
        assert!(created);
        assert_eq!(saved.category, "Memes");
        assert!(
            !lib.categories
                .iter()
                .any(|c| c.eq_ignore_ascii_case("Search"))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn call_events_paths_and_orphan_protection() {
        let dir = temp_dir("ce-orphan");
        let ce_dir = dir.join(CALL_EVENTS_DIR_NAME);
        std::fs::create_dir_all(&ce_dir).unwrap();
        let ce_file = ce_dir.join("join-keep.wav");
        std::fs::write(&ce_file, FAKE_WAV).unwrap();

        assert!(resolve_call_event_path(&ce_dir, "join-keep.wav").is_some());
        assert!(resolve_call_event_path(&ce_dir, "../join-keep.wav").is_none());
        assert!(resolve_call_event_path(&ce_dir, "sub/join-keep.wav").is_none());
        assert!(resolve_call_event_path(&ce_dir, "sub\\join-keep.wav").is_none());
        assert!(resolve_call_event_path(&ce_dir, "C:join-keep.wav").is_none());
        assert!(resolve_call_event_path(&ce_dir, "").is_none());

        let lib = PrivateSoundLibrary::default();
        assert_eq!(archive_orphans(&lib, &dir), 0);
        assert_eq!(prune_orphan_files(&lib, &dir), 0);
        assert!(
            ce_file.is_file(),
            "call_events/ must be protected from orphan cleanup"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn call_event_shared_file_protected_until_unreferenced() {
        let dir = temp_dir("ce-shared");
        let shared_name = "join-shared.wav";
        let shared_path = dir.join(shared_name);
        std::fs::write(&shared_path, FAKE_WAV).unwrap();

        let mut lib = PrivateSoundLibrary::default();
        lib.call_event_sounds.join.cached_file = Some(shared_name.to_owned());
        lib.call_event_sounds.leave.cached_file = Some(shared_name.to_owned());

        // Still referenced by both slots.
        assert!(!remove_call_event_file_if_unreferenced(
            &lib,
            &dir,
            shared_name
        ));
        assert!(shared_path.is_file());

        // Still referenced by Leave slot.
        lib.call_event_sounds.join.cached_file = None;
        assert!(!remove_call_event_file_if_unreferenced(
            &lib,
            &dir,
            shared_name
        ));
        assert!(shared_path.is_file());

        // Unsafe filename rejected even when unreferenced.
        assert!(!remove_call_event_file_if_unreferenced(
            &lib,
            &dir,
            "../escape.wav"
        ));

        // Now unreferenced by both slots: safe to delete.
        lib.call_event_sounds.leave.cached_file = None;
        assert!(remove_call_event_file_if_unreferenced(
            &lib,
            &dir,
            shared_name
        ));
        assert!(!shared_path.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn call_event_online_cache_validates_wav_and_rejects_html() {
        let dir = temp_dir("ce-online");
        let samples: Vec<f32> = (0..24_000)
            .map(|i| 0.35 * (std::f32::consts::TAU * 440.0 * i as f32 / 48_000.0).sin())
            .collect();
        let wav = encode_wav_i16_48k_mono(&samples);
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");

        let unsigned_item = OnlineSoundItem {
            id: "test:1".to_owned(),
            provider: super::super::contract::OnlineProviderKind::VoicemodTuna,
            title: "Chime".to_owned(),
            category: "SFX".to_owned(),
            author: None,
            accent_color: 0x5865F2,
            audio_url: "https://cdn.example.com/chime.wav".to_owned(),
            signed_url_endpoint: None,
            plays: None,
            duration_ms: None,
        };
        let (slot, pcm) = cache_online_call_event_sound(
            &dir,
            CallEventSlotKind::Join,
            &unsigned_item,
            &wav,
            "wav",
        )
        .expect("valid wav caches");
        assert!(slot.enabled);
        assert!(
            (480..=520).contains(&slot.duration_ms),
            "duration_ms={}",
            slot.duration_ms
        );
        assert_eq!(
            slot.source_url.as_deref(),
            Some("https://cdn.example.com/chime.wav")
        );
        assert!(!pcm.is_empty());

        let signed_item = OnlineSoundItem {
            signed_url_endpoint: Some("https://api.example.com/sign".to_owned()),
            ..unsigned_item.clone()
        };
        let (signed_slot, _) = cache_online_call_event_sound(
            &dir,
            CallEventSlotKind::Leave,
            &signed_item,
            &wav,
            "wav",
        )
        .expect("signed item caches without URL");
        assert_eq!(signed_slot.source_url, None);

        assert!(
            cache_online_call_event_sound(
                &dir,
                CallEventSlotKind::Join,
                &unsigned_item,
                b"<html><body>403</body></html>",
                "wav",
            )
            .is_err()
        );
        assert!(
            cache_online_call_event_sound(
                &dir,
                CallEventSlotKind::Join,
                &unsigned_item,
                b"",
                "wav",
            )
            .is_err()
        );
        assert!(
            cache_online_call_event_sound(
                &dir,
                CallEventSlotKind::Join,
                &unsigned_item,
                b"RIFF\x00\x00\x00\x00WAVEcorrupt",
                "wav",
            )
            .is_err()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn call_event_private_snapshot_honors_trim_gain_once_and_keeps_source() {
        let root = temp_dir("ce-private");
        let private_dir = root.join("private_soundboard");
        let ce_dir = private_dir.join(CALL_EVENTS_DIR_NAME);
        std::fs::create_dir_all(&private_dir).unwrap();
        std::fs::create_dir_all(&ce_dir).unwrap();

        let one_sec: Vec<f32> = (0..48_000)
            .map(|i| 0.4 * (std::f32::consts::TAU * 330.0 * i as f32 / 48_000.0).sin())
            .collect();
        let src_wav = encode_wav_i16_48k_mono(&one_sec);
        let src_name = "src-clip.wav";
        let src_path = private_dir.join(src_name);
        std::fs::write(&src_path, &src_wav).unwrap();

        let entry = PrivateSoundEntry {
            id: "local-test-1".to_owned(),
            name: "Trimmed Clip".to_owned(),
            file_rel_path: src_name.to_owned(),
            trim_start_ms: 200,
            trim_end_ms: Some(700),
            gain: 0.5,
            auto_normalize: false,
            loop_enabled: true,
            ..PrivateSoundEntry::default()
        };

        let (slot, _pcm) = cache_private_call_event_snapshot(
            &ce_dir,
            &private_dir,
            CallEventSlotKind::Leave,
            &entry,
        )
        .expect("snapshot caches");
        assert!(slot.enabled);
        assert_eq!(slot.sound_id.as_deref(), Some("local:local-test-1"));
        assert_eq!(slot.source_url, None);
        assert!(
            (slot.gain - 1.0).abs() < 1e-6,
            "gain must not be double-applied"
        );
        assert!(
            (480..=520).contains(&slot.duration_ms),
            "duration_ms={}",
            slot.duration_ms
        );
        assert_eq!(
            std::fs::read(&src_path).unwrap(),
            src_wav,
            "source file must remain untouched"
        );

        let reloaded = load_call_event_pcm(&ce_dir, &slot).expect("reloads cached snapshot");
        assert!(!reloaded.is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_category_protects_builtins_and_reassigns_sounds_to_memes() {
        let mut lib = PrivateSoundLibrary::default();
        lib.categories.push("d".to_owned());
        lib.sounds.push(PrivateSoundEntry {
            id: "s1".to_owned(),
            name: "Stray".to_owned(),
            category: "d".to_owned(),
            ..PrivateSoundEntry::default()
        });
        assert!(!delete_category(&mut lib, "All"));
        assert!(!delete_category(&mut lib, "Memes"));
        assert!(!delete_category(&mut lib, "reactions"));
        assert!(delete_category(&mut lib, "D"));
        assert!(!lib.categories.iter().any(|c| c.eq_ignore_ascii_case("d")));
        assert_eq!(lib.sounds.len(), 1);
        assert_eq!(lib.sounds[0].category, "Memes");
    }

    #[test]
    fn rename_category_protects_builtins_and_updates_sounds() {
        let mut lib = PrivateSoundLibrary::default();
        lib.categories.push("d".to_owned());
        lib.sounds.push(PrivateSoundEntry {
            id: "s1".to_owned(),
            name: "Clip".to_owned(),
            category: "d".to_owned(),
            ..PrivateSoundEntry::default()
        });
        assert_eq!(rename_category(&mut lib, "Memes", "Jokes"), None);
        assert_eq!(rename_category(&mut lib, "d", "All"), None);
        assert_eq!(
            rename_category(&mut lib, "d", "Gaming"),
            Some("Gaming".to_owned())
        );
        assert!(lib.categories.iter().any(|c| c == "Gaming"));
        assert!(!lib.categories.iter().any(|c| c == "d"));
        assert_eq!(lib.sounds[0].category, "Gaming");

        // Merging into an existing category case-insensitively deduplicates the pill list.
        assert_eq!(
            rename_category(&mut lib, "Gaming", "clips"),
            Some("Clips".to_owned())
        );
        assert!(!lib.categories.iter().any(|c| c == "Gaming"));
        assert_eq!(lib.sounds[0].category, "Clips");
    }
}
