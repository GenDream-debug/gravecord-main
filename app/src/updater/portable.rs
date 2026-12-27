//! Portable Windows self-update staging, hardened ZIP extraction, checksum parsing, and atomic swap.
//!
//! Zero external installers are required: Windows allows renaming a running `.exe`, so we rename
//! `gravecord.exe` -> `gravecord.exe.old`, move the verified new binary into place, sync strictly
//! allowlisted runtime assets (`app/assets/` without `*.exe`, VC++ runtime DLLs, `LICENSE`)
//! without ever touching `storage.json`, caches, banners, logs, or unknown user files, and relaunch.
//! Before swapping, `backup_storage_file` atomically writes `storage.json.bak`. On failure mid-swap,
//! `gravecord.exe.old` is restored automatically.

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

/// Strictly parses a `SHA256SUMS.txt` file for an exact complete `asset_name`.
/// Rejects path-prefix tricks, malformed digests, duplicate entries, and conflicting hashes.
pub fn parse_sha256sums(text: &str, asset_name: &str) -> Option<[u8; 32]> {
    let wanted = asset_name.trim().to_ascii_lowercase();
    let mut found: Option<[u8; 32]> = None;
    let mut seen_exact = 0usize;

    for raw_line in text.lines() {
        let line = raw_line.trim().trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let hex = parts.next()?;
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let Ok(hash) = super::decode_hash(hex) else {
            return None;
        };
        let Some(file_part) = line
            .strip_prefix(hex)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let cleaned = file_part.trim_start_matches('*');
        // Reject path separators or traversal tricks: require an exact complete filename.
        if cleaned.contains('/') || cleaned.contains('\\') || cleaned.contains("..") {
            continue;
        }
        if cleaned.to_ascii_lowercase() == wanted {
            seen_exact += 1;
            if seen_exact > 1 {
                return None; // Duplicate entry for the same filename is rejected.
            }
            found = Some(hash);
        }
    }
    found
}

/// Verifies that `path` is a bounded x64 (AMD64) Windows PE executable.
pub fn verify_pe_header(path: &Path) -> Result<()> {
    let mut file = File::open(path).context("could not open executable for PE check")?;
    let file_len = file.metadata()?.len();
    if file_len < 128 {
        bail!("executable is too small to be a valid PE");
    }
    let mut magic = [0u8; 2];
    file.read_exact(&mut magic)
        .context("executable is truncated")?;
    if &magic != b"MZ" {
        bail!("staged executable does not have a valid Windows PE (MZ) header");
    }
    file.seek(SeekFrom::Start(0x3c))?;
    let mut bytes = [0u8; 4];
    file.read_exact(&mut bytes)?;
    let offset = u32::from_le_bytes(bytes) as u64;
    if offset < 64 || offset.saturating_add(24) > file_len {
        bail!("invalid or out-of-bounds PE offset");
    }
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(&mut bytes)?;
    if &bytes != b"PE\0\0" {
        bail!("missing PE signature");
    }
    let mut machine = [0u8; 2];
    file.read_exact(&mut machine)?;
    if u16::from_le_bytes(machine) != 0x8664 {
        bail!(
            "unsupported PE machine architecture 0x{:04x} (expected AMD64 0x8664)",
            u16::from_le_bytes(machine)
        );
    }
    Ok(())
}

fn is_allowed_runtime_dll(lower_name: &str) -> bool {
    if !lower_name.ends_with(".dll") {
        return false;
    }
    if matches!(lower_name, "concrt140.dll" | "vccorlib140.dll") {
        return true;
    }
    lower_name.starts_with("vcruntime140") || lower_name.starts_with("msvcp140")
}

fn is_protected_segment_strict(lower: &str) -> bool {
    is_protected_segment_common(lower)
        || lower.contains("token")
        || lower.contains("session")
        || lower.contains("secret")
        || lower.contains("cookie")
        || lower.contains("credential")
        || lower.contains("auth")
}

fn is_protected_segment_common(lower: &str) -> bool {
    matches!(
        lower,
        "storage.json"
            | "storage.json.bak"
            | "panic.log"
            | "logs"
            | "update"
            | "local_cosmetics_cache"
            | "private_soundboard"
            | "banners"
            | "cache"
            | "sessions"
            | "session"
            | "tokens"
            | "auth"
    ) || lower.ends_with(".log")
        || lower.ends_with(".db")
        || lower.ends_with(".db-wal")
        || lower.ends_with(".db-shm")
        || lower.ends_with(".sqlite")
        || lower.ends_with(".sqlite3")
        || lower.ends_with(".bak")
        || lower.starts_with(".env")
}

fn is_protected_user_path(rel: &Path) -> bool {
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    if parts.is_empty() {
        return true;
    }
    let under_app_assets = parts.len() >= 3 && parts[0] == "app" && parts[1] == "assets";
    if under_app_assets {
        parts[2..]
            .iter()
            .any(|seg| is_protected_segment_common(seg))
    } else {
        parts.iter().any(|seg| is_protected_segment_strict(seg))
    }
}

/// Strict allowlist for files that a portable update archive or staging directory is permitted
/// to extract or sync into the installation folder.
///
/// Allowed paths only:
/// - `gravecord.exe` (at root)
/// - `LICENSE` / `LICENSE.txt` (at root)
/// - VC++ runtime DLLs (`vcruntime140*.dll`, `msvcp140*.dll`, `concrt140.dll`, `vccorlib140.dll`)
/// - `app/assets/**` (excluding any `*.exe` and any protected user-data segment)
pub fn is_allowed_update_path(rel: &Path) -> bool {
    if is_protected_user_path(rel) {
        return false;
    }
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    if parts.is_empty() || parts.len() != rel.components().count() {
        return false;
    }
    match parts.as_slice() {
        [single] => {
            single == "gravecord.exe"
                || single == "license"
                || single == "license.txt"
                || is_allowed_runtime_dll(single)
        }
        [first, second, rest @ ..] if first == "app" && second == "assets" && !rest.is_empty() => {
            let file_name = &rest[rest.len() - 1];
            !file_name.ends_with(".exe")
        }
        _ => false,
    }
}

/// Atomically creates a `<name>.bak` backup beside `storage_path` (e.g. `storage.json` ->
/// `storage.json.bak`) using a sibling temporary file + `sync_all` + rename.
///
/// - Returns `Ok(None)` when `storage_path` does not exist yet.
/// - Never truncates or modifies the live `storage_path` if backup fails.
/// - Cleans up its temporary file on any error, leaving any prior `.bak` intact.
pub fn backup_storage_file(storage_path: &Path) -> Result<Option<PathBuf>> {
    if !storage_path.is_file() {
        return Ok(None);
    }
    let parent = storage_path
        .parent()
        .context("storage file has no parent directory")?;
    let name = storage_path
        .file_name()
        .and_then(|n| n.to_str())
        .context("storage file has no valid file name")?;
    let bak_path = parent.join(format!("{name}.bak"));
    let tmp_path = parent.join(format!("{name}.bak.tmp.{}", std::process::id()));

    let write_res = (|| -> Result<()> {
        let mut src = File::open(storage_path)
            .with_context(|| format!("could not open {} for backup", storage_path.display()))?;
        let mut tmp = File::create(&tmp_path)
            .with_context(|| format!("could not create backup temp {}", tmp_path.display()))?;
        std::io::copy(&mut src, &mut tmp)
            .with_context(|| format!("could not copy {} to backup", storage_path.display()))?;
        tmp.flush()?;
        tmp.sync_all()?;
        drop(tmp);
        std::fs::rename(&tmp_path, &bak_path).with_context(|| {
            format!(
                "could not move backup {} into place at {}",
                tmp_path.display(),
                bak_path.display()
            )
        })?;
        Ok(())
    })();

    if let Err(error) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(error);
    }
    Ok(Some(bak_path))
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
        if seg == ".." || seg.contains(':') || seg.ends_with(['.', ' ']) {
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
        if rel.as_os_str().is_empty() || !is_allowed_update_path(&rel) {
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
                let mut decoder = DeflateDecoder::new(&comp_buf[..]).take(entry.uncomp_size + 1);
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

/// Move only allowlisted files, journaling previous copies until successor spawn succeeds.
pub fn apply_portable_update(
    exe: &Path,
    stage: &Path,
    storage: Option<&Path>,
    launch: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let root = exe.parent().context("missing install directory")?;
    let local = root.join("storage.json");
    if let Some(path) = storage {
        backup_storage_file(path)?;
    }
    if storage != Some(&local) {
        backup_storage_file(&local)?;
    }
    verify_pe_header(&stage.join("gravecord.exe"))?;
    let mut files = vec![];
    let mut dirs = vec![PathBuf::new()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(stage.join(&dir))? {
            let entry = entry?;
            let rel = dir.join(entry.file_name());
            let ty = entry.file_type()?;
            if ty.is_dir() && !is_protected_user_path(&rel) {
                dirs.push(rel);
            } else if ty.is_file()
                && is_allowed_update_path(&rel)
                && !rel.to_string_lossy().eq_ignore_ascii_case("gravecord.exe")
            {
                files.push(rel);
            }
        }
    }
    files.push("gravecord.exe".into());
    let rollback = stage.join(".rollback");
    std::fs::create_dir(&rollback)?;
    let mut journal = Vec::new();
    let result = (|| -> Result<()> {
        for rel in files {
            let main = rel == Path::new("gravecord.exe");
            let dst = if main {
                exe.to_owned()
            } else {
                root.join(&rel)
            };
            for parent in dst.ancestors().take_while(|p| *p != root) {
                if parent.is_symlink() {
                    bail!("refusing linked update path");
                }
            }
            let src = stage.join(&rel);
            let backup = if main {
                exe.with_extension("exe.old")
            } else {
                rollback.join(&rel)
            };
            std::fs::create_dir_all(dst.parent().unwrap())?;
            let existed = dst.try_exists()?;
            if existed {
                if !dst.is_file() {
                    bail!("not a runtime file");
                }
                if !main && std::fs::read(&src)? == std::fs::read(&dst)? {
                    continue;
                }
                std::fs::create_dir_all(backup.parent().unwrap())?;
                std::fs::rename(&dst, &backup)?;
            }
            journal.push((src.clone(), dst.clone(), existed.then_some(backup)));
            std::fs::rename(src, dst)?;
        }
        launch()
    })();
    if let Err(err) = result {
        let mut failures = Vec::new();
        for (src, dst, old) in journal.into_iter().rev() {
            if dst.exists()
                && let Err(e) = std::fs::rename(&dst, src)
            {
                failures.push(e);
            }
            if let Some(old) = old
                && let Err(e) = std::fs::rename(old, dst)
            {
                failures.push(e);
            }
        }
        if !failures.is_empty() {
            bail!("{err:#}; rollback incomplete: {failures:?}");
        }
        std::fs::remove_dir_all(rollback)?;
        return Err(err.context("portable update rolled back"));
    }
    let _ = std::fs::remove_dir_all(rollback);
    Ok(())
}

#[cfg(test)]
pub(super) fn pe() -> Vec<u8> {
    let mut b = vec![0; 128];
    b[..2].copy_from_slice(b"MZ");
    b[60..64].copy_from_slice(&64u32.to_le_bytes());
    b[64..68].copy_from_slice(b"PE\0\0");
    b[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
    b
}
#[cfg(test)]
mod tests {
    use super::*;
    use crc32fast::Hasher as Crc32;

    #[test]
    fn failed_launch_restores_runtime_and_binary() {
        let root = temp_dir("launch");
        let stage = staging_dir_for(&root);
        std::fs::create_dir_all(&stage).unwrap();
        let exe = root.join("gravecord.exe");
        std::fs::write(&exe, b"old").unwrap();
        std::fs::write(root.join("LICENSE"), b"before").unwrap();
        std::fs::write(stage.join("gravecord.exe"), pe()).unwrap();
        std::fs::write(stage.join("LICENSE"), b"after").unwrap();
        assert!(
            apply_portable_update(&exe, &stage, None, || {
                assert_eq!(std::fs::read(&exe)?, pe());
                bail!("launch failed")
            })
            .is_err()
        );
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert_eq!(std::fs::read(root.join("LICENSE")).unwrap(), b"before");
        assert!(verify_pe_header(&exe).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn bom_and_dist_prefix() {
        let hex = "ab".repeat(32);
        // Valid BOM + exact complete filename succeeds.
        assert_eq!(
            parse_sha256sums(&format!("\u{feff}{hex}  *a file.zip\r\n"), "a file.zip"),
            Some([0xab; 32])
        );
        // Path-prefix tricks must be rejected.
        assert_eq!(
            parse_sha256sums(&format!("\u{feff}{hex}  *./dist\\a file.zip\r\n"), "a file.zip"),
            None
        );
        assert_eq!(
            parse_sha256sums(&format!("{hex}  ../a file.zip\n"), "a file.zip"),
            None
        );
        // Duplicate entries for the same filename must be rejected.
        let other = "cd".repeat(32);
        assert_eq!(
            parse_sha256sums(
                &format!("{hex}  a file.zip\n{other}  a file.zip\n"),
                "a file.zip"
            ),
            None
        );
    }

    #[test]
    fn pe_rejects_truncated_and_non_amd64() {
        let dir = temp_dir("pe-arch");
        let trunc = dir.join("trunc.exe");
        let mut short_pe = vec![0u8; 68];
        short_pe[..2].copy_from_slice(b"MZ");
        short_pe[60..64].copy_from_slice(&64u32.to_le_bytes());
        short_pe[64..68].copy_from_slice(b"PE\0\0");
        std::fs::write(&trunc, short_pe).unwrap();
        assert!(verify_pe_header(&trunc).is_err());

        let x86 = dir.join("x86.exe");
        let mut x86_pe = pe();
        x86_pe[68..70].copy_from_slice(&0x014cu16.to_le_bytes());
        std::fs::write(&x86, x86_pe).unwrap();
        assert!(verify_pe_header(&x86).is_err());

        let amd64 = dir.join("amd64.exe");
        std::fs::write(&amd64, pe()).unwrap();
        assert!(verify_pe_header(&amd64).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
    fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for (name, data) in entries {
            let offset = out.len() as u32;
            let mut hasher = Crc32::new();
            hasher.update(data);
            let crc = hasher.finalize();
            let size = data.len() as u32;
            let name_bytes = name.as_bytes();
            let name_len = name_bytes.len() as u16;

            out.extend_from_slice(b"PK\x03\x04");
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&name_len.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(data);

            cd.extend_from_slice(b"PK\x01\x02");
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&crc.to_le_bytes());
            cd.extend_from_slice(&size.to_le_bytes());
            cd.extend_from_slice(&size.to_le_bytes());
            cd.extend_from_slice(&name_len.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&offset.to_le_bytes());
            cd.extend_from_slice(name_bytes);
        }
        let cd_offset = out.len() as u32;
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);
        out.extend_from_slice(b"PK\x05\x06");
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gc-portable-{tag}-{}-{}",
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

    #[test]
    fn allowlist_permits_only_expected_runtime_files() {
        for ok in [
            "gravecord.exe",
            "LICENSE",
            "LICENSE.txt",
            "vcruntime140.dll",
            "vcruntime140_1.dll",
            "msvcp140.dll",
            "msvcp140_1.dll",
            "msvcp140_atomic_wait.dll",
            "concrt140.dll",
            "vccorlib140.dll",
            "app/assets/icons/home.svg",
            "app/assets/icons/oauth_arrow_down.svg",
            "app/assets/icons/settings_lead_connected_games_authorized_apps_navigator.svg",
            "app/assets/branding/gravecord/spinner.webp",
        ] {
            assert!(
                is_allowed_update_path(Path::new(ok)),
                "expected allowed: {ok}"
            );
        }
        for bad in [
            "storage.json",
            "storage.json.bak",
            "local.db",
            "cache.sqlite3",
            "auth.json",
            "my_token.txt",
            "session.dat",
            ".env",
            "local_cosmetics_cache/abc.png",
            "private_soundboard/clip.mp3",
            "banners/user.gif",
            "logs/app.log",
            "app/assets/gravecord.exe",
            "app/assets/nested/stale.exe",
            "app/assets/storage.json",
            "app/assets/private_soundboard/clip.mp3",
            "evil.dll",
            "notes.txt",
            "custom_user_file.json",
            "subdir/random.bin",
        ] {
            assert!(
                !is_allowed_update_path(Path::new(bad)),
                "expected rejected: {bad}"
            );
        }
    }

    #[test]
    fn backup_storage_file_creates_atomic_bak_and_handles_missing() {
        let dir = temp_dir("backup");
        let storage = dir.join("storage.json");
        assert_eq!(backup_storage_file(&storage).unwrap(), None);

        std::fs::write(&storage, br#"{"theme":"dark","v":1}"#).unwrap();
        let bak = backup_storage_file(&storage).unwrap().unwrap();
        assert_eq!(bak, dir.join("storage.json.bak"));
        assert_eq!(std::fs::read(&bak).unwrap(), br#"{"theme":"dark","v":1}"#);
        assert_eq!(
            std::fs::read(&storage).unwrap(),
            br#"{"theme":"dark","v":1}"#
        );
        // No leftover temp files.
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(!names.iter().any(|n| n.contains(".tmp.")), "{names:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_zip_strictly_filters_to_allowlist() {
        let dir = temp_dir("extract-allowlist");
        let zip_path = dir.join("update.zip");
        let staging = staging_dir_for(&dir);
        let zip = make_zip(&[
            ("Gravecord/gravecord.exe", &pe()),
            ("Gravecord/LICENSE", b"MIT"),
            ("Gravecord/vcruntime140.dll", b"CRT"),
            ("Gravecord/app/assets/icon.svg", b"<svg/>"),
            ("Gravecord/app/assets/gravecord.exe", b"MZ_STALE"),
            ("Gravecord/storage.json", b"WIPED"),
            ("Gravecord/storage.json.bak", b"WIPED_BAK"),
            ("Gravecord/user.db", b"WIPED_DB"),
            ("Gravecord/local_cosmetics_cache/item.png", b"WIPED_CACHE"),
            ("Gravecord/banners/hero.gif", b"WIPED_BANNER"),
            ("Gravecord/logs/last.log", b"WIPED_LOG"),
            ("Gravecord/evil.dll", b"UNTRUSTED"),
            ("Gravecord/random_user.txt", b"USER"),
        ]);
        std::fs::write(&zip_path, zip).unwrap();
        extract_portable_zip(&zip_path, &staging).unwrap();

        assert!(staging.join("gravecord.exe").is_file());
        assert!(staging.join("LICENSE").is_file());
        assert!(staging.join("vcruntime140.dll").is_file());
        assert!(staging.join("app/assets/icon.svg").is_file());
        assert!(!staging.join("app/assets/gravecord.exe").exists());
        assert!(!staging.join("storage.json").exists());
        assert!(!staging.join("storage.json.bak").exists());
        assert!(!staging.join("user.db").exists());
        assert!(!staging.join("local_cosmetics_cache").exists());
        assert!(!staging.join("banners").exists());
        assert!(!staging.join("logs").exists());
        assert!(!staging.join("evil.dll").exists());
        assert!(!staging.join("random_user.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_swap_creates_bak_preserves_user_data_and_unknown_files_and_cleans_only_staging() {
        let dir = temp_dir("apply-allowlist");
        let exe = dir.join("gravecord.exe");
        let storage = dir.join("storage.json");
        let cosmetics = dir.join("local_cosmetics_cache");
        let banners = dir.join("banners");
        let unknown = dir.join("my_notes.txt");
        let staging = staging_dir_for(&dir);

        std::fs::write(&exe, b"MZ_OLD").unwrap();
        std::fs::write(&storage, br#"{"keep":true}"#).unwrap();
        std::fs::create_dir_all(&cosmetics).unwrap();
        std::fs::write(cosmetics.join("deco.webp"), b"DECO").unwrap();
        std::fs::create_dir_all(&banners).unwrap();
        std::fs::write(banners.join("me.gif"), b"BANNER").unwrap();
        std::fs::write(&unknown, b"DO NOT DELETE").unwrap();

        std::fs::create_dir_all(staging.join("app/assets")).unwrap();
        std::fs::write(staging.join("gravecord.exe"), pe()).unwrap();
        std::fs::write(staging.join("LICENSE"), b"NEW_LIC").unwrap();
        std::fs::write(staging.join("vcruntime140.dll"), b"NEW_CRT").unwrap();
        std::fs::write(staging.join("evil.dll"), b"BAD").unwrap();
        std::fs::write(staging.join("storage.json"), b"BAD_STORAGE").unwrap();
        std::fs::write(staging.join("app/assets/ui.svg"), b"<svg/>").unwrap();
        std::fs::write(staging.join("app/assets/gravecord.exe"), b"MZ_STALE").unwrap();

        apply_portable_update(&exe, &staging, Some(&storage), || Ok(())).unwrap();

        assert_eq!(std::fs::read(&exe).unwrap(), pe());
        assert_eq!(std::fs::read(&storage).unwrap(), br#"{"keep":true}"#);
        assert_eq!(
            std::fs::read(dir.join("storage.json.bak")).unwrap(),
            br#"{"keep":true}"#
        );
        assert_eq!(std::fs::read(cosmetics.join("deco.webp")).unwrap(), b"DECO");
        assert_eq!(std::fs::read(banners.join("me.gif")).unwrap(), b"BANNER");
        assert_eq!(std::fs::read(&unknown).unwrap(), b"DO NOT DELETE");
        assert_eq!(std::fs::read(dir.join("LICENSE")).unwrap(), b"NEW_LIC");
        assert_eq!(
            std::fs::read(dir.join("vcruntime140.dll")).unwrap(),
            b"NEW_CRT"
        );
        assert_eq!(
            std::fs::read(dir.join("app/assets/ui.svg")).unwrap(),
            b"<svg/>"
        );
        assert!(!dir.join("app/assets/gravecord.exe").exists());
        assert!(!dir.join("evil.dll").exists());

        cleanup_stale_portable_update(&exe);
        assert!(!dir.join("gravecord.exe.old").exists());
        assert!(!staging.exists());
        assert_eq!(std::fs::read(&unknown).unwrap(), b"DO NOT DELETE");
        assert_eq!(std::fs::read(&storage).unwrap(), br#"{"keep":true}"#);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_swap_preserves_private_soundboard_directory() {
        let dir = temp_dir("preserve-private-sb");
        let exe = dir.join("gravecord.exe");
        let storage = dir.join("storage.json");
        let sb_dir = dir.join("private_soundboard");
        let staging = staging_dir_for(&dir);

        std::fs::write(&exe, b"MZ_OLD").unwrap();
        std::fs::write(&storage, br#"{"soundboard":{"ok":true}}"#).unwrap();
        std::fs::create_dir_all(&sb_dir).unwrap();
        std::fs::write(sb_dir.join("clip-1.mp3"), b"ID3_USER_CLIP").unwrap();

        std::fs::create_dir_all(staging.join("private_soundboard")).unwrap();
        std::fs::write(staging.join("gravecord.exe"), pe()).unwrap();
        std::fs::write(
            staging.join("private_soundboard/clip-1.mp3"),
            b"OVERWRITE_ATTEMPT",
        )
        .unwrap();

        apply_portable_update(&exe, &staging, Some(&storage), || Ok(())).unwrap();

        assert_eq!(std::fs::read(&exe).unwrap(), pe());
        assert_eq!(
            std::fs::read(sb_dir.join("clip-1.mp3")).unwrap(),
            b"ID3_USER_CLIP"
        );
        cleanup_stale_portable_update(&exe);
        assert_eq!(
            std::fs::read(sb_dir.join("clip-1.mp3")).unwrap(),
            b"ID3_USER_CLIP"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_rollback_restores_exe_and_preserves_user_data() {
        let dir = temp_dir("rollback");
        let exe = dir.join("gravecord.exe");
        let storage = dir.join("storage.json");
        let staging = staging_dir_for(&dir);

        std::fs::write(&exe, b"MZ_OLD").unwrap();
        std::fs::write(&storage, br#"{"safe":1}"#).unwrap();
        std::fs::create_dir_all(staging.join("app/assets")).unwrap();
        std::fs::write(staging.join("gravecord.exe"), pe()).unwrap();
        // Make target app/assets a regular file so sync_dir_contents fails and triggers rollback.
        std::fs::create_dir_all(dir.join("app")).unwrap();
        std::fs::write(dir.join("app/assets"), b"BLOCK").unwrap();
        std::fs::write(staging.join("app/assets/a.svg"), b"<svg/>").unwrap();

        assert!(apply_portable_update(&exe, &staging, Some(&storage), || Ok(())).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"MZ_OLD");
        assert_eq!(std::fs::read(&storage).unwrap(), br#"{"safe":1}"#);
        assert_eq!(
            std::fs::read(dir.join("storage.json.bak")).unwrap(),
            br#"{"safe":1}"#
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn call_events_cache_preserved_across_update_and_rollback() {
        let dir = temp_dir("preserve-call-events");
        let exe = dir.join("gravecord.exe");
        let storage = dir.join("storage.json");
        let ce_dir = dir.join("private_soundboard/call_events");
        let staging = staging_dir_for(&dir);

        assert!(!is_allowed_update_path(Path::new("private_soundboard/call_events/join-1.wav")));
        std::fs::write(&exe, b"MZ_OLD").unwrap();
        std::fs::write(&storage, br#"{"soundboard":{"call_events":true}}"#).unwrap();
        std::fs::create_dir_all(&ce_dir).unwrap();
        std::fs::write(ce_dir.join("join-1.wav"), b"RIFF_USER_JOIN").unwrap();

        // Successful update must preserve call_events/.
        std::fs::create_dir_all(staging.join("private_soundboard/call_events")).unwrap();
        std::fs::write(staging.join("gravecord.exe"), pe()).unwrap();
        std::fs::write(
            staging.join("private_soundboard/call_events/join-1.wav"),
            b"OVERWRITE",
        )
        .unwrap();
        apply_portable_update(&exe, &staging, Some(&storage), || Ok(())).unwrap();
        assert_eq!(
            std::fs::read(ce_dir.join("join-1.wav")).unwrap(),
            b"RIFF_USER_JOIN"
        );

        // Failed update rollback must also preserve call_events/.
        let _ = std::fs::remove_dir_all(&staging);
        std::fs::create_dir_all(staging.join("app/assets")).unwrap();
        std::fs::write(staging.join("gravecord.exe"), pe()).unwrap();
        std::fs::create_dir_all(dir.join("app")).unwrap();
        std::fs::write(dir.join("app/assets"), b"BLOCK").unwrap();
        std::fs::write(staging.join("app/assets/a.svg"), b"<svg/>").unwrap();
        assert!(apply_portable_update(&exe, &staging, Some(&storage), || Ok(())).is_err());
        assert_eq!(
            std::fs::read(ce_dir.join("join-1.wav")).unwrap(),
            b"RIFF_USER_JOIN"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
