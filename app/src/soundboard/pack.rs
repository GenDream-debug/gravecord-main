//! Soundboard category pack export/share & streaming offline `.gcpack` bundles.
//!
//! Format (`GCPK\x01`):
//! - 5 bytes: magic `b"GCPK\x01"`
//! - 4 bytes: `u32 LE` JSON manifest length (bounded by [`MAX_PACK_MANIFEST_BYTES`])
//! - N bytes: UTF-8 JSON [`SoundPackManifest`]
//! - Remaining bytes: concatenated audio clip blobs referenced by `(offset, byte_len)`
//!
//! Streaming writer writes headers/blobs directly to a `Write` sink without holding
//! duplicate full-pack buffers in RAM. Oversized category packs are auto-fitted via
//! an Ogg Opus bitrate ladder (`96 -> 64 -> 48 -> 32 -> 24 kbps`) so a whole
//! category fits cleanly under Discord's attachment upload ceiling.

use crate::soundboard::audio_io::validate_audio_magic;
use crate::soundboard::contract::{
    ACCENT_PALETTE, MAX_DISCORD_UPLOAD_BYTES, PrivateSoundEntry, PrivateSoundLibrary,
    SHARE_WAVEFORM_BINS, SUPPORTED_AUDIO_EXTENSIONS, clean_f32,
};
use crate::soundboard::share::{compute_fingerprint, downsample_waveform};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Inline message share token prefix for a full Soundboard category pack.
pub const PACK_SHARE_PREFIX: &str = "gravecord-pack:v1:";

/// Binary magic header for offline streaming `.gcpack` bundles (format v1).
pub const GCPACK_MAGIC: &[u8; 5] = b"GCPK\x01";

/// Maximum serialized manifest JSON size in bytes (128 KiB).
pub const MAX_PACK_MANIFEST_BYTES: usize = 128 * 1024;

/// Maximum inline `gravecord-pack:v1:` token length in bytes.
pub const MAX_PACK_TOKEN_LEN: usize = 32 * 1024;

/// Maximum single clip size accepted when unpacking a `.gcpack` bundle (16 MiB).
pub const MAX_PACK_CLIP_BYTES: usize = 16 * 1024 * 1024;

/// Maximum total clips permitted in a single pack bundle.
pub const MAX_PACK_CLIPS: usize = 128;

/// Maximum total offline `.gcpack` file size (128 MiB).
pub const MAX_PACK_TOTAL_BYTES: u64 = 128 * 1024 * 1024;

/// Ogg Opus bitrate ladder used when auto-fitting an oversized category pack for Discord upload.
const PACK_BITRATE_LADDER_BPS: &[i32] = &[96_000, 64_000, 48_000, 32_000, 24_000];

/// Compact metadata for one clip inside a [`SoundPackManifest`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundPackClipMeta {
    pub name: String,
    pub emoji: Option<String>,
    pub accent_color: u32,
    pub duration_ms: u32,
    pub trim_start_ms: u32,
    pub trim_end_ms: Option<u32>,
    pub fade_in_ms: u16,
    pub fade_out_ms: u16,
    pub gain: f32,
    pub auto_normalize: bool,
    pub norm_gain: f32,
    pub ext: String,
    /// Byte offset inside the blob payload section (after magic + length + manifest).
    pub offset: u64,
    /// Byte length of this clip's audio blob.
    pub byte_len: u64,
    pub waveform_peaks: Vec<u8>,
    pub fingerprint: Option<String>,
}

impl Default for SoundPackClipMeta {
    fn default() -> Self {
        Self {
            name: "Untitled Sound".to_owned(),
            emoji: Some("🔊".to_owned()),
            accent_color: ACCENT_PALETTE[0],
            duration_ms: 0,
            trim_start_ms: 0,
            trim_end_ms: None,
            fade_in_ms: 0,
            fade_out_ms: 0,
            gain: 1.0,
            auto_normalize: true,
            norm_gain: 1.0,
            ext: "ogg".to_owned(),
            offset: 0,
            byte_len: 0,
            waveform_peaks: Vec::new(),
            fingerprint: None,
        }
    }
}

/// Manifest stored in `.gcpack` headers and compact inline `gravecord-pack:v1:` tokens.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundPackManifest {
    pub v: u8,
    pub category: String,
    pub total_duration_ms: u64,
    pub total_bytes: u64,
    pub clips: Vec<SoundPackClipMeta>,
}

impl Default for SoundPackManifest {
    fn default() -> Self {
        Self {
            v: 1,
            category: "Memes".to_owned(),
            total_duration_ms: 0,
            total_bytes: 0,
            clips: Vec::new(),
        }
    }
}

/// Compact summary embedded in chat message text (`gravecord-pack:v1:...`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundPackTokenPayload {
    pub v: u8,
    pub category: String,
    pub clip_count: u32,
    pub total_duration_ms: u64,
    pub sample_names: Vec<String>,
    pub accent_color: u32,
}

impl Default for SoundPackTokenPayload {
    fn default() -> Self {
        Self {
            v: 1,
            category: "Memes".to_owned(),
            clip_count: 0,
            total_duration_ms: 0,
            sample_names: Vec::new(),
            accent_color: ACCENT_PALETTE[0],
        }
    }
}

fn contains_file_scheme_ci(text: &str) -> bool {
    text.to_ascii_lowercase().contains("file://")
}

fn sanitize_ext(ext: &str) -> String {
    let lower = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    if SUPPORTED_AUDIO_EXTENSIONS.iter().any(|&a| a == lower) {
        lower
    } else {
        "ogg".to_owned()
    }
}

fn sanitize_clip_meta(meta: &mut SoundPackClipMeta) {
    meta.name = meta.name.trim().chars().take(64).collect();
    if meta.name.is_empty() {
        meta.name = "Sound".to_owned();
    }
    if let Some(emoji) = meta.emoji.as_mut() {
        let trimmed: String = emoji.trim().chars().take(8).collect();
        if trimmed.is_empty() {
            meta.emoji = None;
        } else {
            *emoji = trimmed;
        }
    }
    meta.accent_color &= 0x00FF_FFFF;
    if meta.accent_color == 0 {
        meta.accent_color = ACCENT_PALETTE[0];
    }
    meta.gain = clean_f32(meta.gain, 0.0, 2.0, 1.0);
    meta.norm_gain = clean_f32(meta.norm_gain, 0.25, 2.0, 1.0);
    meta.fade_in_ms = meta.fade_in_ms.min(500);
    meta.fade_out_ms = meta.fade_out_ms.min(500);
    meta.ext = sanitize_ext(&meta.ext);
    if meta.waveform_peaks.len() > SHARE_WAVEFORM_BINS {
        meta.waveform_peaks = downsample_waveform(&meta.waveform_peaks, SHARE_WAVEFORM_BINS);
    }
}

fn sanitize_manifest(manifest: &mut SoundPackManifest) {
    if manifest.v == 0 {
        manifest.v = 1;
    }
    manifest.category = manifest.category.trim().chars().take(32).collect();
    if manifest.category.is_empty() {
        manifest.category = "Shared Pack".to_owned();
    }
    if manifest.clips.len() > MAX_PACK_CLIPS {
        manifest.clips.truncate(MAX_PACK_CLIPS);
    }
    for clip in &mut manifest.clips {
        sanitize_clip_meta(clip);
    }
}

/// Encodes a compact [`SoundPackTokenPayload`] into `gravecord-pack:v1:<base64url>`.
pub fn encode_pack_token(payload: &SoundPackTokenPayload) -> Result<String, &'static str> {
    let mut clean = payload.clone();
    clean.v = 1;
    clean.category = clean.category.trim().chars().take(32).collect();
    if clean.category.is_empty() {
        clean.category = "Shared Pack".to_owned();
    }
    clean.sample_names.truncate(4);
    for name in &mut clean.sample_names {
        *name = name.trim().chars().take(32).collect();
    }
    clean.accent_color &= 0x00FF_FFFF;
    if clean.accent_color == 0 {
        clean.accent_color = ACCENT_PALETTE[0];
    }
    let json = serde_json::to_string(&clean).map_err(|_| "failed to serialize pack token")?;
    if contains_file_scheme_ci(&json) {
        return Err("pack token must not contain file:// references");
    }
    let encoded = URL_SAFE_NO_PAD.encode(json.as_bytes());
    if encoded.len() > MAX_PACK_TOKEN_LEN {
        return Err("pack token exceeds maximum length");
    }
    Ok(format!("{PACK_SHARE_PREFIX}{encoded}"))
}

fn find_pack_token_span(content: &str) -> Option<(usize, usize)> {
    let start = content.find(PACK_SHARE_PREFIX)?;
    let body_start = start + PACK_SHARE_PREFIX.len();
    let tail = &content[body_start..];
    let body_len = tail
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .unwrap_or(tail.len());
    if body_len == 0 {
        return None;
    }
    Some((start, body_start + body_len))
}

/// Parses and validates the first `gravecord-pack:v1:...` token in message content.
pub fn parse_pack_token(content: &str) -> Option<SoundPackTokenPayload> {
    let (start, end) = find_pack_token_span(content)?;
    let token = &content[start + PACK_SHARE_PREFIX.len()..end];
    if token.is_empty() || token.len() > MAX_PACK_TOKEN_LEN {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD.decode(token.as_bytes()).ok()?;
    let json = std::str::from_utf8(&decoded).ok()?;
    if contains_file_scheme_ci(json) {
        return None;
    }
    let mut payload: SoundPackTokenPayload = serde_json::from_str(json).ok()?;
    if payload.v != 1 {
        return None;
    }
    payload.category = payload.category.trim().chars().take(32).collect();
    if payload.category.is_empty() {
        payload.category = "Shared Pack".to_owned();
    }
    payload.accent_color &= 0x00FF_FFFF;
    if payload.accent_color == 0 {
        payload.accent_color = ACCENT_PALETTE[0];
    }
    payload.sample_names.truncate(4);
    Some(payload)
}

/// Strips any `gravecord-pack:v1:...` tokens from message text.
#[cfg_attr(not(test), allow(dead_code))]
pub fn strip_pack_token(content: &str) -> String {
    let mut remaining = content.to_owned();
    while let Some((start, end)) = find_pack_token_span(&remaining) {
        remaining.replace_range(start..end, " ");
    }
    remaining
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Builds a compact [`SoundPackTokenPayload`] from a [`SoundPackManifest`].
pub fn token_from_manifest(manifest: &SoundPackManifest) -> SoundPackTokenPayload {
    SoundPackTokenPayload {
        v: 1,
        category: manifest.category.clone(),
        clip_count: manifest.clips.len() as u32,
        total_duration_ms: manifest.total_duration_ms,
        sample_names: manifest
            .clips
            .iter()
            .take(4)
            .map(|c| c.name.clone())
            .collect(),
        accent_color: manifest
            .clips
            .first()
            .map(|c| c.accent_color)
            .unwrap_or(ACCENT_PALETTE[0]),
    }
}

/// Converts a [`SoundPackClipMeta`] into a [`PrivateSoundEntry`] ready for `store::import_audio_bytes`.
pub fn clip_meta_to_entry(
    clip: &SoundPackClipMeta,
    category: &str,
    shared_by: Option<String>,
) -> PrivateSoundEntry {
    let fp = clip
        .fingerprint
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| compute_fingerprint(&clip.name, clip.duration_ms, &clip.waveform_peaks));
    let mut entry = PrivateSoundEntry {
        id: Uuid::new_v4().to_string(),
        name: clip.name.clone(),
        emoji: clip.emoji.clone(),
        accent_color: clip.accent_color,
        category: category.to_owned(),
        file_rel_path: String::new(),
        duration_ms: clip.duration_ms,
        trim_start_ms: clip.trim_start_ms,
        trim_end_ms: clip.trim_end_ms,
        fade_in_ms: clip.fade_in_ms,
        fade_out_ms: clip.fade_out_ms,
        gain: clip.gain,
        auto_normalize: clip.auto_normalize,
        norm_gain: clip.norm_gain,
        waveform_peaks: clip.waveform_peaks.clone(),
        shared_by,
        source_fingerprint: Some(fp),
        ..PrivateSoundEntry::default()
    };
    entry.sanitized();
    entry
}

/// Streams a [`SoundPackManifest`] and its ordered audio blobs into `writer`.
pub fn write_gcpack_streaming<W: Write>(
    writer: &mut W,
    category: &str,
    clips: &[(SoundPackClipMeta, Vec<u8>)],
) -> Result<SoundPackManifest, String> {
    if clips.is_empty() {
        return Err("Category has no sounds to export.".to_owned());
    }
    if clips.len() > MAX_PACK_CLIPS {
        return Err(format!("Pack exceeds maximum of {MAX_PACK_CLIPS} sounds."));
    }

    let mut manifest = SoundPackManifest {
        v: 1,
        category: category.trim().chars().take(32).collect(),
        total_duration_ms: 0,
        total_bytes: 0,
        clips: Vec::with_capacity(clips.len()),
    };
    let mut offset = 0u64;
    for (meta, blob) in clips {
        if blob.is_empty() || blob.len() > MAX_PACK_CLIP_BYTES {
            return Err(format!("Clip '{}' has invalid size.", meta.name));
        }
        let mut clean = meta.clone();
        clean.offset = offset;
        clean.byte_len = blob.len() as u64;
        sanitize_clip_meta(&mut clean);
        offset = offset
            .checked_add(clean.byte_len)
            .ok_or_else(|| "Pack size overflow.".to_owned())?;
        manifest.total_duration_ms = manifest
            .total_duration_ms
            .saturating_add(u64::from(clean.duration_ms));
        manifest.clips.push(clean);
    }
    manifest.total_bytes = offset;
    sanitize_manifest(&mut manifest);

    let header_json = serde_json::to_vec(&manifest)
        .map_err(|e| format!("Failed to serialize pack manifest: {e}"))?;
    if header_json.len() > MAX_PACK_MANIFEST_BYTES {
        return Err("Pack manifest exceeds maximum size.".to_owned());
    }
    let header_str = std::str::from_utf8(&header_json)
        .map_err(|_| "Pack manifest is not valid UTF-8.".to_owned())?;
    if contains_file_scheme_ci(header_str) {
        return Err("Pack manifest must not contain file:// references.".to_owned());
    }

    let header_len = u32::try_from(header_json.len())
        .map_err(|_| "Pack manifest length overflow.".to_owned())?;
    writer
        .write_all(GCPACK_MAGIC)
        .map_err(|e| format!("Failed writing pack header: {e}"))?;
    writer
        .write_all(&header_len.to_le_bytes())
        .map_err(|e| format!("Failed writing pack header length: {e}"))?;
    writer
        .write_all(&header_json)
        .map_err(|e| format!("Failed writing pack manifest: {e}"))?;

    for (_, blob) in clips {
        writer
            .write_all(blob)
            .map_err(|e| format!("Failed writing pack clip payload: {e}"))?;
    }
    writer
        .flush()
        .map_err(|e| format!("Failed flushing pack output: {e}"))?;
    Ok(manifest)
}

/// Reads and validates a `.gcpack` manifest from a seekable stream, returning
/// `(manifest, payload_base_offset)` so clips can be streamed one-by-one without
/// loading the entire archive into memory.
pub fn read_gcpack_manifest<R: Read + Seek>(
    reader: &mut R,
) -> Result<(SoundPackManifest, u64), String> {
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|e| format!("Failed seeking pack header: {e}"))?;
    let mut head = [0u8; 9];
    reader
        .read_exact(&mut head)
        .map_err(|_| "Invalid or truncated .gcpack file.".to_owned())?;
    if &head[..5] != GCPACK_MAGIC {
        return Err("Not a valid .gcpack sound pack bundle.".to_owned());
    }
    let header_len = u32::from_le_bytes([head[5], head[6], head[7], head[8]]) as usize;
    if header_len == 0 || header_len > MAX_PACK_MANIFEST_BYTES {
        return Err("Invalid .gcpack manifest length.".to_owned());
    }
    let mut json_bytes = vec![0u8; header_len];
    reader
        .read_exact(&mut json_bytes)
        .map_err(|_| "Truncated .gcpack manifest.".to_owned())?;
    let json_str = std::str::from_utf8(&json_bytes)
        .map_err(|_| "Invalid UTF-8 in .gcpack manifest.".to_owned())?;
    if contains_file_scheme_ci(json_str) {
        return Err("Rejected unsafe file:// reference in .gcpack bundle.".to_owned());
    }
    let mut manifest: SoundPackManifest = serde_json::from_str(json_str)
        .map_err(|e| format!("Failed to parse .gcpack manifest: {e}"))?;
    if manifest.v != 1 {
        return Err("Unsupported .gcpack bundle version.".to_owned());
    }
    sanitize_manifest(&mut manifest);
    let payload_base = 9u64 + header_len as u64;
    Ok((manifest, payload_base))
}

/// Streams a single clip blob from an open `.gcpack` reader and validates its audio magic.
pub fn read_gcpack_clip<R: Read + Seek>(
    reader: &mut R,
    payload_base: u64,
    clip: &SoundPackClipMeta,
) -> Result<(Vec<u8>, &'static str), String> {
    if clip.byte_len == 0 || clip.byte_len > MAX_PACK_CLIP_BYTES as u64 {
        return Err(format!("Clip '{}' has invalid length.", clip.name));
    }
    let pos = payload_base
        .checked_add(clip.offset)
        .ok_or_else(|| "Pack offset overflow.".to_owned())?;
    reader
        .seek(SeekFrom::Start(pos))
        .map_err(|e| format!("Failed seeking clip '{}': {e}", clip.name))?;
    let mut bytes = vec![0u8; clip.byte_len as usize];
    reader
        .read_exact(&mut bytes)
        .map_err(|_| format!("Truncated clip '{}' in pack.", clip.name))?;
    let ext = validate_audio_magic(&bytes)
        .ok_or_else(|| format!("Clip '{}' has unsupported audio data.", clip.name))?;
    Ok((bytes, ext))
}

/// Metadata for one clip inside a standard ZIP `.gcpack` `manifest.json` (zero `file://` paths).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundPackZipClipMeta {
    pub name: String,
    pub emoji: Option<String>,
    pub color: u32,
    pub category: String,
    pub duration_ms: u32,
    pub trim_start_ms: u32,
    pub trim_end_ms: Option<u32>,
    pub fade_in_ms: u16,
    pub fade_out_ms: u16,
    pub gain: f32,
    pub normalize: bool,
    pub norm_gain: f32,
    pub waveform: Vec<u8>,
    pub audio_file: String,
    pub fingerprint: Option<String>,
}

impl Default for SoundPackZipClipMeta {
    fn default() -> Self {
        Self {
            name: "Untitled Sound".to_owned(),
            emoji: Some("🔊".to_owned()),
            color: ACCENT_PALETTE[0],
            category: "Memes".to_owned(),
            duration_ms: 0,
            trim_start_ms: 0,
            trim_end_ms: None,
            fade_in_ms: 0,
            fade_out_ms: 0,
            gain: 1.0,
            normalize: true,
            norm_gain: 1.0,
            waveform: Vec::new(),
            audio_file: String::new(),
            fingerprint: None,
        }
    }
}

/// Manifest stored in `manifest.json` inside standard ZIP `.gcpack` sound packs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundPackZipManifest {
    pub v: u8,
    pub category: String,
    pub clips: Vec<SoundPackZipClipMeta>,
}

impl Default for SoundPackZipManifest {
    fn default() -> Self {
        Self {
            v: 1,
            category: "Shared Pack".to_owned(),
            clips: Vec::new(),
        }
    }
}

/// Builds a standard ZIP `.gcpack` archive containing `manifest.json` (deflated)
/// and relative audio files under `clips/` (stored, zero `file://` references).
pub fn write_gcpack_zip(
    category: &str,
    clips: &[(SoundPackClipMeta, Vec<u8>)],
) -> Result<(Vec<u8>, SoundPackManifest), String> {
    if clips.is_empty() {
        return Err("Category has no sounds to export.".to_owned());
    }
    if clips.len() > MAX_PACK_CLIPS {
        return Err(format!("Pack exceeds maximum of {MAX_PACK_CLIPS} sounds."));
    }
    let clean_category: String = category.trim().chars().take(32).collect();
    let cat_name = if clean_category.is_empty() {
        "Shared Pack".to_owned()
    } else {
        clean_category
    };

    let mut zip_manifest = SoundPackZipManifest {
        v: 1,
        category: cat_name.clone(),
        clips: Vec::with_capacity(clips.len()),
    };
    let mut legacy_manifest = SoundPackManifest {
        v: 1,
        category: cat_name.clone(),
        total_duration_ms: 0,
        total_bytes: 0,
        clips: Vec::with_capacity(clips.len()),
    };
    let mut rel_names: Vec<String> = Vec::with_capacity(clips.len());
    let mut offset = 0u64;

    for (idx, (meta, blob)) in clips.iter().enumerate() {
        if blob.is_empty() || blob.len() > MAX_PACK_CLIP_BYTES {
            return Err(format!("Clip '{}' has invalid size.", meta.name));
        }
        let mut clean = meta.clone();
        clean.offset = offset;
        clean.byte_len = blob.len() as u64;
        sanitize_clip_meta(&mut clean);
        offset = offset
            .checked_add(clean.byte_len)
            .ok_or_else(|| "Pack size overflow.".to_owned())?;
        let slug = sanitize_pack_slug(&clean.name);
        let rel = format!("clips/{idx:03}_{slug}.{}", clean.ext);
        zip_manifest.clips.push(SoundPackZipClipMeta {
            name: clean.name.clone(),
            emoji: clean.emoji.clone(),
            color: clean.accent_color,
            category: cat_name.clone(),
            duration_ms: clean.duration_ms,
            trim_start_ms: clean.trim_start_ms,
            trim_end_ms: clean.trim_end_ms,
            fade_in_ms: clean.fade_in_ms,
            fade_out_ms: clean.fade_out_ms,
            gain: clean.gain,
            normalize: clean.auto_normalize,
            norm_gain: clean.norm_gain,
            waveform: clean.waveform_peaks.clone(),
            audio_file: rel.clone(),
            fingerprint: clean.fingerprint.clone(),
        });
        rel_names.push(rel);
        legacy_manifest.total_duration_ms = legacy_manifest
            .total_duration_ms
            .saturating_add(u64::from(clean.duration_ms));
        legacy_manifest.clips.push(clean);
    }
    legacy_manifest.total_bytes = offset;
    sanitize_manifest(&mut legacy_manifest);

    let manifest_bytes = serde_json::to_vec_pretty(&zip_manifest)
        .map_err(|e| format!("Failed to serialize pack manifest.json: {e}"))?;
    if manifest_bytes.len() > MAX_PACK_MANIFEST_BYTES {
        return Err("Pack manifest.json exceeds maximum size.".to_owned());
    }
    let manifest_str = std::str::from_utf8(&manifest_bytes)
        .map_err(|_| "Pack manifest.json is not valid UTF-8.".to_owned())?;
    if contains_file_scheme_ci(manifest_str) {
        return Err("Pack manifest must not contain file:// references.".to_owned());
    }

    let mut entries: Vec<(&str, &[u8], bool)> = Vec::with_capacity(1 + clips.len());
    entries.push(("manifest.json", &manifest_bytes, true));
    for (idx, (_, blob)) in clips.iter().enumerate() {
        entries.push((rel_names[idx].as_str(), blob.as_slice(), false));
    }
    let zip_bytes = crate::zip_codec::write_zip(&entries)?;
    Ok((zip_bytes, legacy_manifest))
}

/// Imports a standard ZIP `.gcpack` archive from memory into `lib` and `dir`.
/// Returns `(category, imported_count, skipped_duplicates)`.
pub fn import_gcpack_zip_bytes(
    lib: &mut PrivateSoundLibrary,
    dir: &Path,
    bytes: &[u8],
    shared_by: Option<String>,
) -> Result<(String, usize, usize), String> {
    if bytes.len() as u64 > MAX_PACK_TOTAL_BYTES {
        return Err("Sound pack exceeds 128 MiB limit.".to_owned());
    }
    let entries = crate::zip_codec::read_zip(bytes, MAX_PACK_CLIPS + 16, MAX_PACK_TOTAL_BYTES)?;
    let manifest_bytes = entries
        .iter()
        .find(|(p, _)| p == Path::new("manifest.json"))
        .map(|(_, d)| d.as_slice())
        .ok_or_else(|| "Sound pack ZIP is missing manifest.json.".to_owned())?;
    let manifest_str = std::str::from_utf8(manifest_bytes)
        .map_err(|_| "Invalid UTF-8 in pack manifest.json.".to_owned())?;
    if contains_file_scheme_ci(manifest_str) {
        return Err("Rejected unsafe file:// reference in .gcpack bundle.".to_owned());
    }
    let manifest: SoundPackZipManifest = serde_json::from_str(manifest_str)
        .map_err(|e| format!("Failed parsing pack manifest.json: {e}"))?;
    if manifest.clips.is_empty() {
        return Err("Sound pack contains no clips.".to_owned());
    }

    let category =
        crate::soundboard::store::add_category(lib, &manifest.category).unwrap_or_else(|| {
            lib.categories
                .iter()
                .find(|c| c.eq_ignore_ascii_case(&manifest.category))
                .cloned()
                .unwrap_or_else(|| manifest.category.clone())
        });

    let mut imported = 0usize;
    let mut skipped = 0usize;
    for clip in &manifest.clips {
        let Some(rel_audio) = crate::zip_codec::sanitize_zip_entry_path(&clip.audio_file)? else {
            return Err(format!("Clip '{}' has invalid audio path.", clip.name));
        };
        let Some((_, audio_bytes)) = entries.iter().find(|(p, _)| *p == rel_audio) else {
            return Err(format!(
                "Clip '{}' audio file missing from pack.",
                clip.name
            ));
        };
        if audio_bytes.is_empty() || audio_bytes.len() > MAX_PACK_CLIP_BYTES {
            return Err(format!("Clip '{}' has invalid size.", clip.name));
        }
        let ext = validate_audio_magic(audio_bytes)
            .ok_or_else(|| format!("Clip '{}' has unsupported audio data.", clip.name))?;
        let mut legacy = SoundPackClipMeta {
            name: clip.name.clone(),
            emoji: clip.emoji.clone(),
            accent_color: clip.color,
            duration_ms: clip.duration_ms,
            trim_start_ms: clip.trim_start_ms,
            trim_end_ms: clip.trim_end_ms,
            fade_in_ms: clip.fade_in_ms,
            fade_out_ms: clip.fade_out_ms,
            gain: clip.gain,
            auto_normalize: clip.normalize,
            norm_gain: clip.norm_gain,
            ext: ext.to_owned(),
            offset: 0,
            byte_len: audio_bytes.len() as u64,
            waveform_peaks: clip.waveform.clone(),
            fingerprint: clip.fingerprint.clone(),
        };
        sanitize_clip_meta(&mut legacy);
        let fp = legacy
            .fingerprint
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                compute_fingerprint(&legacy.name, legacy.duration_ms, &legacy.waveform_peaks)
            });
        if crate::soundboard::store::find_by_fingerprint(lib, &fp).is_some() {
            skipped += 1;
            continue;
        }
        let target_cat = if clip.category.trim().is_empty() {
            category.as_str()
        } else {
            let trimmed = clip.category.trim();
            crate::soundboard::store::add_category(lib, trimmed);
            trimmed
        };
        let entry_template = clip_meta_to_entry(&legacy, target_cat, shared_by.clone());
        crate::soundboard::store::import_audio_bytes(lib, dir, audio_bytes, ext, entry_template)?;
        imported += 1;
    }

    Ok((category, imported, skipped))
}

/// Imports an entire `.gcpack` file (standard ZIP or legacy `GCPK\x01` stream) from disk into
/// `lib` and `dir`. Returns `(category, imported_count, skipped_duplicates)`.
pub fn import_gcpack_file(
    lib: &mut PrivateSoundLibrary,
    dir: &Path,
    pack_path: &Path,
    shared_by: Option<String>,
) -> Result<(String, usize, usize), String> {
    let meta =
        std::fs::metadata(pack_path).map_err(|e| format!("Could not read pack metadata: {e}"))?;
    if meta.len() > MAX_PACK_TOTAL_BYTES {
        return Err("Sound pack exceeds 128 MiB limit.".to_owned());
    }
    let mut head = [0u8; 4];
    {
        let mut f =
            std::fs::File::open(pack_path).map_err(|e| format!("Could not open pack: {e}"))?;
        let n = f
            .read(&mut head)
            .map_err(|e| format!("Could not read pack header: {e}"))?;
        if n >= 4 && crate::zip_codec::is_zip_magic(&head) {
            drop(f);
            let bytes = std::fs::read(pack_path)
                .map_err(|e| format!("Could not read ZIP sound pack: {e}"))?;
            return import_gcpack_zip_bytes(lib, dir, &bytes, shared_by);
        }
    }
    let file = std::fs::File::open(pack_path).map_err(|e| format!("Could not open pack: {e}"))?;
    let mut reader = std::io::BufReader::new(file);
    let (manifest, payload_base) = read_gcpack_manifest(&mut reader)?;
    if manifest.clips.is_empty() {
        return Err("Sound pack contains no clips.".to_owned());
    }

    let category =
        crate::soundboard::store::add_category(lib, &manifest.category).unwrap_or_else(|| {
            lib.categories
                .iter()
                .find(|c| c.eq_ignore_ascii_case(&manifest.category))
                .cloned()
                .unwrap_or_else(|| manifest.category.clone())
        });

    let mut imported = 0usize;
    let mut skipped = 0usize;
    for clip in &manifest.clips {
        let fp = clip
            .fingerprint
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                compute_fingerprint(&clip.name, clip.duration_ms, &clip.waveform_peaks)
            });
        if crate::soundboard::store::find_by_fingerprint(lib, &fp).is_some() {
            skipped += 1;
            continue;
        }
        let (audio, ext) = read_gcpack_clip(&mut reader, payload_base, clip)?;
        let entry_template = clip_meta_to_entry(clip, &category, shared_by.clone());
        crate::soundboard::store::import_audio_bytes(lib, dir, &audio, ext, entry_template)?;
        imported += 1;
    }

    Ok((category, imported, skipped))
}

fn sanitize_pack_slug(name: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in name.trim().chars() {
        if slug.len() >= 40 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if (ch.is_whitespace() || ch == '-' || ch == '_') && !slug.is_empty() && !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "sound-pack".to_owned()
    } else {
        slug
    }
}

/// Builds a streaming `.gcpack` archive for every sound in `category`, automatically
/// stepping down Ogg Opus bitrates when `max_bytes` is provided (e.g. Discord upload limit).
///
/// Returns `(pack_token, temp_path, filename, manifest)`.
pub fn prepare_category_pack_upload(
    lib: &PrivateSoundLibrary,
    private_dir: &Path,
    category: &str,
    max_bytes: Option<usize>,
) -> Result<(String, PathBuf, String, SoundPackManifest), String> {
    let entries: Vec<PrivateSoundEntry> = lib
        .sounds
        .iter()
        .filter(|s| s.category.eq_ignore_ascii_case(category))
        .take(MAX_PACK_CLIPS)
        .cloned()
        .collect();
    if entries.is_empty() {
        return Err(format!("Category '{category}' has no sounds to share."));
    }

    let mut prepared: Vec<(SoundPackClipMeta, Vec<u8>)> = Vec::with_capacity(entries.len());
    let mut raw_total = 0usize;
    for entry in &entries {
        let path = crate::soundboard::store::resolve_sound_path(private_dir, entry)
            .ok_or_else(|| format!("Invalid path for sound '{}'.", entry.name))?;
        let bytes = std::fs::read(&path)
            .map_err(|e| format!("Failed reading sound '{}': {e}", entry.name))?;
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(sanitize_ext)
            .unwrap_or_else(|| "ogg".to_owned());
        let peaks = downsample_waveform(&entry.waveform_peaks, SHARE_WAVEFORM_BINS);
        let fp = entry
            .source_fingerprint
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| compute_fingerprint(&entry.name, entry.duration_ms, &peaks));
        raw_total = raw_total.saturating_add(bytes.len());
        prepared.push((
            SoundPackClipMeta {
                name: entry.name.clone(),
                emoji: entry.emoji.clone(),
                accent_color: entry.accent_color,
                duration_ms: entry.duration_ms,
                trim_start_ms: entry.trim_start_ms,
                trim_end_ms: entry.trim_end_ms,
                fade_in_ms: entry.fade_in_ms,
                fade_out_ms: entry.fade_out_ms,
                gain: entry.gain,
                auto_normalize: entry.auto_normalize,
                norm_gain: entry.norm_gain,
                ext,
                offset: 0,
                byte_len: bytes.len() as u64,
                waveform_peaks: peaks,
                fingerprint: Some(fp),
            },
            bytes,
        ));
    }

    // If oversized for upload, auto-fit using an Ogg Opus bitrate ladder.
    if let Some(ceiling) = max_bytes
        && raw_total.saturating_add(16_384) > ceiling
    {
        let mut decoded_clips: Vec<(SoundPackClipMeta, Vec<f32>)> =
            Vec::with_capacity(prepared.len());
        for (mut meta, raw_bytes) in prepared.drain(..) {
            let pcm = dc_voice::decode_audio_to_48k_mono(&raw_bytes, Some(&meta.ext))
                .map_err(|e| format!("Failed decoding '{}' for auto-fit: {e}", meta.name))?;
            let spec = dc_voice::SoundboardPlaySpec {
                sound_id: String::new(),
                name: meta.name.clone(),
                trim_start_ms: meta.trim_start_ms,
                trim_end_ms: meta.trim_end_ms,
                fade_in_ms: meta.fade_in_ms,
                fade_out_ms: meta.fade_out_ms,
                gain: meta.gain
                    * if meta.auto_normalize {
                        meta.norm_gain
                    } else {
                        1.0
                    },
                loop_enabled: false,
                mix_mode: dc_voice::SoundboardMixMode::Replace,
            };
            let trimmed = dc_voice::render_trimmed_pcm(&pcm, &spec);
            meta.trim_start_ms = 0;
            meta.trim_end_ms = None;
            meta.fade_in_ms = 0;
            meta.fade_out_ms = 0;
            meta.gain = 1.0;
            meta.norm_gain = 1.0;
            meta.ext = "ogg".to_owned();
            if !trimmed.is_empty() {
                meta.duration_ms = ((trimmed.len() as u64 * 1000) / 48_000)
                    .max(1)
                    .min(u32::MAX as u64) as u32;
            }
            decoded_clips.push((meta, trimmed));
        }

        let mut fitted: Option<Vec<(SoundPackClipMeta, Vec<u8>)>> = None;
        for &bitrate in PACK_BITRATE_LADDER_BPS {
            let mut candidate = Vec::with_capacity(decoded_clips.len());
            let mut total = 0usize;
            for (meta, pcm) in &decoded_clips {
                let ogg = dc_voice::encode_ogg_opus_48k_mono(pcm, bitrate)
                    .map_err(|e| format!("Ogg Opus pack encode failed: {e}"))?;
                total = total.saturating_add(ogg.len());
                let mut m = meta.clone();
                m.byte_len = ogg.len() as u64;
                candidate.push((m, ogg));
            }
            if total.saturating_add(16_384) <= ceiling {
                fitted = Some(candidate);
                break;
            }
        }
        prepared = fitted.ok_or_else(|| {
            format!(
                "Category '{category}' is still too large after 24 kbps Opus compression (limit {} MB).",
                ceiling / (1024 * 1024)
            )
        })?;
    }

    let slug = sanitize_pack_slug(category);
    let filename = format!("{slug}.gcpack");
    let temp_path = std::env::temp_dir().join(format!(
        "gravecord-pack-{}-{}.gcpack",
        slug,
        Uuid::new_v4().simple()
    ));
    let file = std::fs::File::create(&temp_path)
        .map_err(|e| format!("Failed creating temporary sound pack: {e}"))?;
    let mut writer = std::io::BufWriter::new(file);
    let manifest = match write_gcpack_streaming(&mut writer, category, &prepared) {
        Ok(m) => m,
        Err(e) => {
            let _ = std::fs::remove_file(&temp_path);
            return Err(e);
        }
    };
    let token = match encode_pack_token(&token_from_manifest(&manifest)) {
        Ok(t) => t,
        Err(e) => {
            let _ = std::fs::remove_file(&temp_path);
            return Err(e.to_owned());
        }
    };
    if let Some(ceiling) = max_bytes
        && let Ok(meta) = std::fs::metadata(&temp_path)
        && meta.len() > ceiling as u64
    {
        let _ = std::fs::remove_file(&temp_path);
        return Err(format!(
            "Sound pack exceeds upload ceiling ({} bytes).",
            MAX_DISCORD_UPLOAD_BYTES
        ));
    }
    Ok((token, temp_path, filename, manifest))
}

fn is_safe_pack_url(raw: &str) -> Option<url::Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || contains_file_scheme_ci(trimmed) {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    Some(parsed)
}

/// Finds the first safe HTTP(S) `.gcpack` attachment URL on a Discord message.
pub fn resolve_pack_attachment_url(message: &dc_state::Message) -> Option<(String, String)> {
    for attachment in &message.attachments {
        let Some(safe_url) = is_safe_pack_url(&attachment.url) else {
            continue;
        };
        let is_pack_ext = Path::new(&attachment.filename)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("gcpack"));
        if is_pack_ext {
            return Some((safe_url.to_string(), attachment.filename.clone()));
        }
    }
    None
}

/// Downloads a shared `.gcpack` attachment to a temporary file via an isolated HTTP client
/// (no cookies, zero Discord auth headers, 30 s timeout, strict [`MAX_PACK_TOTAL_BYTES`] ceiling).
pub fn download_shared_pack_isolated(url: &str) -> Result<PathBuf, String> {
    let safe_url = is_safe_pack_url(url)
        .ok_or_else(|| "rejected unsafe or non-http(s) pack URL".to_owned())?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("failed to create download runtime: {e}"))?;

    rt.block_on(async move {
        let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                return attempt.error("too many redirects");
            }
            let target = attempt.url();
            if !matches!(target.scheme(), "http" | "https")
                || !target.username().is_empty()
                || target.password().is_some()
            {
                return attempt.error("rejected unsafe redirect target");
            }
            attempt.follow()
        });

        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .redirect(redirect_policy)
            .build()
            .map_err(|e| format!("failed to build download client: {e}"))?;

        let mut response = client
            .get(safe_url)
            .send()
            .await
            .map_err(|e| format!("failed to download sound pack: {e}"))?;

        if !response.status().is_success() {
            return Err(format!("download failed with HTTP {}", response.status()));
        }

        if let Some(len) = response.content_length()
            && len > MAX_PACK_TOTAL_BYTES
        {
            return Err("sound pack exceeds 128 MiB limit".to_owned());
        }

        let temp_path = std::env::temp_dir().join(format!(
            "gravecord-pack-dl-{}.gcpack",
            Uuid::new_v4().simple()
        ));
        let file = std::fs::File::create(&temp_path)
            .map_err(|e| format!("failed creating temp pack file: {e}"))?;
        let mut writer = std::io::BufWriter::new(file);
        let mut written: u64 = 0;
        let mut head = Vec::with_capacity(GCPACK_MAGIC.len());

        let mut valid_magic = false;
        let result: Result<(), String> = async {
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|e| format!("failed reading sound pack body: {e}"))?
            {
                written = written.saturating_add(chunk.len() as u64);
                if written > MAX_PACK_TOTAL_BYTES {
                    return Err("sound pack exceeds 128 MiB limit".to_owned());
                }
                if head.len() < GCPACK_MAGIC.len() {
                    let take = (GCPACK_MAGIC.len() - head.len()).min(chunk.len());
                    head.extend_from_slice(&chunk[..take]);
                    if head.len() == GCPACK_MAGIC.len() {
                        valid_magic = head.as_slice() == GCPACK_MAGIC
                            || crate::zip_codec::is_zip_magic(&head);
                        if !valid_magic {
                            return Err("downloaded file is not a valid .gcpack bundle".to_owned());
                        }
                    }
                }
                writer
                    .write_all(&chunk)
                    .map_err(|e| format!("failed writing temp pack file: {e}"))?;
            }
            writer
                .flush()
                .map_err(|e| format!("failed flushing temp pack file: {e}"))?;
            if !valid_magic {
                return Err("downloaded file is not a valid .gcpack bundle".to_owned());
            }
            Ok(())
        }
        .await;

        drop(writer);
        if let Err(err) = result {
            let _ = std::fs::remove_file(&temp_path);
            return Err(err);
        }
        Ok(temp_path)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const FAKE_OGG: &[u8] = b"OggS\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00OpusHead";

    #[test]
    fn pack_token_round_trips_and_rejects_file_scheme() {
        let payload = SoundPackTokenPayload {
            v: 1,
            category: "Gaming SFX".to_owned(),
            clip_count: 5,
            total_duration_ms: 14_200,
            sample_names: vec!["Boom".into(), "Airhorn".into()],
            accent_color: 0x5865F2,
        };
        let token = encode_pack_token(&payload).expect("encode");
        assert!(token.starts_with(PACK_SHARE_PREFIX));
        let parsed = parse_pack_token(&format!("Pack drop!\n{token}")).expect("parse");
        assert_eq!(parsed.category, "Gaming SFX");
        assert_eq!(parsed.clip_count, 5);
        assert_eq!(parsed.total_duration_ms, 14_200);
        assert_eq!(parsed.sample_names.len(), 2);

        let bad_json = r#"{"v":1,"category":"file:///etc/passwd","clip_count":1}"#;
        let bad = format!(
            "{PACK_SHARE_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(bad_json.as_bytes())
        );
        assert!(parse_pack_token(&bad).is_none());
    }

    #[test]
    fn gcpack_streaming_round_trip() {
        let mut buf = Vec::new();
        let clips = vec![
            (
                SoundPackClipMeta {
                    name: "Clip A".into(),
                    duration_ms: 1200,
                    ext: "ogg".into(),
                    ..SoundPackClipMeta::default()
                },
                FAKE_OGG.to_vec(),
            ),
            (
                SoundPackClipMeta {
                    name: "Clip B".into(),
                    duration_ms: 800,
                    ext: "ogg".into(),
                    ..SoundPackClipMeta::default()
                },
                FAKE_OGG.to_vec(),
            ),
        ];
        let written = write_gcpack_streaming(&mut buf, "Memes", &clips).expect("write gcpack");
        assert_eq!(written.clips.len(), 2);
        assert_eq!(written.total_duration_ms, 2000);

        let mut reader = Cursor::new(&buf);
        let (manifest, base) = read_gcpack_manifest(&mut reader).expect("read manifest");
        assert_eq!(manifest.category, "Memes");
        assert_eq!(manifest.clips.len(), 2);
        let (bytes, ext) = read_gcpack_clip(&mut reader, base, &manifest.clips[1]).expect("clip b");
        assert_eq!(ext, "ogg");
        assert_eq!(bytes, FAKE_OGG);
    }

    #[test]
    fn gcpack_zip_round_trip_dedups_and_rejects_traversal() {
        let clip = SoundPackClipMeta {
            name: "Zip Horn".to_owned(),
            duration_ms: 900,
            ext: "ogg".to_owned(),
            waveform_peaks: vec![10, 50, 90, 40],
            ..SoundPackClipMeta::default()
        };
        let (zip_bytes, _) = write_gcpack_zip("Memes", &[(clip, FAKE_OGG.to_vec())]).expect("zip");
        assert!(crate::zip_codec::is_zip_magic(&zip_bytes));

        let temp_dir = std::env::temp_dir().join(format!(
            "gravecord-gcpack-zip-test-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let mut lib = PrivateSoundLibrary::default();
        let (cat, imported, skipped) =
            import_gcpack_zip_bytes(&mut lib, &temp_dir, &zip_bytes, Some("Friend".to_owned()))
                .expect("first import");
        assert_eq!(cat, "Memes");
        assert_eq!(imported, 1);
        assert_eq!(skipped, 0);

        // Re-importing the exact same pack deduplicates safely.
        let (_, imported2, skipped2) =
            import_gcpack_zip_bytes(&mut lib, &temp_dir, &zip_bytes, None).expect("second import");
        assert_eq!(imported2, 0);
        assert_eq!(skipped2, 1);

        // Path traversal inside manifest is rejected.
        let evil_manifest = serde_json::json!({
            "v": 1,
            "category": "Evil",
            "clips": [{
                "name": "Bad",
                "audio_file": "../escape.ogg"
            }]
        });
        let evil_zip = crate::zip_codec::write_zip(&[(
            "manifest.json",
            &serde_json::to_vec(&evil_manifest).unwrap(),
            true,
        )])
        .unwrap();
        assert!(import_gcpack_zip_bytes(&mut lib, &temp_dir, &evil_zip, None).is_err());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
