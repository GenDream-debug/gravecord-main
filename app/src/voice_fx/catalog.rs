//! Online Voice FX catalog fetcher with isolated HTTPS client, hard 1 MiB decoded limit,
//! strict deduplication validation, atomic disk cache, and embedded offline fallback.

use dc_voice::voice_fx::{VOICE_FX_RECIPE_VERSION, VoiceFxRecipe};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

pub const CATALOG_URL: &str =
    "https://raw.githubusercontent.com/GenDream-debug/gravecord-main/main/voice_fx_catalog.json";
pub const MAX_CATALOG_BYTES: usize = 1_048_576; // 1 MiB decoded limit
const CACHE_FILENAME: &str = "voice_fx_catalog_cache.json";

/// Embedded offline snapshot built directly from repository-root `voice_fx_catalog.json`.
pub const EMBEDDED_CATALOG_JSON: &str = include_str!("../../../voice_fx_catalog.json");

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatalogStatus {
    Loading,
    Live,
    Cached,
    OfflineFallback,
    Error(String),
}

impl CatalogStatus {
    pub fn label(&self) -> String {
        match self {
            Self::Loading => "Refreshing…".to_owned(),
            Self::Live => "Online (live)".to_owned(),
            Self::Cached => "Cached copy".to_owned(),
            Self::OfflineFallback => "Offline snapshot".to_owned(),
            Self::Error(msg) => format!("Error: {msg}"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct CatalogSnapshot {
    pub schema_version: u32,
    pub catalog_version: u32,
    pub recipes: Vec<VoiceFxRecipe>,
}

impl Default for CatalogSnapshot {
    fn default() -> Self {
        Self {
            schema_version: VOICE_FX_RECIPE_VERSION,
            catalog_version: 1,
            recipes: Vec::new(),
        }
    }
}

/// Validates schema version, bounds, unique IDs, and unique normalized parameters.
pub fn parse_and_validate_catalog(bytes: &[u8]) -> Result<CatalogSnapshot, String> {
    if bytes.is_empty() {
        return Err("catalog is empty".to_owned());
    }
    if bytes.len() > MAX_CATALOG_BYTES {
        return Err(format!(
            "catalog exceeds 1 MiB limit ({} bytes)",
            bytes.len()
        ));
    }
    let mut snapshot: CatalogSnapshot =
        serde_json::from_slice(bytes).map_err(|e| format!("invalid catalog JSON: {e}"))?;
    if snapshot.schema_version != VOICE_FX_RECIPE_VERSION {
        return Err(format!(
            "unsupported catalog schema_version {}",
            snapshot.schema_version
        ));
    }
    if snapshot.recipes.is_empty() {
        return Err("catalog contains no recipes".to_owned());
    }

    let mut seen_ids = HashSet::new();
    let mut seen_sigs = HashSet::new();
    let mut valid = Vec::with_capacity(snapshot.recipes.len());

    for raw in snapshot.recipes.drain(..) {
        let recipe = raw.sanitized();
        let norm_id = recipe.meta.id.trim().to_ascii_lowercase();
        if norm_id.is_empty() {
            return Err("recipe has empty id".to_owned());
        }
        if !seen_ids.insert(norm_id.clone()) {
            return Err(format!("duplicate recipe id: {norm_id}"));
        }
        let sig = recipe.params.canonical_signature();
        if !seen_sigs.insert(sig) {
            return Err(format!(
                "duplicate normalized parameters for recipe: {norm_id}"
            ));
        }
        valid.push(recipe);
    }

    snapshot.recipes = valid;
    Ok(snapshot)
}

pub fn load_embedded_catalog() -> CatalogSnapshot {
    parse_and_validate_catalog(EMBEDDED_CATALOG_JSON.as_bytes()).unwrap_or_default()
}

pub fn cache_path() -> Option<PathBuf> {
    crate::storage::data_dir().map(|d| d.join(CACHE_FILENAME))
}

pub fn load_cached_catalog() -> Option<CatalogSnapshot> {
    let path = cache_path()?;
    let bytes = std::fs::read(&path).ok()?;
    parse_and_validate_catalog(&bytes).ok()
}

pub fn write_cached_catalog_atomic(bytes: &[u8]) -> Result<(), String> {
    let path = cache_path().ok_or_else(|| "no app data directory".to_owned())?;
    let parent = path
        .parent()
        .ok_or_else(|| "invalid cache path".to_owned())?;
    std::fs::create_dir_all(parent).map_err(|e| format!("create cache dir: {e}"))?;
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| format!("write temp cache: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("commit cache: {e}")
    })?;
    Ok(())
}

/// Fetches and validates a catalog from `url` using an isolated HTTPS client (no Discord headers or cookies).
pub async fn fetch_catalog_from_url(url: &str) -> Result<(CatalogSnapshot, Vec<u8>), String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::limited(3))
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| format!("client init: {e}"))?;
    let mut resp = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|e| format!("network error: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    if let Some(len) = resp.content_length()
        && len as usize > MAX_CATALOG_BYTES
    {
        return Err(format!("content-length exceeds 1 MiB ({len} bytes)"));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("stream error: {e}"))?
    {
        if buf.len().saturating_add(chunk.len()) > MAX_CATALOG_BYTES {
            return Err("catalog stream exceeds 1 MiB limit".to_owned());
        }
        buf.extend_from_slice(&chunk);
    }
    let snapshot = parse_and_validate_catalog(&buf)?;
    Ok((snapshot, buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_catalog_has_at_least_30_unique_recipes_and_required_names() {
        let cat = parse_and_validate_catalog(EMBEDDED_CATALOG_JSON.as_bytes())
            .expect("embedded voice_fx_catalog.json must be valid");
        assert!(
            cat.recipes.len() >= 30,
            "expected >= 30 catalog recipes, got {}",
            cat.recipes.len()
        );
        let names: HashSet<String> = cat
            .recipes
            .iter()
            .map(|r| r.meta.name.to_lowercase())
            .collect();
        for required in [
            "Darth Breathing",
            "Dark Lord",
            "Anime High",
            "Lo-Fi Chill",
            "Drive-Thru",
            "Police Scanner",
            "Haunted Radio",
            "Boss Fight",
            "Submarine Sonar",
            "Tiny Goblin",
            "Cybernetic AI",
            "Concert Hall",
        ] {
            assert!(
                names.contains(&required.to_lowercase()),
                "missing required catalog recipe: {required}"
            );
        }
        assert!(
            CATALOG_URL.starts_with(
                "https://raw.githubusercontent.com/GenDream-debug/gravecord-main/main/"
            )
        );
    }

    #[test]
    fn catalog_rejects_oversized_and_duplicate_recipes() {
        let huge = vec![b' '; MAX_CATALOG_BYTES + 1];
        assert!(parse_and_validate_catalog(&huge).is_err());

        let dup = r#"{
            "schema_version": 1,
            "catalog_version": 1,
            "recipes": [
                { "schema_version": 1, "meta": { "id": "a", "name": "A" }, "params": { "echo_enabled": true, "echo_delay_ms": 120.0 } },
                { "schema_version": 1, "meta": { "id": "b", "name": "B" }, "params": { "echo_enabled": true, "echo_delay_ms": 120.0 } }
            ]
        }"#;
        assert!(parse_and_validate_catalog(dup.as_bytes()).is_err());
    }
}
