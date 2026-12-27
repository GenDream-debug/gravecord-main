//! Pure-Rust ZIP reader and writer using only `flate2` and `crc32fast` (zero new external crates).
//!
//! Used by shareable Soundboard packs (`.gcpack`) and sanitized full backups (`.gcbak`).
//! Enforces UTF-8 names (general purpose bit 11), CRC-32 verification, entry/byte limits,
//! and strict path-traversal rejection.

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use std::io::{Read, Write};
use std::path::PathBuf;

const LOCAL_HEADER_SIG: u32 = 0x0403_4b50;
const CENTRAL_HEADER_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
const UTF8_FLAG: u16 = 1 << 11;
const METHOD_STORED: u16 = 0;
const METHOD_DEFLATED: u16 = 8;

/// Returns `true` when `bytes` begins with a ZIP local file header (`PK\x03\x04`).
pub fn is_zip_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK\x03\x04")
}

/// Validates and normalizes a ZIP entry path, rejecting traversal, absolute paths,
/// Windows drive prefixes, null bytes, trailing dots/spaces, and `file://` schemes.
///
/// Returns `Ok(None)` for pure directory entries (ending in `/` or `\`).
pub fn sanitize_zip_entry_path(raw: &str) -> Result<Option<PathBuf>, String> {
    if raw.is_empty() || raw.contains('\0') {
        return Err("ZIP entry has an empty or null-containing name.".to_owned());
    }
    let lower = raw.to_ascii_lowercase();
    if lower.contains("file://") {
        return Err(format!(
            "ZIP entry '{raw}' contains forbidden file:// reference."
        ));
    }
    if raw.ends_with('/') || raw.ends_with('\\') {
        return Ok(None);
    }
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(format!("ZIP entry '{raw}' uses an absolute path."));
    }
    if normalized.as_bytes().get(1) == Some(&b':') {
        return Err(format!("ZIP entry '{raw}' uses a drive prefix."));
    }
    let mut out = PathBuf::new();
    for seg in normalized.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." || seg.contains(':') || seg.ends_with(['.', ' ']) {
            return Err(format!("ZIP entry '{raw}' contains unsafe path segment."));
        }
        out.push(seg);
    }
    if out.as_os_str().is_empty() {
        return Ok(None);
    }
    Ok(Some(out))
}

fn push_u16_le(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32_le(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn read_u16_le(buf: &[u8], off: usize) -> Result<u16, String> {
    let slice: [u8; 2] = buf
        .get(off..off + 2)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| "Unexpected end of ZIP header.".to_owned())?;
    Ok(u16::from_le_bytes(slice))
}

fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, String> {
    let slice: [u8; 4] = buf
        .get(off..off + 4)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| "Unexpected end of ZIP header.".to_owned())?;
    Ok(u32::from_le_bytes(slice))
}

/// Writes a standard ZIP archive containing `(name, data, compress)` entries.
/// Names are normalized to forward slashes and strictly validated against path traversal.
pub fn write_zip(entries: &[(&str, &[u8], bool)]) -> Result<Vec<u8>, String> {
    const DOS_TIME: u16 = 0;
    const DOS_DATE: u16 = (1 << 5) | 1; // 1980-01-01

    if entries.len() > usize::from(u16::MAX) {
        return Err("ZIP entry count exceeds 65535.".to_owned());
    }

    let mut out = Vec::new();
    let mut central = Vec::new();

    for &(raw_name, data, compress) in entries {
        let Some(sanitized) = sanitize_zip_entry_path(raw_name)? else {
            return Err(format!("ZIP entry '{raw_name}' is not a valid file path."));
        };
        let norm_name = sanitized
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let name_bytes = norm_name.as_bytes();
        if name_bytes.len() > usize::from(u16::MAX) {
            return Err(format!("ZIP entry name '{norm_name}' is too long."));
        }
        let uncomp_size = u32::try_from(data.len())
            .map_err(|_| format!("ZIP entry '{norm_name}' exceeds 4 GiB limit."))?;
        let crc = crc32fast::hash(data);

        let (method, compressed_owned);
        let payload: &[u8] = if compress && !data.is_empty() {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(data)
                .map_err(|e| format!("Failed compressing '{norm_name}': {e}"))?;
            let deflated = enc
                .finish()
                .map_err(|e| format!("Failed finishing compression for '{norm_name}': {e}"))?;
            if deflated.len() < data.len() {
                method = METHOD_DEFLATED;
                compressed_owned = deflated;
                &compressed_owned
            } else {
                method = METHOD_STORED;
                data
            }
        } else {
            method = METHOD_STORED;
            data
        };

        let comp_size = u32::try_from(payload.len())
            .map_err(|_| format!("Compressed ZIP entry '{norm_name}' exceeds 4 GiB limit."))?;
        let local_offset = u32::try_from(out.len())
            .map_err(|_| "ZIP archive exceeds 4 GiB non-ZIP64 limit.".to_owned())?;

        // Local file header
        push_u32_le(&mut out, LOCAL_HEADER_SIG);
        push_u16_le(&mut out, 20); // version needed
        push_u16_le(&mut out, UTF8_FLAG);
        push_u16_le(&mut out, method);
        push_u16_le(&mut out, DOS_TIME);
        push_u16_le(&mut out, DOS_DATE);
        push_u32_le(&mut out, crc);
        push_u32_le(&mut out, comp_size);
        push_u32_le(&mut out, uncomp_size);
        push_u16_le(&mut out, name_bytes.len() as u16);
        push_u16_le(&mut out, 0); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(payload);

        // Central directory header
        push_u32_le(&mut central, CENTRAL_HEADER_SIG);
        push_u16_le(&mut central, 20); // version made by
        push_u16_le(&mut central, 20); // version needed
        push_u16_le(&mut central, UTF8_FLAG);
        push_u16_le(&mut central, method);
        push_u16_le(&mut central, DOS_TIME);
        push_u16_le(&mut central, DOS_DATE);
        push_u32_le(&mut central, crc);
        push_u32_le(&mut central, comp_size);
        push_u32_le(&mut central, uncomp_size);
        push_u16_le(&mut central, name_bytes.len() as u16);
        push_u16_le(&mut central, 0); // extra len
        push_u16_le(&mut central, 0); // comment len
        push_u16_le(&mut central, 0); // disk number
        push_u16_le(&mut central, 0); // internal attrs
        push_u32_le(&mut central, 0); // external attrs
        push_u32_le(&mut central, local_offset);
        central.extend_from_slice(name_bytes);
    }

    let cd_offset = u32::try_from(out.len())
        .map_err(|_| "ZIP archive central directory exceeds 4 GiB limit.".to_owned())?;
    let cd_size = u32::try_from(central.len())
        .map_err(|_| "ZIP central directory exceeds 4 GiB limit.".to_owned())?;
    let count = entries.len() as u16;

    out.extend_from_slice(&central);
    push_u32_le(&mut out, EOCD_SIG);
    push_u16_le(&mut out, 0); // disk
    push_u16_le(&mut out, 0); // cd disk
    push_u16_le(&mut out, count);
    push_u16_le(&mut out, count);
    push_u32_le(&mut out, cd_size);
    push_u32_le(&mut out, cd_offset);
    push_u16_le(&mut out, 0); // comment len

    Ok(out)
}

/// Reads and validates a ZIP archive from memory, enforcing entry count, total uncompressed
/// size, strict path sanitization, and per-entry CRC-32 checksums.
pub fn read_zip(
    bytes: &[u8],
    max_entries: usize,
    max_total_uncompressed: u64,
) -> Result<Vec<(PathBuf, Vec<u8>)>, String> {
    if bytes.len() < 22 {
        return Err("ZIP archive is truncated.".to_owned());
    }
    let tail_len = bytes.len().min(65_557);
    let tail = &bytes[bytes.len() - tail_len..];
    let eocd_pos = (0..=tail.len().saturating_sub(22))
        .rev()
        .find(|&i| &tail[i..i + 4] == b"PK\x05\x06")
        .ok_or_else(|| "ZIP archive has no end-of-central-directory record.".to_owned())?;

    let total_entries = read_u16_le(tail, eocd_pos + 10)? as usize;
    let cd_size = read_u32_le(tail, eocd_pos + 12)? as usize;
    let cd_offset = read_u32_le(tail, eocd_pos + 16)? as usize;

    if total_entries > max_entries {
        return Err(format!(
            "ZIP archive entry count ({total_entries}) exceeds limit ({max_entries})."
        ));
    }
    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or_else(|| "ZIP central directory bounds overflow.".to_owned())?;
    if cd_end > bytes.len() {
        return Err("ZIP central directory extends past end of archive.".to_owned());
    }
    let cd = &bytes[cd_offset..cd_end];

    let mut out = Vec::with_capacity(total_entries);
    let mut total_uncompressed = 0u64;
    let mut pos = 0usize;

    for _ in 0..total_entries {
        if pos + 46 > cd.len() || &cd[pos..pos + 4] != b"PK\x01\x02" {
            return Err("Corrupt central directory entry in ZIP archive.".to_owned());
        }
        let method = read_u16_le(cd, pos + 10)?;
        let expected_crc = read_u32_le(cd, pos + 16)?;
        let comp_size = read_u32_le(cd, pos + 20)? as usize;
        let uncomp_size = read_u32_le(cd, pos + 24)? as u64;
        let name_len = read_u16_le(cd, pos + 28)? as usize;
        let extra_len = read_u16_le(cd, pos + 30)? as usize;
        let comment_len = read_u16_le(cd, pos + 32)? as usize;
        let local_offset = read_u32_le(cd, pos + 42)? as usize;

        let name_start = pos + 46;
        let name_end = name_start + name_len;
        let next_pos = name_end + extra_len + comment_len;
        if next_pos > cd.len() {
            return Err("Truncated central directory entry in ZIP archive.".to_owned());
        }
        let name = std::str::from_utf8(&cd[name_start..name_end])
            .map_err(|_| "ZIP entry name is not valid UTF-8.".to_owned())?;
        pos = next_pos;

        let Some(rel_path) = sanitize_zip_entry_path(name)? else {
            continue;
        };

        total_uncompressed = total_uncompressed
            .checked_add(uncomp_size)
            .ok_or_else(|| "ZIP uncompressed size overflow.".to_owned())?;
        if total_uncompressed > max_total_uncompressed {
            return Err("ZIP archive exceeds maximum allowed uncompressed size.".to_owned());
        }

        if local_offset + 30 > bytes.len()
            || &bytes[local_offset..local_offset + 4] != b"PK\x03\x04"
        {
            return Err(format!("Invalid local header for ZIP entry '{name}'."));
        }
        let l_name_len = read_u16_le(bytes, local_offset + 26)? as usize;
        let l_extra_len = read_u16_le(bytes, local_offset + 28)? as usize;
        let data_start = local_offset
            .checked_add(30)
            .and_then(|v| v.checked_add(l_name_len))
            .and_then(|v| v.checked_add(l_extra_len))
            .ok_or_else(|| "ZIP entry offset overflow.".to_owned())?;
        let data_end = data_start
            .checked_add(comp_size)
            .ok_or_else(|| "ZIP entry data bounds overflow.".to_owned())?;
        if data_end > bytes.len() {
            return Err(format!("ZIP entry '{name}' extends past end of archive."));
        }
        let comp_slice = &bytes[data_start..data_end];

        let data = match method {
            METHOD_STORED => {
                if comp_slice.len() as u64 != uncomp_size {
                    return Err(format!("Stored ZIP entry '{name}' size mismatch."));
                }
                comp_slice.to_vec()
            }
            METHOD_DEFLATED => {
                let mut decoder =
                    DeflateDecoder::new(comp_slice).take(uncomp_size.saturating_add(1));
                let mut decoded = Vec::with_capacity(uncomp_size.min(16 * 1024 * 1024) as usize);
                decoder
                    .read_to_end(&mut decoded)
                    .map_err(|e| format!("Failed inflating ZIP entry '{name}': {e}"))?;
                if decoded.len() as u64 != uncomp_size {
                    return Err(format!("Inflated ZIP entry '{name}' size mismatch."));
                }
                decoded
            }
            other => {
                return Err(format!(
                    "Unsupported ZIP compression method ({other}) for '{name}'."
                ));
            }
        };

        let actual_crc = crc32fast::hash(&data);
        if actual_crc != expected_crc {
            return Err(format!("CRC-32 mismatch for ZIP entry '{name}'."));
        }

        out.push((rel_path, data));
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zip_round_trip_stored_and_deflated() {
        let json_payload = br#"{"hello":"world","repeat":"aaaaaaaaaaaaaaaabbbbbbbbbbbbbbbb"}"#;
        let audio_payload = vec![0x4fu8, 0x67, 0x67, 0x53, 1, 2, 3, 4];
        let zip = write_zip(&[
            ("manifest.json", json_payload, true),
            ("clips/000_test.ogg", &audio_payload, false),
        ])
        .expect("write_zip");
        assert!(is_zip_magic(&zip));

        let entries = read_zip(&zip, 16, 1024 * 1024).expect("read_zip");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].0, PathBuf::from("manifest.json"));
        assert_eq!(entries[0].1, json_payload);
        assert_eq!(entries[1].0, PathBuf::from("clips/000_test.ogg"));
        assert_eq!(entries[1].1, audio_payload);
    }

    #[test]
    fn zip_rejects_path_traversal_and_absolute_paths() {
        for bad in [
            "../evil.json",
            "clips/../../evil.ogg",
            "/etc/passwd",
            "C:\\Windows\\system32\\cmd.exe",
            "file:///tmp/a.ogg",
            "dir/trailing.",
            "dir/bad\0name.ogg",
        ] {
            assert!(
                sanitize_zip_entry_path(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn read_zip_detects_crc_corruption() {
        let mut zip = write_zip(&[("a.txt", b"integrity-check", false)]).expect("write_zip");
        // Flip a byte inside the stored payload (immediately after 30-byte header + 5-byte name).
        zip[35] ^= 0xFF;
        assert!(read_zip(&zip, 8, 4096).is_err());
    }
}
