//! Sanitized 1-click full Backup & Restore (`.gcbak`) codec using pure-Rust ZIP.
//!
//! Exports:
//! - `manifest.json` (format metadata)
//! - `storage.json` (STRICTLY sanitized: strips Discord/billing tokens, sessions, installation IDs,
//!   account switch lists, and credential-like plugin settings at every nesting depth)
//! - `private_soundboard/**` (all local soundboard audio & call-event snapshots)
//! - `banners/**` (all local banner files)
//!
//! Restores validate ZIP integrity and path traversal, create an automatic `storage.json.bak`
//! safety backup BEFORE modifying anything on disk, preserve any live sensitive/account keys
//! from the existing `storage.json`, and extract only allowlisted non-executable user media.

use crate::soundboard::contract::PRIVATE_SOUNDBOARD_DIR_NAME;
use crate::zip_codec;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

pub const BACKUP_FORMAT: &str = "gravecord-backup";
pub const BACKUP_VERSION: u32 = 1;
pub const MAX_BACKUP_BYTES: u64 = 256 * 1024 * 1024;
const MAX_BACKUP_ENTRIES: usize = 8_192;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupManifest {
    pub format: String,
    pub version: u32,
    pub created_at_unix: u64,
    pub app_version: String,
    pub file_count: usize,
}

impl Default for BackupManifest {
    fn default() -> Self {
        Self {
            format: BACKUP_FORMAT.to_owned(),
            version: BACKUP_VERSION,
            created_at_unix: 0,
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            file_count: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupExportReport {
    pub path: PathBuf,
    pub bytes: u64,
    pub media_files: usize,
    pub stripped_keys: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupRestoreReport {
    pub backup_created: bool,
    pub restored_keys: usize,
    pub restored_files: usize,
}

/// Returns `true` for keys that hold tokens, account lists, session hashes, device IDs,
/// or credential-like values and must never leave the machine inside a `.gcbak` export.
pub fn is_sensitive_storage_key(key: &str) -> bool {
    if matches!(
        key,
        "purchase_token"
            | "installation_id_v3"
            | "MultiAccountStore"
            | "plugin-better-sessions-data"
            | "e2ee_verified_users"
    ) {
        return true;
    }
    let lower = key.to_ascii_lowercase();
    [
        "token",
        "password",
        "secret",
        "cookie",
        "credential",
        "session",
        "auth",
        "apikey",
        "api_key",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn sanitize_value_counting(value: &Value, stripped: &mut usize) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                if is_sensitive_storage_key(k) {
                    *stripped += 1;
                    continue;
                }
                out.insert(k.clone(), sanitize_value_counting(v, stripped));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| sanitize_value_counting(item, stripped))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Recursively strips all sensitive/credential keys from a `storage.json` value.
pub fn sanitize_storage_json(value: &Value) -> Value {
    let mut stripped = 0usize;
    sanitize_value_counting(value, &mut stripped)
}

fn collect_dir_files(
    base_dir: &Path,
    subdir_name: &str,
    out: &mut Vec<(String, Vec<u8>)>,
    total_bytes: &mut u64,
) -> Result<(), String> {
    let root = base_dir.join(subdir_name);
    if !root.is_dir() {
        return Ok(());
    }
    let mut stack = vec![root.clone()];
    while let Some(current) = stack.pop() {
        let entries = fs::read_dir(&current)
            .map_err(|e| format!("Failed reading '{}': {e}", current.display()))?;
        let mut children: Vec<_> = entries.filter_map(Result::ok).collect();
        children.sort_by_key(|e| e.file_name());
        for child in children {
            let path = child.path();
            let meta = fs::symlink_metadata(&path)
                .map_err(|e| format!("Failed inspecting '{}': {e}", path.display()))?;
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            let rel = path
                .strip_prefix(base_dir)
                .map_err(|_| "Internal backup path strip error.".to_owned())?;
            let rel_str = rel
                .components()
                .filter_map(|c| match c {
                    Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("/");
            // Never include executables, temp files, or logs inside backup archives.
            let lower = rel_str.to_ascii_lowercase();
            if lower.ends_with(".tmp")
                || lower.ends_with(".bak")
                || lower.ends_with(".exe")
                || lower.ends_with(".dll")
                || lower.ends_with(".log")
            {
                continue;
            }
            *total_bytes = total_bytes
                .checked_add(meta.len())
                .ok_or_else(|| "Backup size overflow.".to_owned())?;
            if *total_bytes > MAX_BACKUP_BYTES {
                return Err("Backup exceeds 256 MiB maximum size.".to_owned());
            }
            let data =
                fs::read(&path).map_err(|e| format!("Failed reading '{}': {e}", path.display()))?;
            out.push((rel_str, data));
        }
    }
    Ok(())
}

fn write_file_atomic(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating '{}': {e}", parent.display()))?;
    }
    let tmp = dest.with_extension(format!("tmp.{}", uuid::Uuid::new_v4().simple()));
    let write_res = (|| -> Result<(), String> {
        let mut f = File::create(&tmp)
            .map_err(|e| format!("Failed creating temp file '{}': {e}", tmp.display()))?;
        f.write_all(bytes)
            .map_err(|e| format!("Failed writing temp file '{}': {e}", tmp.display()))?;
        f.sync_all()
            .map_err(|e| format!("Failed flushing temp file '{}': {e}", tmp.display()))?;
        drop(f);
        fs::rename(&tmp, dest)
            .map_err(|e| format!("Failed moving '{}' into place: {e}", dest.display()))?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_res
}

/// Exports sanitized `storage.json`, `private_soundboard/`, and `banners/` from `data_dir`
/// into an atomic `.gcbak` ZIP archive at `dest_path`.
pub fn export_backup_archive(
    data_dir: &Path,
    dest_path: &Path,
) -> Result<BackupExportReport, String> {
    let storage_path = data_dir.join("storage.json");
    let raw_storage: Value = if storage_path.is_file() {
        let bytes =
            fs::read(&storage_path).map_err(|e| format!("Failed reading storage.json: {e}"))?;
        serde_json::from_slice(&bytes).map_err(|e| format!("Failed parsing storage.json: {e}"))?
    } else {
        Value::Object(Map::new())
    };

    let mut stripped_keys = 0usize;
    let sanitized_storage = sanitize_value_counting(&raw_storage, &mut stripped_keys);
    let storage_bytes = serde_json::to_vec_pretty(&sanitized_storage)
        .map_err(|e| format!("Failed serializing sanitized storage.json: {e}"))?;

    let mut total_bytes = storage_bytes.len() as u64;
    let mut media: Vec<(String, Vec<u8>)> = Vec::new();
    collect_dir_files(
        data_dir,
        PRIVATE_SOUNDBOARD_DIR_NAME,
        &mut media,
        &mut total_bytes,
    )?;
    collect_dir_files(data_dir, "banners", &mut media, &mut total_bytes)?;

    let created_at_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let manifest = BackupManifest {
        format: BACKUP_FORMAT.to_owned(),
        version: BACKUP_VERSION,
        created_at_unix,
        app_version: env!("CARGO_PKG_VERSION").to_owned(),
        file_count: media.len(),
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| format!("Failed serializing backup manifest: {e}"))?;

    let mut zip_entries: Vec<(&str, &[u8], bool)> = Vec::with_capacity(2 + media.len());
    zip_entries.push(("manifest.json", &manifest_bytes, true));
    zip_entries.push(("storage.json", &storage_bytes, true));
    for (rel, bytes) in &media {
        zip_entries.push((rel.as_str(), bytes.as_slice(), false));
    }

    let zip_bytes = zip_codec::write_zip(&zip_entries)?;
    write_file_atomic(dest_path, &zip_bytes)?;

    Ok(BackupExportReport {
        path: dest_path.to_path_buf(),
        bytes: zip_bytes.len() as u64,
        media_files: media.len(),
        stripped_keys,
    })
}

fn is_allowed_restore_media_path(rel: &Path) -> bool {
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    if parts.len() < 2 || parts.len() != rel.components().count() {
        return false;
    }
    let allowed_root = parts[0] == PRIVATE_SOUNDBOARD_DIR_NAME || parts[0] == "banners";
    if !allowed_root {
        return false;
    }
    let file_name = &parts[parts.len() - 1];
    !file_name.ends_with(".exe")
        && !file_name.ends_with(".dll")
        && !file_name.ends_with(".bat")
        && !file_name.ends_with(".ps1")
        && !file_name.ends_with(".cmd")
        && !file_name.ends_with(".tmp")
}

/// Validates and restores a `.gcbak` archive into `data_dir`.
///
/// Always creates an automatic `storage.json.bak` before touching `storage.json`,
/// preserves any existing sensitive/account keys on disk, and only extracts allowlisted
/// non-executable files under `private_soundboard/` and `banners/`.
pub fn restore_backup_archive(
    archive_path: &Path,
    data_dir: &Path,
) -> Result<BackupRestoreReport, String> {
    let meta =
        fs::metadata(archive_path).map_err(|e| format!("Could not read backup file: {e}"))?;
    if meta.len() > MAX_BACKUP_BYTES {
        return Err("Backup archive exceeds 256 MiB maximum size.".to_owned());
    }
    let bytes =
        fs::read(archive_path).map_err(|e| format!("Could not open backup archive: {e}"))?;
    if !zip_codec::is_zip_magic(&bytes) {
        return Err("Selected file is not a valid .gcbak backup archive.".to_owned());
    }

    let entries = zip_codec::read_zip(&bytes, MAX_BACKUP_ENTRIES, MAX_BACKUP_BYTES)?;
    let manifest_bytes = entries
        .iter()
        .find(|(p, _)| p == Path::new("manifest.json"))
        .map(|(_, d)| d.as_slice())
        .ok_or_else(|| "Backup archive is missing manifest.json.".to_owned())?;
    let manifest: BackupManifest = serde_json::from_slice(manifest_bytes)
        .map_err(|e| format!("Invalid backup manifest.json: {e}"))?;
    if manifest.format != BACKUP_FORMAT {
        return Err("Archive is not a Gravecord backup (.gcbak).".to_owned());
    }
    if manifest.version > BACKUP_VERSION {
        return Err(format!(
            "Backup was created by a newer version (format {}).",
            manifest.version
        ));
    }

    let storage_bytes = entries
        .iter()
        .find(|(p, _)| p == Path::new("storage.json"))
        .map(|(_, d)| d.as_slice())
        .ok_or_else(|| "Backup archive is missing storage.json.".to_owned())?;
    let parsed_backup: Value = serde_json::from_slice(storage_bytes)
        .map_err(|e| format!("Invalid storage.json inside backup: {e}"))?;
    let sanitized_backup = sanitize_storage_json(&parsed_backup);
    let Value::Object(backup_map) = sanitized_backup else {
        return Err("Backup storage.json root must be a JSON object.".to_owned());
    };

    fs::create_dir_all(data_dir).map_err(|e| format!("Failed creating data directory: {e}"))?;
    let live_storage_path = data_dir.join("storage.json");

    // Safety backup BEFORE any destructive write.
    let backup_created = crate::updater::portable::backup_storage_file(&live_storage_path)
        .map_err(|e| format!("Failed creating safety backup storage.json.bak: {e}"))?
        .is_some();

    // Preserve any existing sensitive/account keys on disk while restoring backup settings.
    let mut merged = Map::new();
    if live_storage_path.is_file()
        && let Ok(existing_bytes) = fs::read(&live_storage_path)
        && let Ok(Value::Object(existing_map)) = serde_json::from_slice::<Value>(&existing_bytes)
    {
        for (k, v) in existing_map {
            if is_sensitive_storage_key(&k) {
                merged.insert(k, v);
            }
        }
    }
    let restored_keys = backup_map.len();
    for (k, v) in backup_map {
        merged.insert(k, v);
    }

    let merged_bytes = serde_json::to_vec_pretty(&Value::Object(merged))
        .map_err(|e| format!("Failed serializing merged storage.json: {e}"))?;
    write_file_atomic(&live_storage_path, &merged_bytes)?;

    let mut restored_files = 0usize;
    for (rel, data) in &entries {
        if !is_allowed_restore_media_path(rel) {
            continue;
        }
        let target = data_dir.join(rel);
        write_file_atomic(&target, data)?;
        restored_files += 1;
    }

    Ok(BackupRestoreReport {
        backup_created,
        restored_keys,
        restored_files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gravecord-bak-test-{tag}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn sanitize_strips_sensitive_keys_recursively_and_keeps_user_data() {
        let input = json!({
            "purchase_token": { "purchaseToken": "secret-uuid" },
            "installation_id_v3": "device-123",
            "MultiAccountStore": { "accounts": ["u1"] },
            "plugin-better-sessions-data": { "sessions": [] },
            "e2ee_verified_users": ["123"],
            "audio.voice_fx": "radio",
            "local_self:42": { "nameplate_palette": "crimson" },
            "local_qol:42": { "presets": [{ "id": "p1", "name": "Gaming" }] },
            "plugins": {
                "SomePlugin": {
                    "enabled": true,
                    "apiKey": "must-strip",
                    "nested": {
                        "oauth_token": "must-strip",
                        "keep_me": 42
                    }
                }
            }
        });
        let out = sanitize_storage_json(&input);
        assert!(out.get("purchase_token").is_none());
        assert!(out.get("installation_id_v3").is_none());
        assert!(out.get("MultiAccountStore").is_none());
        assert!(out.get("plugin-better-sessions-data").is_none());
        assert!(out.get("e2ee_verified_users").is_none());
        assert_eq!(out["audio.voice_fx"], "radio");
        assert_eq!(out["local_self:42"]["nameplate_palette"], "crimson");
        assert_eq!(out["local_qol:42"]["presets"][0]["name"], "Gaming");
        assert!(out["plugins"]["SomePlugin"].get("apiKey").is_none());
        assert!(
            out["plugins"]["SomePlugin"]["nested"]
                .get("oauth_token")
                .is_none()
        );
        assert_eq!(out["plugins"]["SomePlugin"]["nested"]["keep_me"], 42);
    }

    #[test]
    fn export_and_restore_round_trip_creates_bak_and_preserves_live_session_keys() {
        let src = temp_dir("src");
        let dst = temp_dir("dst");
        let archive = src.join("test.gcbak");

        fs::create_dir_all(src.join("private_soundboard")).unwrap();
        fs::write(src.join("private_soundboard").join("clip.ogg"), b"OggS1234").unwrap();
        fs::create_dir_all(src.join("banners")).unwrap();
        fs::write(src.join("banners").join("hero.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        fs::write(
            src.join("storage.json"),
            serde_json::to_vec_pretty(&json!({
                "purchase_token": "strip-me",
                "MultiAccountStore": { "users": ["alice"] },
                "audio.voice_fx": "studio_warmth",
                "local_qol:1": { "auto_sync": true }
            }))
            .unwrap(),
        )
        .unwrap();

        let exp = export_backup_archive(&src, &archive).expect("export");
        assert_eq!(exp.media_files, 2);
        assert_eq!(exp.stripped_keys, 2);

        // Pre-populate destination with live sensitive key + old setting.
        fs::write(
            dst.join("storage.json"),
            serde_json::to_vec_pretty(&json!({
                "installation_id_v3": "live-device-id",
                "audio.voice_fx": "off"
            }))
            .unwrap(),
        )
        .unwrap();

        let res = restore_backup_archive(&archive, &dst).expect("restore");
        assert!(res.backup_created);
        assert_eq!(res.restored_files, 2);
        assert!(dst.join("storage.json.bak").is_file());
        assert_eq!(
            fs::read(dst.join("private_soundboard").join("clip.ogg")).unwrap(),
            b"OggS1234"
        );
        assert_eq!(
            fs::read(dst.join("banners").join("hero.png")).unwrap(),
            b"\x89PNG\r\n\x1a\n"
        );
        let merged: Value =
            serde_json::from_slice(&fs::read(dst.join("storage.json")).unwrap()).unwrap();
        assert_eq!(merged["installation_id_v3"], "live-device-id");
        assert_eq!(merged["audio.voice_fx"], "studio_warmth");
        assert!(merged.get("purchase_token").is_none());
        assert!(merged.get("MultiAccountStore").is_none());

        let _ = fs::remove_dir_all(&src);
        let _ = fs::remove_dir_all(&dst);
    }

    #[test]
    fn restore_rejects_path_traversal_archive() {
        let dir = temp_dir("trav");
        let archive = dir.join("evil.gcbak");
        let bad = zip_codec::write_zip(&[("manifest.json", b"{}", false)]).unwrap();
        // Also ensure helper rejects traversal directly.
        assert!(zip_codec::sanitize_zip_entry_path("../storage.json").is_err());
        fs::write(&archive, bad).unwrap();
        assert!(restore_backup_archive(&archive, &dir).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
