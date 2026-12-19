//! 1-click friend sharing codec, isolated audio fetcher, smart Discord upload
//! auto-fit transcoder, and offline `.gcsound` bundle import/export.

use crate::soundboard::audio_io::validate_audio_magic;
use crate::soundboard::contract::{
    ACCENT_PALETTE, DEFAULT_CATEGORIES, MAX_DISCORD_UPLOAD_BYTES, MAX_SHARE_DOWNLOAD_BYTES,
    PrivateSoundEntry, PrivateSoundLibrary, SHARE_WAVEFORM_BINS, SOUND_SHARE_PREFIX,
    SUPPORTED_AUDIO_EXTENSIONS, SoundSharePayload, clean_f32,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;
use uuid::Uuid;

/// Strict maximum length of the base64url token following [`SOUND_SHARE_PREFIX`].
const MAX_SHARE_TOKEN_LEN: usize = 65_536;

/// Strict maximum length of the decoded share JSON payload.
const MAX_SHARE_JSON_LEN: usize = 65_536;

/// Timeout applied to isolated shared-audio downloads.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15);

/// Magic header for offline `.gcsound` single-file bundles (format v1).
const GCSOUND_MAGIC: &[u8; 5] = b"GCSD\x01";

/// Primary and fallback Ogg Opus bitrates for smart upload auto-fit transcoding.
const AUTO_FIT_BITRATE_PRIMARY_BPS: i32 = 112_000;
const AUTO_FIT_BITRATE_FALLBACK_BPS: i32 = 64_000;

/// Computes a deterministic compact 64-bit FNV-1a hex fingerprint for duplicate detection.
pub fn compute_fingerprint(name: &str, duration_ms: u32, peaks: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let prime: u64 = 0x0000_0100_0000_01b3;

    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(prime);
        }
    };

    let normalized_name = name.trim().to_ascii_lowercase();
    feed(normalized_name.as_bytes());
    feed(&[0x1f]);
    feed(&duration_ms.to_le_bytes());
    feed(&[0x1f]);
    feed(peaks);

    format!("{hash:016x}")
}

/// Resamples a waveform peak slice to exactly `target_bins` bars (or empty if input is empty).
/// Uses max-bucketing when downsampling so sharp transients remain visible in mini waveforms.
pub fn downsample_waveform(peaks: &[u8], target_bins: usize) -> Vec<u8> {
    if peaks.is_empty() || target_bins == 0 {
        return Vec::new();
    }
    if peaks.len() == target_bins {
        return peaks.to_vec();
    }
    let mut out = Vec::with_capacity(target_bins);
    if peaks.len() > target_bins {
        for i in 0..target_bins {
            let start = i * peaks.len() / target_bins;
            let end = ((i + 1) * peaks.len() / target_bins)
                .max(start + 1)
                .min(peaks.len());
            let peak = peaks[start..end].iter().copied().max().unwrap_or(0);
            out.push(peak);
        }
    } else {
        let last = peaks.len() - 1;
        for i in 0..target_bins {
            let src = if target_bins <= 1 {
                0
            } else {
                (i * last + last / 2) / (target_bins - 1)
            };
            out.push(peaks[src.min(last)]);
        }
    }
    out
}

fn sanitize_payload(payload: &mut SoundSharePayload) {
    if payload.v == 0 {
        payload.v = 1;
    }
    payload.name = payload.name.trim().chars().take(64).collect();
    if payload.name.is_empty() {
        payload.name = "Shared Sound".to_owned();
    }
    payload.category = payload.category.trim().chars().take(32).collect();
    if payload.category.is_empty() {
        payload.category = DEFAULT_CATEGORIES[0].to_owned();
    }
    if let Some(emoji) = payload.emoji.as_mut() {
        let trimmed: String = emoji.trim().chars().take(8).collect();
        if trimmed.is_empty() {
            payload.emoji = None;
        } else {
            *emoji = trimmed;
        }
    }
    payload.accent_color &= 0x00FF_FFFF;
    if payload.accent_color == 0 {
        payload.accent_color = ACCENT_PALETTE[0];
    }
    payload.gain = clean_f32(payload.gain, 0.0, 2.0, 1.0);
    payload.norm_gain = clean_f32(payload.norm_gain, 0.25, 2.0, 1.0);
    payload.fade_in_ms = payload.fade_in_ms.min(500);
    payload.fade_out_ms = payload.fade_out_ms.min(500);

    if payload.duration_ms > 0 {
        let start = payload
            .trim_start_ms
            .min(payload.duration_ms.saturating_sub(1));
        let end = payload.trim_end_ms.unwrap_or(payload.duration_ms).clamp(
            start.saturating_add(1).min(payload.duration_ms),
            payload.duration_ms,
        );
        payload.trim_start_ms = start;
        payload.trim_end_ms = if end >= payload.duration_ms {
            None
        } else {
            Some(end)
        };
    } else {
        payload.trim_start_ms = 0;
        payload.trim_end_ms = None;
    }

    if payload.waveform_peaks.len() > SHARE_WAVEFORM_BINS {
        payload.waveform_peaks = downsample_waveform(&payload.waveform_peaks, SHARE_WAVEFORM_BINS);
    }

    if let Some(fp) = payload.fingerprint.as_mut() {
        let clean: String = fp
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(64)
            .collect();
        if clean.is_empty() {
            payload.fingerprint = None;
        } else {
            *fp = clean;
        }
    }
}

fn contains_file_scheme_ci(text: &str) -> bool {
    text.to_ascii_lowercase().contains("file://")
}

fn is_safe_share_url(raw: &str) -> Option<Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || contains_file_scheme_ci(trimmed) {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    match parsed.scheme() {
        "http" | "https" => {}
        _ => return None,
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    parsed.host_str()?;
    Some(parsed)
}

fn build_payload_from_entry(entry: &PrivateSoundEntry) -> SoundSharePayload {
    let waveform_peaks = downsample_waveform(&entry.waveform_peaks, SHARE_WAVEFORM_BINS);
    let fingerprint = entry
        .source_fingerprint
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| compute_fingerprint(&entry.name, entry.duration_ms, &waveform_peaks));
    let mut payload = SoundSharePayload {
        v: 1,
        name: entry.name.clone(),
        emoji: entry.emoji.clone(),
        accent_color: entry.accent_color,
        category: entry.category.clone(),
        duration_ms: entry.duration_ms,
        trim_start_ms: entry.trim_start_ms,
        trim_end_ms: entry.trim_end_ms,
        fade_in_ms: entry.fade_in_ms,
        fade_out_ms: entry.fade_out_ms,
        gain: entry.gain,
        auto_normalize: entry.auto_normalize,
        norm_gain: entry.norm_gain,
        waveform_peaks,
        audio_from_attachment: true,
        fingerprint: Some(fingerprint),
    };
    sanitize_payload(&mut payload);
    payload
}

/// Encodes a [`SoundSharePayload`] into a compact `gravecord-sound:v1:<base64url>` share token.
pub fn encode_sound_share_from_payload(
    payload: &SoundSharePayload,
) -> Result<String, &'static str> {
    let mut clean = payload.clone();
    sanitize_payload(&mut clean);
    let json = serde_json::to_string(&clean).map_err(|_| "failed to serialize share payload")?;
    if json.len() > MAX_SHARE_JSON_LEN {
        return Err("share payload exceeds maximum size");
    }
    if contains_file_scheme_ci(&json) {
        return Err("share payload must not contain file:// references");
    }
    let encoded = URL_SAFE_NO_PAD.encode(json.as_bytes());
    if encoded.len() > MAX_SHARE_TOKEN_LEN {
        return Err("share token exceeds maximum length");
    }
    let mut token = String::with_capacity(SOUND_SHARE_PREFIX.len() + encoded.len());
    token.push_str(SOUND_SHARE_PREFIX);
    token.push_str(&encoded);
    Ok(token)
}

/// Encodes a [`PrivateSoundEntry`] into a compact `gravecord-sound:v1:<base64url>` share token.
pub fn encode_sound_share(entry: &PrivateSoundEntry) -> Result<String, &'static str> {
    let payload = build_payload_from_entry(entry);
    encode_sound_share_from_payload(&payload)
}

/// Finds the byte span `(start, end)` of the first `gravecord-sound:v1:<token>` in `content`.
fn find_share_token_span(content: &str) -> Option<(usize, usize)> {
    let start = content.find(SOUND_SHARE_PREFIX)?;
    let body_start = start + SOUND_SHARE_PREFIX.len();
    let tail = &content[body_start..];
    let body_len = tail
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .unwrap_or(tail.len());
    if body_len == 0 {
        return None;
    }
    Some((start, body_start + body_len))
}

/// Parses and strictly validates the first `gravecord-sound:v1:...` token inside message content.
pub fn parse_sound_share(content: &str) -> Option<SoundSharePayload> {
    let (start, end) = find_share_token_span(content)?;
    let token = &content[start + SOUND_SHARE_PREFIX.len()..end];
    if token.is_empty() || token.len() > MAX_SHARE_TOKEN_LEN {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD.decode(token.as_bytes()).ok()?;
    if decoded.is_empty() || decoded.len() > MAX_SHARE_JSON_LEN {
        return None;
    }
    let json = std::str::from_utf8(&decoded).ok()?;
    if contains_file_scheme_ci(json) {
        return None;
    }
    let mut payload: SoundSharePayload = serde_json::from_str(json).ok()?;
    if payload.v != 1 {
        return None;
    }
    sanitize_payload(&mut payload);
    Some(payload)
}

/// Removes any `gravecord-sound:v1:...` token(s) from message content and tidies excess whitespace.
pub fn strip_sound_share_token(content: &str) -> String {
    let mut remaining = content.to_owned();
    while let Some((start, end)) = find_share_token_span(&remaining) {
        remaining.replace_range(start..end, " ");
    }
    let mut out_lines = Vec::new();
    for line in remaining.lines() {
        let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !collapsed.is_empty() {
            out_lines.push(collapsed);
        }
    }
    out_lines.join("\n")
}

fn has_supported_audio_extension(filename: &str) -> bool {
    let Some(ext) = Path::new(filename).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    SUPPORTED_AUDIO_EXTENSIONS
        .iter()
        .any(|allowed| *allowed == lower)
}

/// Finds the first safe HTTP(S) audio attachment URL on a Discord message.
/// Returns `(url, filename)` when a matching audio attachment is present.
pub fn resolve_sound_attachment_url(message: &dc_state::Message) -> Option<(String, String)> {
    for attachment in &message.attachments {
        let Some(safe_url) = is_safe_share_url(&attachment.url) else {
            continue;
        };
        let is_audio_mime = attachment
            .content_type
            .as_deref()
            .is_some_and(|ct| ct.trim().to_ascii_lowercase().starts_with("audio/"));
        let is_audio_ext = has_supported_audio_extension(&attachment.filename);
        if is_audio_mime || is_audio_ext {
            return Some((safe_url.to_string(), attachment.filename.clone()));
        }
    }
    None
}

/// Validates shared audio bytes for non-empty length, download ceiling, and audio magic bytes.
pub fn validate_shared_audio_bytes(bytes: &[u8]) -> Result<&'static str, &'static str> {
    if bytes.is_empty() {
        return Err("audio file is empty");
    }
    if bytes.len() > MAX_SHARE_DOWNLOAD_BYTES {
        return Err("audio file exceeds maximum allowed size");
    }
    validate_audio_magic(bytes).ok_or("unsupported or invalid audio format")
}

/// Downloads shared audio via an isolated HTTP client (no cookies, zero Discord auth headers,
/// 15 s timeout, and strict streaming ceiling of [`MAX_SHARE_DOWNLOAD_BYTES`]).
pub fn download_shared_audio_isolated(url: &str) -> Result<(Vec<u8>, &'static str), String> {
    let safe_url = is_safe_share_url(url)
        .ok_or_else(|| "rejected unsafe or non-http(s) audio URL".to_owned())?;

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
            .timeout(DOWNLOAD_TIMEOUT)
            .redirect(redirect_policy)
            .build()
            .map_err(|e| format!("failed to build download client: {e}"))?;

        let mut response = client
            .get(safe_url)
            .send()
            .await
            .map_err(|e| format!("failed to download shared sound: {e}"))?;

        if !response.status().is_success() {
            return Err(format!("download failed with HTTP {}", response.status()));
        }

        if let Some(len) = response.content_length()
            && len > MAX_SHARE_DOWNLOAD_BYTES as u64
        {
            return Err("audio file exceeds maximum allowed size".to_owned());
        }

        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| format!("failed reading shared audio body: {e}"))?
        {
            if bytes.len().saturating_add(chunk.len()) > MAX_SHARE_DOWNLOAD_BYTES {
                return Err("audio file exceeds maximum allowed size".to_owned());
            }
            bytes.extend_from_slice(&chunk);
        }

        let ext = validate_shared_audio_bytes(&bytes).map_err(str::to_owned)?;
        Ok((bytes, ext))
    })
}

fn sanitize_filename_slug(name: &str) -> String {
    let mut slug = String::with_capacity(name.len().min(48));
    let mut last_dash = false;
    for ch in name.trim().chars() {
        if slug.len() >= 48 {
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
        "sound".to_owned()
    } else {
        slug
    }
}

/// Prepares a private sound for Discord upload.
///
/// Returns `(share_code, upload_file_path, upload_filename, is_temp_file)`.
/// If the raw source file exceeds [`MAX_DISCORD_UPLOAD_BYTES`], it is decoded, trimmed with
/// `dc_voice::render_trimmed_pcm`, and transcoded to compact Ogg Opus (112 kbps, falling back
/// to 64 kbps if still above the upload ceiling). In that case the temp `.ogg` path is returned
/// with `is_temp_file = true`, and trim fields inside `share_code` are reset because the clip
/// is already bounced.
pub fn prepare_share_upload(
    entry: &PrivateSoundEntry,
    source_path: &Path,
) -> Result<(String, PathBuf, String, bool), String> {
    let meta = std::fs::metadata(source_path)
        .map_err(|e| format!("could not read source audio metadata: {e}"))?;
    if !meta.is_file() {
        return Err("source audio path is not a file".to_owned());
    }

    let slug = sanitize_filename_slug(&entry.name);
    let source_ext = source_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .filter(|e| {
            SUPPORTED_AUDIO_EXTENSIONS
                .iter()
                .any(|allowed| *allowed == e)
        })
        .unwrap_or_else(|| "ogg".to_owned());

    if meta.len() <= MAX_DISCORD_UPLOAD_BYTES as u64 {
        let share_code = encode_sound_share(entry).map_err(str::to_owned)?;
        let filename = format!("{slug}.{source_ext}");
        return Ok((share_code, source_path.to_path_buf(), filename, false));
    }

    // Smart Auto-Fit: decode, render trimmed selection, and encode compact Ogg Opus.
    let raw_bytes =
        std::fs::read(source_path).map_err(|e| format!("failed to read source audio file: {e}"))?;
    let pcm = dc_voice::decode_audio_to_48k_mono(&raw_bytes, Some(source_ext.as_str()))
        .map_err(|e| format!("failed to decode audio for auto-fit: {e}"))?;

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
    let trimmed = dc_voice::render_trimmed_pcm(&pcm, &spec);
    if trimmed.is_empty() {
        return Err("trimmed sound contains no audio samples".to_owned());
    }

    let mut ogg_bytes = dc_voice::encode_ogg_opus_48k_mono(&trimmed, AUTO_FIT_BITRATE_PRIMARY_BPS)
        .map_err(|e| format!("failed to encode Ogg Opus: {e}"))?;
    if ogg_bytes.len() > MAX_DISCORD_UPLOAD_BYTES {
        ogg_bytes = dc_voice::encode_ogg_opus_48k_mono(&trimmed, AUTO_FIT_BITRATE_FALLBACK_BPS)
            .map_err(|e| format!("failed to encode compact Ogg Opus: {e}"))?;
    }
    if ogg_bytes.len() > MAX_DISCORD_UPLOAD_BYTES {
        return Err("sound is still too large for Discord upload after compression".to_owned());
    }

    let temp_filename = format!("gravecord-share-{}-{}.ogg", slug, Uuid::new_v4().simple());
    let temp_path = std::env::temp_dir().join(temp_filename);
    std::fs::write(&temp_path, &ogg_bytes)
        .map_err(|e| format!("failed to write temporary share clip: {e}"))?;

    let mut bounced_payload = build_payload_from_entry(entry);
    bounced_payload.duration_ms = entry
        .effective_duration_ms()
        .max(((trimmed.len() as u64) * 1000 / 48_000).min(u32::MAX as u64) as u32);
    bounced_payload.trim_start_ms = 0;
    bounced_payload.trim_end_ms = None;
    bounced_payload.fade_in_ms = 0;
    bounced_payload.fade_out_ms = 0;
    bounced_payload.gain = 1.0;
    bounced_payload.norm_gain = 1.0;
    bounced_payload.fingerprint = Some(compute_fingerprint(
        &bounced_payload.name,
        bounced_payload.duration_ms,
        &bounced_payload.waveform_peaks,
    ));

    let share_code = match encode_sound_share_from_payload(&bounced_payload) {
        Ok(code) => code,
        Err(err) => {
            let _ = std::fs::remove_file(&temp_path);
            return Err(err.to_owned());
        }
    };

    let upload_filename = format!("{slug}.ogg");
    Ok((share_code, temp_path, upload_filename, true))
}

/// Checks whether a shared payload already exists in the user's library (by fingerprint first,
/// then by normalized name + duration).
pub fn find_duplicate_in_library<'a>(
    lib: &'a PrivateSoundLibrary,
    payload: &SoundSharePayload,
) -> Option<&'a PrivateSoundEntry> {
    let payload_fp = payload
        .fingerprint
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            compute_fingerprint(&payload.name, payload.duration_ms, &payload.waveform_peaks)
        });

    if let Some(hit) = lib.sounds.iter().find(|entry| {
        if let Some(ref existing_fp) = entry.source_fingerprint
            && existing_fp == &payload_fp
        {
            return true;
        }
        let peaks = downsample_waveform(&entry.waveform_peaks, SHARE_WAVEFORM_BINS);
        compute_fingerprint(&entry.name, entry.duration_ms, &peaks) == payload_fp
    }) {
        return Some(hit);
    }

    let needle_name = payload.name.trim().to_ascii_lowercase();
    lib.sounds.iter().find(|entry| {
        entry.duration_ms == payload.duration_ms
            && entry.name.trim().to_ascii_lowercase() == needle_name
    })
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Converts a [`SoundSharePayload`] into a new local [`PrivateSoundEntry`].
/// The caller sets `file_rel_path` once the downloaded audio is persisted to disk.
pub fn payload_to_entry(
    payload: &SoundSharePayload,
    shared_by: Option<String>,
) -> PrivateSoundEntry {
    let mut clean = payload.clone();
    sanitize_payload(&mut clean);
    let fingerprint = clean.fingerprint.clone().unwrap_or_else(|| {
        compute_fingerprint(&clean.name, clean.duration_ms, &clean.waveform_peaks)
    });
    let mut entry = PrivateSoundEntry {
        id: Uuid::new_v4().to_string(),
        name: clean.name,
        emoji: clean.emoji,
        accent_color: clean.accent_color,
        category: clean.category,
        file_rel_path: String::new(),
        duration_ms: clean.duration_ms,
        trim_start_ms: clean.trim_start_ms,
        trim_end_ms: clean.trim_end_ms,
        fade_in_ms: clean.fade_in_ms,
        fade_out_ms: clean.fade_out_ms,
        gain: clean.gain,
        auto_normalize: clean.auto_normalize,
        norm_gain: clean.norm_gain,
        loop_enabled: false,
        favorite: false,
        hotkey: None,
        waveform_peaks: clean.waveform_peaks,
        shared_by: shared_by.and_then(|s| {
            let trimmed: String = s.trim().chars().take(64).collect();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        }),
        source_fingerprint: Some(fingerprint),
        created_at: now_unix_secs(),
    };
    entry.sanitized();
    entry
}

/// Exports a private sound and its raw audio bytes as a standalone `.gcsound` bundle.
/// Binary layout: `b"GCSD\x01"` + `u32 LE header_len` + JSON [`SoundSharePayload`] + raw audio bytes.
pub fn export_gcsound_bundle(
    entry: &PrivateSoundEntry,
    audio_bytes: &[u8],
) -> Result<Vec<u8>, String> {
    validate_shared_audio_bytes(audio_bytes).map_err(str::to_owned)?;
    let mut payload = build_payload_from_entry(entry);
    payload.audio_from_attachment = false;
    let header_json = serde_json::to_vec(&payload)
        .map_err(|e| format!("failed to serialize bundle header: {e}"))?;
    if header_json.len() > MAX_SHARE_JSON_LEN {
        return Err("bundle header exceeds maximum size".to_owned());
    }
    let header_str = std::str::from_utf8(&header_json)
        .map_err(|_| "bundle header is not valid UTF-8".to_owned())?;
    if contains_file_scheme_ci(header_str) {
        return Err("bundle header must not contain file:// references".to_owned());
    }
    let header_len =
        u32::try_from(header_json.len()).map_err(|_| "bundle header length overflow".to_owned())?;

    let mut out =
        Vec::with_capacity(GCSOUND_MAGIC.len() + 4 + header_json.len() + audio_bytes.len());
    out.extend_from_slice(GCSOUND_MAGIC);
    out.extend_from_slice(&header_len.to_le_bytes());
    out.extend_from_slice(&header_json);
    out.extend_from_slice(audio_bytes);
    Ok(out)
}

/// Imports and validates an offline `.gcsound` bundle into `(payload, audio_bytes, canonical_ext)`.
pub fn import_gcsound_bundle(
    bytes: &[u8],
) -> Result<(SoundSharePayload, Vec<u8>, &'static str), String> {
    let min_len = GCSOUND_MAGIC.len() + 4;
    if bytes.len() < min_len || &bytes[..GCSOUND_MAGIC.len()] != GCSOUND_MAGIC {
        return Err("invalid .gcsound bundle header".to_owned());
    }
    let len_bytes: [u8; 4] = bytes[GCSOUND_MAGIC.len()..min_len]
        .try_into()
        .map_err(|_| "truncated .gcsound header length".to_owned())?;
    let header_len = u32::from_le_bytes(len_bytes) as usize;
    if header_len == 0 || header_len > MAX_SHARE_JSON_LEN {
        return Err("invalid .gcsound header size".to_owned());
    }
    let audio_start = min_len
        .checked_add(header_len)
        .ok_or_else(|| "overflow reading .gcsound bundle".to_owned())?;
    if audio_start >= bytes.len() {
        return Err("truncated .gcsound bundle body".to_owned());
    }
    let header_json = std::str::from_utf8(&bytes[min_len..audio_start])
        .map_err(|_| "invalid UTF-8 in .gcsound header".to_owned())?;
    if contains_file_scheme_ci(header_json) {
        return Err("rejected unsafe file:// reference in .gcsound bundle".to_owned());
    }
    let mut payload: SoundSharePayload = serde_json::from_str(header_json)
        .map_err(|e| format!("failed to parse .gcsound metadata: {e}"))?;
    if payload.v != 1 {
        return Err("unsupported .gcsound bundle version".to_owned());
    }
    sanitize_payload(&mut payload);

    let audio_bytes = &bytes[audio_start..];
    let ext = validate_shared_audio_bytes(audio_bytes).map_err(str::to_owned)?;
    Ok((payload, audio_bytes.to_vec(), ext))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use dc_state::{Attachment, Id, Message, MessageState, User, message_kinds::MessageExtra};

    fn sample_entry() -> PrivateSoundEntry {
        PrivateSoundEntry {
            id: "entry-1".to_owned(),
            name: "Vine Boom".to_owned(),
            emoji: Some("💥".to_owned()),
            accent_color: 0xEB459E,
            category: "Memes".to_owned(),
            file_rel_path: "vine_boom.ogg".to_owned(),
            duration_ms: 2_400,
            trim_start_ms: 100,
            trim_end_ms: Some(2_000),
            fade_in_ms: 15,
            fade_out_ms: 40,
            gain: 1.25,
            auto_normalize: true,
            norm_gain: 0.9,
            loop_enabled: false,
            favorite: true,
            hotkey: None,
            waveform_peaks: (0..64).map(|i| ((i * 4) % 255) as u8).collect(),
            shared_by: None,
            source_fingerprint: None,
            created_at: 1_700_000_000,
        }
    }

    fn dummy_message(attachments: Vec<Attachment>) -> Message {
        Message {
            id: 1,
            channel_id: 2,
            state: MessageState::Sent,
            author: User::default(),
            content: String::new(),
            edited: false,
            edited_at: None,
            referenced: None,
            attachments,
            embeds: Vec::new(),
            reactions: Vec::new(),
            timestamp: Utc::now(),
            kind: 0,
            flags: 0,
            webhook_id: None,
            application_id: None,
            mentions: 0,
            mention_roles: 0,
            mention_everyone: false,
            mention_user_ids: Vec::new(),
            mention_role_ids: Vec::new(),
            blocked: false,
            ignored: false,
            forwarded: None,
            pinned: false,
            reference_id: None,
            reference_channel_id: None,
            reference_guild_id: None,
            sticker_items: Vec::new(),
            extra: MessageExtra::default(),
            nonce: None,
        }
    }

    #[test]
    fn share_round_trip_preserves_metadata_and_downsamples_waveform() {
        let entry = sample_entry();
        let token = encode_sound_share(&entry).expect("encode should succeed");
        assert!(token.starts_with(SOUND_SHARE_PREFIX));

        let message_text = format!("Check this out!\n{token}");
        let parsed = parse_sound_share(&message_text).expect("parse should succeed");
        assert_eq!(parsed.v, 1);
        assert_eq!(parsed.name, "Vine Boom");
        assert_eq!(parsed.emoji.as_deref(), Some("💥"));
        assert_eq!(parsed.accent_color, 0xEB459E);
        assert_eq!(parsed.category, "Memes");
        assert_eq!(parsed.duration_ms, 2_400);
        assert_eq!(parsed.trim_start_ms, 100);
        assert_eq!(parsed.trim_end_ms, Some(2_000));
        assert_eq!(parsed.fade_in_ms, 15);
        assert_eq!(parsed.fade_out_ms, 40);
        assert_eq!(parsed.waveform_peaks.len(), SHARE_WAVEFORM_BINS);
        assert!(parsed.audio_from_attachment);
        assert!(parsed.fingerprint.is_some());
    }

    #[test]
    fn parse_rejects_file_scheme_in_payload() {
        let bad_json =
            r#"{"v":1,"name":"file:///etc/passwd","category":"Memes","duration_ms":1000}"#;
        let token = format!(
            "{SOUND_SHARE_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(bad_json.as_bytes())
        );
        assert!(parse_sound_share(&token).is_none());

        let bad_upper =
            r#"{"v":1,"name":"FILE://C:/secret.wav","category":"Memes","duration_ms":1000}"#;
        let token_upper = format!(
            "{SOUND_SHARE_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(bad_upper.as_bytes())
        );
        assert!(parse_sound_share(&token_upper).is_none());
    }

    #[test]
    fn duplicate_detection_matches_fingerprint_and_name_duration() {
        let entry = sample_entry();
        let token = encode_sound_share(&entry).expect("encode");
        let payload = parse_sound_share(&token).expect("parse");

        let mut lib = PrivateSoundLibrary::default();
        assert!(find_duplicate_in_library(&lib, &payload).is_none());

        lib.sounds.push(entry.clone());
        let found = find_duplicate_in_library(&lib, &payload).expect("should match fingerprint");
        assert_eq!(found.id, "entry-1");

        let mut renamed_payload = payload.clone();
        renamed_payload.fingerprint = None;
        renamed_payload.waveform_peaks = vec![1, 2, 3];
        renamed_payload.name = "  vine boom  ".to_owned();
        let found_fallback = find_duplicate_in_library(&lib, &renamed_payload)
            .expect("should match normalized name and duration");
        assert_eq!(found_fallback.id, "entry-1");
    }

    #[test]
    fn resolve_attachment_url_filters_unsafe_and_non_audio() {
        let msg = dummy_message(vec![
            Attachment {
                filename: "evil.ogg".to_owned(),
                url: "file:///tmp/evil.ogg".to_owned(),
                content_type: Some("audio/ogg".to_owned()),
                ..Attachment::default()
            },
            Attachment {
                filename: "cred.ogg".to_owned(),
                url: "https://user:pass@cdn.discordapp.com/cred.ogg".to_owned(),
                content_type: Some("audio/ogg".to_owned()),
                ..Attachment::default()
            },
            Attachment {
                filename: "image.png".to_owned(),
                url: "https://cdn.discordapp.com/attachments/1/2/image.png".to_owned(),
                content_type: Some("image/png".to_owned()),
                ..Attachment::default()
            },
            Attachment {
                filename: "boom.mp3".to_owned(),
                url: "https://cdn.discordapp.com/attachments/1/2/boom.mp3".to_owned(),
                content_type: None,
                ..Attachment::default()
            },
        ]);

        let resolved = resolve_sound_attachment_url(&msg).expect("should find safe audio");
        assert_eq!(
            resolved.0,
            "https://cdn.discordapp.com/attachments/1/2/boom.mp3"
        );
        assert_eq!(resolved.1, "boom.mp3");
    }

    #[test]
    fn validate_audio_magic_rejects_empty_and_non_audio() {
        assert!(validate_shared_audio_bytes(&[]).is_err());
        assert!(validate_shared_audio_bytes(b"not an audio file at all").is_err());

        let ogg_header = b"OggS\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00";
        assert_eq!(validate_shared_audio_bytes(ogg_header), Ok("ogg"));
    }

    #[test]
    fn gcsound_bundle_round_trip() {
        let entry = sample_entry();
        let ogg_bytes = b"OggS\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00fake-opus-frames".to_vec();
        let bundle = export_gcsound_bundle(&entry, &ogg_bytes).expect("export bundle");
        let (payload, decoded_audio, ext) = import_gcsound_bundle(&bundle).expect("import bundle");
        assert_eq!(ext, "ogg");
        assert_eq!(decoded_audio, ogg_bytes);
        assert_eq!(payload.name, entry.name);
        assert!(!payload.audio_from_attachment);
    }

    #[test]
    fn strip_sound_share_token_removes_token_and_cleans_whitespace() {
        let entry = sample_entry();
        let token = encode_sound_share(&entry).expect("encode");
        let raw = format!("Hey   listen to this   {token}   so good!");
        assert_eq!(strip_sound_share_token(&raw), "Hey listen to this so good!");
        assert_eq!(strip_sound_share_token(&token), "");
    }
}
