//! Portable Windows self-update staging, hardened ZIP extraction, checksum parsing, and atomic swap.
//!
//! Zero external installers are required: Windows allows renaming a running `.exe`, so we rename
//! `gravecord.exe` -> `gravecord.exe.old`, move the verified new binary into place, sync updated
//! runtime assets (`app/assets/`, `*.dll`, `LICENSE`) without ever touching `storage.json` or caches,
//! and relaunch. On failure mid-swap, `gravecord.exe.old` is restored automatically.

use anyhow::{Context, Result, bail};
use crc32fast::Hasher as Crc32;
use flate2::read::DeflateDecoder;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

const STAGING_DIR_NAME: &str = ".update_staging";
const OLD_EXE_SUFFIX: &str = ".old";

/// Returns the portable installation directory when `exe` is a writable portable folder
/// (no `install.manifest` and not inside a Cargo `target/debug` or `target/release` build dir).
pub fn portable_dir(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    if dir.join("install.manifest").is_file() {
        return None;
    }
    let normalized = dir
        .to_string_lossy()
        .to_ascii_lowercase()
        .replace('/', "\\");
    if normalized.ends_with("\\target\\debug")
        || normalized.ends_with("\\target\\release")
        || normalized.contains("\\target\\debug\\")
        || normalized.contains("\\target\\release\\")
    {
        return None;
    }
    is_dir_writable(dir).then(|| dir.to_owned())
}

fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".gc_write_probe_{}", std::process::id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Removes leftover `gravecord.exe.old` and `.update_staging/` from a prior portable self-update.
pub fn cleanup_stale_portable_update(exe: &Path) {
    let Some(dir) = exe.parent() else {
        return;
    };
    if let Some(name) = exe.file_name().and_then(|n| n.to_str()) {
        let old = dir.join(format!("{name}{OLD_EXE_SUFFIX}"));
        if old.exists() {
            let _ = std::fs::remove_file(&old);
        }
    }
    let staging = dir.join(STAGING_DIR_NAME);
    if staging.exists() {
        let _ = std::fs::remove_dir_all(&staging);
    }
}

/// Staging directory next to the running portable executable.
pub fn staging_dir_for(exe_dir: &Path) -> PathBuf {
    exe_dir.join(STAGING_DIR_NAME)
}

/// Parses a `SHA256SUMS.txt` or single-hash `.sha256` file for `asset_name`.
pub fn parse_sha256sums(text: &str, asset_name: &str) -> Option<[u8; 32]> {
    let wanted = asset_name.trim().to_ascii_lowercase();
    let mut single_hash: Option<[u8; 32]> = None;
    let mut non_empty_lines = 0usize;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        non_empty_lines += 1;
        let mut parts = line.split_whitespace();
        let Some(hex) = parts.next() else {
            continue;
        };
        let Ok(hash) = super::decode_hash(hex) else {
            continue;
        };
        if let Some(file_part) = parts.next() {
            let cleaned = file_part
                .trim_start_matches('*')
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(file_part)
                .to_ascii_lowercase();
            if cleaned == wanted {
                return Some(hash);
            }
        } else {
            single_hash = Some(hash);
        }
    }
    if non_empty_lines == 1 {
        return single_hash;
    }
    None
}

/// Verifies that `path` starts with a Windows PE `MZ` header and is non-empty.
pub fn verify_pe_header(path: &Path) -> Result<()> {
    let mut file = File::open(path).context("could not open executable for PE check")?;
    let mut magic = [0u8; 2];
    file.read_exact(&mut magic)
        .context("executable is truncated")?;
    if &magic != b"MZ" {
        bail!("staged executable does not have a valid Windows PE (MZ) header");
    }
    Ok(())
}

fn is_protected_user_path(rel: &Path) -> bool {
    let Some(first) = rel.components().next() else {
        return true;
    };
    let top = first.as_os_str().to_string_lossy().to_ascii_lowercase();
    matches!(
        top.as_str(),
        "storage.json"
            | "storage.json.bak"
            | "panic.log"
            | "logs"
            | "update"
            | "local_cosmetics_cache"
            | "cache"
    ) || top.ends_with(".log")
}

fn sanitize_zip_rel(name: &str) -> Result<Option<PathBuf>> {
    if name.is_empty() || name.contains('\0') {
        bail!("zip entry has an invalid name");
    }
    if name.ends_with('/') || name.ends_with('\\') {
        return Ok(None);
    }
    let normalized = name.replace('\\', "/");
    if normalized.starts_with('/') || normalized.as_bytes().get(1) == Some(&b':') {
        bail!("zip entry {name:?} uses an absolute path");
    }
    let mut out = PathBuf::new();
    for seg in normalized.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            bail!("zip entry {name:?} contains path traversal");
        }
        out.push(seg);
    }
    if out.as_os_str().is_empty() {
        return Ok(None);
    }
    Ok(Some(out))
}

struct ZipEntry {
    rel: PathBuf,
    compression: u16,
    crc32: u32,
    comp_size: u64,
    uncomp_size: u64,
    local_header_offset: u64,
}

fn read_u16_le(buf: &[u8], off: usize) -> Result<u16> {
    let slice: [u8; 2] = buf
        .get(off..off + 2)
        .and_then(|s| s.try_into().ok())
        .context("unexpected end of zip header")?;
    Ok(u16::from_le_bytes(slice))
}

fn read_u32_le(buf: &[u8], off: usize) -> Result<u32> {
    let slice: [u8; 4] = buf
        .get(off..off + 4)
        .and_then(|s| s.try_into().ok())
        .context("unexpected end of zip header")?;
    Ok(u32::from_le_bytes(slice))
}

/// Extracts a portable ZIP archive into `staging_dir` using pure Rust (`flate2` + `crc32fast`).
/// - Rejects path traversal, absolute paths, and CRC mismatches.
/// - Strips a single top-level wrapper directory (e.g. `Gravecord/gravecord.exe` -> `gravecord.exe`) if present.
/// - Refuses to overwrite/stage user data paths (`storage.json`, `logs/`, etc.).
/// - Validates that `gravecord.exe` exists and has a valid `MZ` PE header.
pub fn extract_portable_zip(zip_path: &Path, staging_dir: &Path) -> Result<()> {
    const MAX_ZIP_ENTRIES: usize = 8192;
    const MAX_ENTRY_BYTES: u64 = 512 * 1024 * 1024;

    let mut file = File::open(zip_path).context("could not open portable update zip")?;
    let file_len = file.metadata()?.len();
    if file_len < 22 {
        bail!("portable update zip is truncated");
    }
    let tail_len = file_len.min(65_557) as usize;
    file.seek(SeekFrom::Start(file_len - tail_len as u64))?;
    let mut tail = vec![0u8; tail_len];
    file.read_exact(&mut tail)?;

    let eocd_pos = (0..=tail.len().saturating_sub(22))
        .rev()
        .find(|&i| &tail[i..i + 4] == b"PK\x05\x06")
        .context("portable update zip has no central directory")?;
    let total_entries = read_u16_le(&tail, eocd_pos + 10)? as usize;
    let cd_size = read_u32_le(&tail, eocd_pos + 12)? as u64;
    let cd_offset = read_u32_le(&tail, eocd_pos + 16)? as u64;

    if total_entries == 0 || total_entries > MAX_ZIP_ENTRIES {
        bail!("portable update zip entry count out of range ({total_entries})");
    }
    if cd_offset.saturating_add(cd_size) > file_len {
        bail!("portable update zip central directory is out of bounds");
    }

    file.seek(SeekFrom::Start(cd_offset))?;
    let mut cd = vec![0u8; cd_size as usize];
    file.read_exact(&mut cd)?;

    let mut entries = Vec::with_capacity(total_entries);
    let mut pos = 0usize;
    for _ in 0..total_entries {
        if pos + 46 > cd.len() || &cd[pos..pos + 4] != b"PK\x01\x02" {
            bail!("corrupt central directory entry in portable zip");
        }
        let compression = read_u16_le(&cd, pos + 10)?;
        let crc32 = read_u32_le(&cd, pos + 16)?;
        let comp_size = read_u32_le(&cd, pos + 20)? as u64;
        let uncomp_size = read_u32_le(&cd, pos + 24)? as u64;
        let name_len = read_u16_le(&cd, pos + 28)? as usize;
        let extra_len = read_u16_le(&cd, pos + 30)? as usize;
        let comment_len = read_u16_le(&cd, pos + 32)? as usize;
        let local_header_offset = read_u32_le(&cd, pos + 42)? as u64;
        let name_start = pos + 46;
        let name_end = name_start + name_len;
        if name_end + extra_len + comment_len > cd.len() {
            bail!("truncated central directory entry in portable zip");
        }
        let name = std::str::from_utf8(&cd[name_start..name_end])
            .context("zip entry name is not valid UTF-8")?;
        pos = name_end + extra_len + comment_len;

        if uncomp_size > MAX_ENTRY_BYTES || comp_size > MAX_ENTRY_BYTES {
            bail!("zip entry {name:?} exceeds maximum allowed size");
        }
        if let Some(rel) = sanitize_zip_rel(name)? {
            entries.push(ZipEntry {
                rel,
                compression,
                crc32,
                comp_size,
                uncomp_size,
                local_header_offset,
            });
        }
    }

    // Strip single top-level wrapper folder if every entry shares it and `gravecord.exe` isn't already at root.
    let strip_prefix: Option<PathBuf> = {
        let has_root_exe = entries.iter().any(|e| {
            e.rel.components().count() == 1
                && e.rel
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case("gravecord.exe"))
        });
        if has_root_exe {
            None
        } else {
            let mut first_comp: Option<Component<'_>> = None;
            let all_share = !entries.is_empty()
                && entries.iter().all(|e| {
                    let mut comps = e.rel.components();
                    let Some(c) = comps.next() else {
                        return false;
                    };
                    if comps.next().is_none() {
                        return false;
                    }
                    match first_comp {
                        None => {
                            first_comp = Some(c);
                            true
                        }
                        Some(prev) => prev == c,
                    }
                });
            all_share
                .then(|| first_comp.map(|c| PathBuf::from(c.as_os_str())))
                .flatten()
        }
    };

    if staging_dir.exists() {
        std::fs::remove_dir_all(staging_dir)?;
    }
    std::fs::create_dir_all(staging_dir)?;

    let mut local_hdr = [0u8; 30];
    for entry in entries {
        let rel = match &strip_prefix {
            Some(prefix) => entry
                .rel
                .strip_prefix(prefix)
                .unwrap_or(&entry.rel)
                .to_path_buf(),
            None => entry.rel,
        };
        if rel.as_os_str().is_empty() || is_protected_user_path(&rel) {
            continue;
        }
        file.seek(SeekFrom::Start(entry.local_header_offset))?;
        file.read_exact(&mut local_hdr)?;
        if &local_hdr[0..4] != b"PK\x03\x04" {
            bail!("invalid local file header in portable zip");
        }
        let l_name_len = read_u16_le(&local_hdr, 26)? as u64;
        let l_extra_len = read_u16_le(&local_hdr, 28)? as u64;
        let data_offset = entry
            .local_header_offset
            .checked_add(30)
            .and_then(|v| v.checked_add(l_name_len))
            .and_then(|v| v.checked_add(l_extra_len))
            .context("zip offset overflow")?;
        if data_offset.saturating_add(entry.comp_size) > file_len {
            bail!("zip entry data extends past end of archive");
        }
        file.seek(SeekFrom::Start(data_offset))?;
        let mut comp_buf = vec![0u8; entry.comp_size as usize];
        file.read_exact(&mut comp_buf)?;

        let out_bytes = match entry.compression {
            0 => comp_buf,
            8 => {
                let mut decoder = DeflateDecoder::new(&comp_buf[..]);
                let mut out = Vec::with_capacity(entry.uncomp_size.min(16 * 1024 * 1024) as usize);
                decoder
                    .read_to_end(&mut out)
                    .context("failed to decompress zip entry")?;
                out
            }
            other => bail!("unsupported zip compression method {other}"),
        };
        if out_bytes.len() as u64 != entry.uncomp_size {
            bail!("zip entry {:?} decompressed size mismatch", rel);
        }
        let mut crc = Crc32::new();
        crc.update(&out_bytes);
        if crc.finalize() != entry.crc32 {
            bail!("zip entry {:?} CRC-32 checksum mismatch", rel);
        }

        let dest = staging_dir.join(&rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out_file = File::create(&dest)?;
        out_file.write_all(&out_bytes)?;
        out_file.flush()?;
    }

    let staged_exe = staging_dir.join("gravecord.exe");
    if !staged_exe.is_file() {
        bail!("portable update zip did not contain gravecord.exe");
    }
    verify_pe_header(&staged_exe)?;
    Ok(())
}

/// Stages a standalone `gravecord.exe` into `staging_dir` after verifying its PE header.
pub fn stage_portable_exe(exe_path: &Path, staging_dir: &Path) -> Result<()> {
    verify_pe_header(exe_path)?;
    if staging_dir.exists() {
        std::fs::remove_dir_all(staging_dir)?;
    }
    std::fs::create_dir_all(staging_dir)?;
    std::fs::copy(exe_path, staging_dir.join("gravecord.exe"))
        .context("could not stage downloaded gravecord.exe")?;
    Ok(())
}

fn sync_dir_contents(src: &Path, dst: &Path) -> Result<()> {
    if !src.is_dir() {
        return Ok(());
    }
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        if src_path.is_dir() {
            sync_dir_contents(&src_path, &dst_path)?;
        } else if src_path.is_file() {
            std::fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

/// Atomically swaps `exe_path` with `staging_dir/gravecord.exe`, syncs updated assets/DLLs
/// without touching user data (`storage.json`, caches, logs), and rolls back automatically if
/// replacing the executable fails.
pub fn apply_portable_update(exe_path: &Path, staging_dir: &Path) -> Result<()> {
    let exe_dir = exe_path
        .parent()
        .context("running executable has no parent directory")?;
    let exe_name = exe_path
        .file_name()
        .and_then(|n| n.to_str())
        .context("running executable has no file name")?;
    let staged_exe = staging_dir.join("gravecord.exe");
    if !staged_exe.is_file() {
        bail!("staged update is missing gravecord.exe");
    }
    verify_pe_header(&staged_exe)?;

    let old_exe = exe_dir.join(format!("{exe_name}{OLD_EXE_SUFFIX}"));
    if old_exe.exists() {
        let _ = std::fs::remove_file(&old_exe);
    }

    std::fs::rename(exe_path, &old_exe)
        .context("could not move running gravecord.exe to gravecord.exe.old")?;

    let move_result = std::fs::rename(&staged_exe, exe_path)
        .or_else(|_| std::fs::copy(&staged_exe, exe_path).map(drop));
    if let Err(error) = move_result {
        let _ = std::fs::rename(&old_exe, exe_path);
        return Err(error).context("could not place updated gravecord.exe; rolled back");
    }

    // Sync updated runtime files (`app/assets/`, `LICENSE`, bundled DLLs) while preserving user data.
    let staged_assets = staging_dir.join("app").join("assets");
    if staged_assets.is_dir()
        && let Err(error) = sync_dir_contents(&staged_assets, &exe_dir.join("app").join("assets"))
    {
        let _ = std::fs::remove_file(exe_path);
        let _ = std::fs::rename(&old_exe, exe_path);
        return Err(error).context("could not sync updated app/assets; rolled back");
    }
    if let Ok(entries) = std::fs::read_dir(staging_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            if lower == "gravecord.exe" || is_protected_user_path(Path::new(name)) {
                continue;
            }
            if lower.ends_with(".dll") || lower == "license" || lower == "license.txt" {
                let _ = std::fs::copy(&path, exe_dir.join(name));
            }
        }
    }
    Ok(())
}
