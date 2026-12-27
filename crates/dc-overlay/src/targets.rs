//! Persistent per-app overlay assignment rules with Windows-aware executable path identity.
//!
//! Only explicitly assigned, enabled rules grant the overlay. Entries appearing in `RunningGames`,
//! a detectable games catalog, Steam results, or launcher ancestry never grant permission on their
//! own. Mutable display labels, PIDs, HWNDs, command lines, and window titles are never used as
//! rule identities and volatile runtime values are never persisted.

use serde_json::{Map, Value, json};
use std::collections::HashSet;

pub const TARGET_RULES_VERSION: u32 = 1;
pub const TARGET_RULES_STORAGE_KEY: &str = "gravecord.overlay.targets.v1";

/// How a rule entered the store. Unknown wire values round-trip safely as [`Self::Unknown`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TargetRuleSource {
    #[default]
    Manual,
    RunningWindow,
    LegacyMigrated,
    Unknown,
}

impl TargetRuleSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::RunningWindow => "running_window",
            Self::LegacyMigrated => "legacy_migrated",
            Self::Unknown => "unknown",
        }
    }

    pub fn from_str_tolerant(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "manual" => Self::Manual,
            "running_window" => Self::RunningWindow,
            "legacy_migrated" => Self::LegacyMigrated,
            _ => Self::Unknown,
        }
    }
}

/// One persisted overlay assignment rule keyed by a normalized full executable path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverlayTargetRule {
    /// Stable normalized full executable path used for exact Windows-aware matching.
    pub id: String,
    /// Original display spelling of the full executable path.
    pub exe_path: String,
    /// Mutable user-facing label. Editing this never changes [`Self::id`] or matching.
    pub display_name: String,
    /// Per-app overlay enable switch (independent from the global master switch).
    pub enabled: bool,
    pub source: TargetRuleSource,
    pub added_at_ms: u64,
}

/// Legacy `enableOverlay` / `enableOverlayV3` record that could not be safely auto-resolved to
/// one unambiguous full executable path. Kept for explicit manual review in the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AmbiguousLegacyRule {
    pub legacy_key: String,
    pub name: String,
    pub raw_exe: String,
    pub reason: String,
    pub resolved: bool,
}

/// Input record representing one legacy `RunningGames` overlay preference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacyOverlayChoice {
    pub legacy_key: String,
    pub name: String,
    pub raw_exe: String,
    /// Real executable path resolved from a running process when `raw_exe` is synthetic
    /// (e.g. `steam://rungameid/<id>`).
    pub resolved_exe: Option<String>,
    pub enable_overlay: Option<bool>,
    pub enable_overlay_v3: Option<bool>,
}

/// Result of inserting or repairing a rule so the UI can scroll an existing entry into view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpsertOutcome {
    Added(usize),
    Existing(usize),
}

impl UpsertOutcome {
    pub fn index(self) -> usize {
        match self {
            Self::Added(index) | Self::Existing(index) => index,
        }
    }
}

/// Persistent overlay target store serialized as JSON under [`TARGET_RULES_STORAGE_KEY`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverlayTargetStore {
    pub version: u32,
    pub rules: Vec<OverlayTargetRule>,
    /// Legacy keys already reconciled so repeated migrations remain idempotent.
    pub migrated_legacy_keys: Vec<String>,
    /// Normalized paths explicitly disabled in legacy records so re-migration never re-enables them.
    pub legacy_explicit_disables: Vec<String>,
    /// Ambiguous legacy records awaiting manual executable selection or dismissal.
    pub ambiguous_legacy: Vec<AmbiguousLegacyRule>,
}

impl Default for OverlayTargetStore {
    fn default() -> Self {
        Self {
            version: TARGET_RULES_VERSION,
            rules: Vec::new(),
            migrated_legacy_keys: Vec::new(),
            legacy_explicit_disables: Vec::new(),
            ambiguous_legacy: Vec::new(),
        }
    }
}

/// Whether `raw` is a synthetic URI launcher reference such as `steam://rungameid/123`.
pub fn is_synthetic_uri(raw: &str) -> bool {
    let trimmed = raw.trim();
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        !scheme.is_empty()
            && !rest.is_empty()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.')
    } else {
        false
    }
}

/// Normalizes a full executable path into a stable Windows-aware comparison key.
///
/// Rejects empty strings, synthetic URI schemes (`steam://...`), relative paths, parent traversal
/// (`..`), NUL bytes, and bare executable basenames without a directory separator. Preserves UNC
/// roots (`\\server\share\...`) and strips extended-length prefixes (`\\?\`, `\\?\UNC\`).
pub fn normalize_exe_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') || is_synthetic_uri(trimmed) {
        return None;
    }
    let normalized = trimmed.replace('/', "\\");
    let stripped = if let Some(rest) = normalized.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = normalized.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else if let Some(rest) = normalized.strip_prefix(r"\\.\") {
        rest.to_owned()
    } else {
        normalized
    };

    let is_drive_abs = {
        let b = stripped.as_bytes();
        b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
    };
    let is_unc_abs = stripped.starts_with(r"\\") && !stripped.starts_with(r"\\\");
    let is_posix_abs = trimmed.starts_with('/');

    if !(is_drive_abs || is_unc_abs || is_posix_abs) {
        return None;
    }

    let trimmed_end = stripped.trim_end_matches('\\');
    if trimmed_end.is_empty() || trimmed_end.ends_with(':') {
        return None;
    }

    // Reject traversal segments and empty trailing names.
    for segment in trimmed_end.split('\\') {
        if segment == ".." {
            return None;
        }
    }

    let basename = exe_basename(trimmed_end);
    if basename.is_empty() || basename == "." || basename == ".." {
        return None;
    }

    // On Windows-style paths reject drive-only or share-only roots.
    if is_drive_abs && trimmed_end.len() <= 3 {
        return None;
    }
    if is_unc_abs {
        let parts: Vec<&str> = trimmed_end
            .trim_start_matches('\\')
            .split('\\')
            .filter(|s| !s.is_empty())
            .collect();
        if parts.len() < 3 {
            return None;
        }
    }

    // Use full Unicode lowercase for Windows case-insensitive path matching.
    Some(trimmed_end.to_lowercase())
}

/// Cleans display spelling without lowercasing or changing case of the user's path.
pub fn clean_display_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let _ = normalize_exe_path(trimmed)?;
    let normalized = trimmed.replace('/', "\\");
    let stripped = if let Some(rest) = normalized.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = normalized.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        normalized
    };
    Some(stripped.trim_end_matches('\\').to_owned())
}

/// Returns the executable file name (e.g. `client.exe`) from a path string.
pub fn exe_basename(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path).trim()
}

/// Returns a human-readable default display name derived from an executable path.
pub fn default_display_name(exe_path: &str) -> String {
    let base = exe_basename(exe_path);
    if let Some(stem) = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".EXE"))
    {
        if !stem.is_empty() {
            return stem.to_owned();
        }
    }
    if let Some((stem, ext)) = base.rsplit_once('.') {
        if ext.eq_ignore_ascii_case("exe") && !stem.is_empty() {
            return stem.to_owned();
        }
    }
    base.to_owned()
}

/// Returns the parent directory string suitable for distinguishing duplicate executable names.
pub fn disambiguated_parent(path: &str) -> String {
    let cleaned = path.replace('/', "\\");
    let trimmed = cleaned.trim_end_matches('\\');
    if let Some((parent, _)) = trimmed.rsplit_once('\\') {
        parent.to_owned()
    } else {
        String::new()
    }
}

impl OverlayTargetStore {
    /// Deserializes tolerantly from a `serde_json::Value`.
    ///
    /// A malformed root value or malformed individual rule never panics or corrupts unrelated
    /// settings; valid rules are preserved and invalid entries are skipped.
    pub fn load_from_value(value: Option<&Value>) -> Self {
        let Some(Value::Object(obj)) = value else {
            return Self::default();
        };
        let version = obj
            .get("version")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(TARGET_RULES_VERSION);

        let mut seen_ids = HashSet::new();
        let mut rules = Vec::new();
        if let Some(Value::Array(items)) = obj.get("rules") {
            for item in items {
                let Some(rule) = parse_rule(item) else {
                    continue;
                };
                if seen_ids.insert(rule.id.clone()) {
                    rules.push(rule);
                }
            }
        }

        let migrated_legacy_keys = parse_string_list(obj.get("migrated_legacy_keys"));
        let legacy_explicit_disables = parse_string_list(obj.get("legacy_explicit_disables"))
            .into_iter()
            .filter_map(|raw| normalize_exe_path(&raw))
            .collect();

        let mut ambiguous_legacy = Vec::new();
        let mut seen_ambiguous = HashSet::new();
        if let Some(Value::Array(items)) = obj.get("ambiguous_legacy") {
            for item in items {
                let Some(entry) = parse_ambiguous(item) else {
                    continue;
                };
                if seen_ambiguous.insert(entry.legacy_key.clone()) {
                    ambiguous_legacy.push(entry);
                }
            }
        }

        Self {
            version,
            rules,
            migrated_legacy_keys,
            legacy_explicit_disables,
            ambiguous_legacy,
        }
    }

    /// Serializes to a JSON object without volatile runtime handles, PIDs, titles, or cmdlines.
    pub fn to_value(&self) -> Value {
        let rules: Vec<Value> = self
            .rules
            .iter()
            .map(|rule| {
                let mut map = Map::new();
                map.insert("id".into(), Value::String(rule.id.clone()));
                map.insert("exe_path".into(), Value::String(rule.exe_path.clone()));
                map.insert(
                    "display_name".into(),
                    Value::String(rule.display_name.clone()),
                );
                map.insert("enabled".into(), Value::Bool(rule.enabled));
                map.insert(
                    "source".into(),
                    Value::String(rule.source.as_str().to_owned()),
                );
                map.insert("added_at_ms".into(), Value::from(rule.added_at_ms));
                Value::Object(map)
            })
            .collect();

        let ambiguous_legacy: Vec<Value> = self
            .ambiguous_legacy
            .iter()
            .map(|entry| {
                json!({
                    "legacy_key": entry.legacy_key,
                    "name": entry.name,
                    "raw_exe": entry.raw_exe,
                    "reason": entry.reason,
                    "resolved": entry.resolved,
                })
            })
            .collect();

        json!({
            "version": TARGET_RULES_VERSION,
            "rules": rules,
            "migrated_legacy_keys": self.migrated_legacy_keys,
            "legacy_explicit_disables": self.legacy_explicit_disables,
            "ambiguous_legacy": ambiguous_legacy,
        })
    }

    /// Looks up a rule by exact normalized full executable path.
    /// Never matches by basename, window title, PID, HWND, or launcher ancestry.
    pub fn find_by_path(&self, exe_path: &str) -> Option<&OverlayTargetRule> {
        let id = normalize_exe_path(exe_path)?;
        self.rules.iter().find(|rule| rule.id == id)
    }

    pub fn find_by_id(&self, id: &str) -> Option<&OverlayTargetRule> {
        self.rules.iter().find(|rule| rule.id == id)
    }

    pub fn index_of_id(&self, id: &str) -> Option<usize> {
        self.rules.iter().position(|rule| rule.id == id)
    }

    /// Adds a rule or returns [`UpsertOutcome::Existing`] if a rule with the same normalized
    /// executable path already exists (duplicate selection does not create a second entry).
    pub fn upsert_rule(
        &mut self,
        exe_path: &str,
        display_name: Option<&str>,
        enabled: bool,
        source: TargetRuleSource,
        added_at_ms: u64,
    ) -> Result<UpsertOutcome, &'static str> {
        let id = normalize_exe_path(exe_path).ok_or("invalid executable path")?;
        if let Some(existing) = self.index_of_id(&id) {
            return Ok(UpsertOutcome::Existing(existing));
        }
        let display_path = clean_display_path(exe_path).ok_or("invalid executable path")?;
        let label = display_name
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| default_display_name(&display_path));
        let idx = self.rules.len();
        self.rules.push(OverlayTargetRule {
            id,
            exe_path: display_path,
            display_name: label,
            enabled,
            source,
            added_at_ms,
        });
        Ok(UpsertOutcome::Added(idx))
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> bool {
        let Some(rule) = self.rules.iter_mut().find(|r| r.id == id) else {
            return false;
        };
        if rule.enabled == enabled {
            return false;
        }
        rule.enabled = enabled;
        true
    }

    /// Updates only the user-visible label. Matching continues to use the normalized executable path.
    pub fn set_display_name(&mut self, id: &str, name: String) -> bool {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some(rule) = self.rules.iter_mut().find(|r| r.id == id) else {
            return false;
        };
        if rule.display_name == trimmed {
            return false;
        }
        rule.display_name = trimmed.to_owned();
        true
    }

    /// Repairs a moved executable by replacing `old_id`'s path while preserving its enabled state
    /// and display label. If `new_exe_path` already belongs to another rule, returns
    /// [`UpsertOutcome::Existing`] pointing to that rule and drops the stale duplicate.
    pub fn change_executable(
        &mut self,
        old_id: &str,
        new_exe_path: &str,
    ) -> Result<UpsertOutcome, &'static str> {
        let new_id = normalize_exe_path(new_exe_path).ok_or("invalid executable path")?;
        let display_path = clean_display_path(new_exe_path).ok_or("invalid executable path")?;
        let Some(old_index) = self.index_of_id(old_id) else {
            return Err("rule not found");
        };
        if new_id == old_id {
            self.rules[old_index].exe_path = display_path;
            return Ok(UpsertOutcome::Existing(old_index));
        }
        if let Some(existing_idx) = self.index_of_id(&new_id) {
            self.rules.remove(old_index);
            let adjusted = if old_index < existing_idx {
                existing_idx - 1
            } else {
                existing_idx
            };
            return Ok(UpsertOutcome::Existing(adjusted));
        }
        let rule = &mut self.rules[old_index];
        rule.id = new_id;
        rule.exe_path = display_path;
        Ok(UpsertOutcome::Added(old_index))
    }

    /// Removes a rule from this store only. Never modifies `RunningGames`, history, or presence.
    pub fn remove_rule(&mut self, id: &str) -> bool {
        let before = self.rules.len();
        self.rules.retain(|rule| rule.id != id);
        self.rules.len() != before
    }

    /// Marks an ambiguous legacy entry as resolved (e.g. after manual `.exe` selection or dismissal).
    pub fn resolve_ambiguous(&mut self, legacy_key: &str) -> bool {
        let Some(entry) = self
            .ambiguous_legacy
            .iter_mut()
            .find(|e| e.legacy_key == legacy_key)
        else {
            return false;
        };
        if entry.resolved {
            return false;
        }
        entry.resolved = true;
        true
    }

    /// Idempotently reconciles legacy `enableOverlay` / `enableOverlayV3` preferences.
    ///
    /// - Explicit disables (`Some(false)`) are always honored and never turned into grants.
    /// - Unambiguous explicit enables (`Some(true)`) create an enabled rule unless explicitly disabled.
    /// - Ambiguous/synthetic explicit enables (e.g. unresolved `steam://...`) are retained in
    ///   [`Self::ambiguous_legacy`] for manual review and never auto-granted.
    /// - Implicit defaults (`None, None`) are never converted into grants.
    ///
    /// Returns `true` if any state changed.
    pub fn reconcile_legacy(
        &mut self,
        legacy_entries: &[LegacyOverlayChoice],
        now_ms: u64,
    ) -> bool {
        let mut changed = false;
        for entry in legacy_entries {
            if entry.legacy_key.is_empty() {
                continue;
            }
            // Skip keys already reconciled so repeated calls are strictly idempotent.
            if self
                .migrated_legacy_keys
                .iter()
                .any(|k| k == &entry.legacy_key)
            {
                continue;
            }
            // Ignore implicit defaults completely.
            if entry.enable_overlay.is_none() && entry.enable_overlay_v3.is_none() {
                continue;
            }

            let candidate_path = entry
                .resolved_exe
                .as_deref()
                .and_then(|p| clean_display_path(p).map(|clean| (clean, true)))
                .or_else(|| clean_display_path(&entry.raw_exe).map(|clean| (clean, false)));

            let explicit_disable =
                entry.enable_overlay_v3 == Some(false) || entry.enable_overlay == Some(false);
            let explicit_enable =
                entry.enable_overlay_v3 == Some(true) || entry.enable_overlay == Some(true);

            if explicit_disable {
                if let Some((clean, _)) = candidate_path {
                    if let Some(id) = normalize_exe_path(&clean) {
                        if !self.legacy_explicit_disables.iter().any(|p| p == &id) {
                            self.legacy_explicit_disables.push(id.clone());
                        }
                        if let Some(rule) = self.rules.iter_mut().find(|r| r.id == id) {
                            if rule.source == TargetRuleSource::LegacyMigrated && rule.enabled {
                                rule.enabled = false;
                            }
                        }
                    }
                }
                self.migrated_legacy_keys.push(entry.legacy_key.clone());
                changed = true;
                continue;
            }

            if explicit_enable {
                if let Some((clean, _)) = candidate_path {
                    if let Some(id) = normalize_exe_path(&clean) {
                        if !self.legacy_explicit_disables.iter().any(|p| p == &id) {
                            let name =
                                (!entry.name.trim().is_empty()).then_some(entry.name.as_str());
                            let _ = self.upsert_rule(
                                &clean,
                                name,
                                true,
                                TargetRuleSource::LegacyMigrated,
                                now_ms,
                            );
                        }
                        self.migrated_legacy_keys.push(entry.legacy_key.clone());
                        changed = true;
                        continue;
                    }
                }
                // Ambiguous or synthetic entry: keep for manual review without granting overlay.
                if !self
                    .ambiguous_legacy
                    .iter()
                    .any(|e| e.legacy_key == entry.legacy_key)
                {
                    let reason = if is_synthetic_uri(&entry.raw_exe) {
                        "Synthetic launcher entry; select the actual game executable.".to_owned()
                    } else {
                        "Executable path is ambiguous; select the full .exe path.".to_owned()
                    };
                    self.ambiguous_legacy.push(AmbiguousLegacyRule {
                        legacy_key: entry.legacy_key.clone(),
                        name: entry.name.clone(),
                        raw_exe: entry.raw_exe.clone(),
                        reason,
                        resolved: false,
                    });
                }
                self.migrated_legacy_keys.push(entry.legacy_key.clone());
                changed = true;
            }
        }
        changed
    }

    pub fn unresolved_ambiguous(&self) -> impl Iterator<Item = &AmbiguousLegacyRule> {
        self.ambiguous_legacy.iter().filter(|e| !e.resolved)
    }
}

fn parse_string_list(value: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(items)) = value else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in items {
        if let Some(s) = item.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
                out.push(trimmed.to_owned());
            }
        }
    }
    out
}

fn parse_rule(value: &Value) -> Option<OverlayTargetRule> {
    let obj = value.as_object()?;
    let raw_exe = obj.get("exe_path").and_then(Value::as_str)?;
    let id = normalize_exe_path(raw_exe)?;
    let exe_path = clean_display_path(raw_exe)?;
    let display_name = obj
        .get("display_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| default_display_name(&exe_path));
    let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(false);
    let source = obj
        .get("source")
        .and_then(Value::as_str)
        .map(TargetRuleSource::from_str_tolerant)
        .unwrap_or_default();
    let added_at_ms = obj.get("added_at_ms").and_then(Value::as_u64).unwrap_or(0);
    Some(OverlayTargetRule {
        id,
        exe_path,
        display_name,
        enabled,
        source,
        added_at_ms,
    })
}

fn parse_ambiguous(value: &Value) -> Option<AmbiguousLegacyRule> {
    let obj = value.as_object()?;
    let legacy_key = obj.get("legacy_key").and_then(Value::as_str)?.trim();
    if legacy_key.is_empty() {
        return None;
    }
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let raw_exe = obj
        .get("raw_exe")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let reason = obj
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let resolved = obj
        .get("resolved")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some(AmbiguousLegacyRule {
        legacy_key: legacy_key.to_owned(),
        name,
        raw_exe,
        reason,
        resolved,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_exe_path_handles_windows_spelling_and_rejects_ambiguous_inputs() {
        assert_eq!(
            normalize_exe_path(r"\\?\C:\Games\A\client.exe").as_deref(),
            Some(r"c:\games\a\client.exe")
        );
        assert_eq!(
            normalize_exe_path("C:/Games/A/Client.EXE").as_deref(),
            Some(r"c:\games\a\client.exe")
        );
        assert_eq!(
            normalize_exe_path(r"\\?\UNC\server\share\Game\app.exe").as_deref(),
            Some(r"\\server\share\game\app.exe")
        );
        assert_eq!(
            clean_display_path(r"\\?\C:\Games\My Game\Client.exe").as_deref(),
            Some(r"C:\Games\My Game\Client.exe")
        );
        // Reject synthetic URIs, basenames, relative paths, traversal, and drive roots.
        for bad in [
            "",
            "   ",
            "client.exe",
            "games/client.exe",
            "steam://rungameid/730",
            "epic://launch/app",
            r"C:\Games\..\Apps\client.exe",
            r"C:\",
            "C:",
            r"\\server\share",
        ] {
            assert_eq!(normalize_exe_path(bad), None, "should reject {bad:?}");
        }
    }

    #[test]
    fn duplicate_add_returns_existing_and_rename_preserves_identity() {
        let mut store = OverlayTargetStore::default();
        assert_eq!(
            store.upsert_rule(
                r"C:\Games\A\client.exe",
                Some("Game A"),
                true,
                TargetRuleSource::Manual,
                100,
            ),
            Ok(UpsertOutcome::Added(0))
        );
        // Case/separator variant is treated as the same entry.
        assert_eq!(
            store.upsert_rule(
                "c:/games/a/CLIENT.EXE",
                Some("Duplicate Label"),
                true,
                TargetRuleSource::RunningWindow,
                200,
            ),
            Ok(UpsertOutcome::Existing(0))
        );
        assert_eq!(store.rules.len(), 1);
        assert_eq!(store.rules[0].display_name, "Game A");

        let id = store.rules[0].id.clone();
        assert!(store.set_display_name(&id, "Renamed Game A".into()));
        assert_eq!(store.rules[0].id, r"c:\games\a\client.exe");
        assert!(store.find_by_path(r"C:\Games\A\client.exe").is_some());
        // Basename collision with another directory does NOT match.
        assert!(store.find_by_path(r"D:\Apps\B\client.exe").is_none());
    }

    #[test]
    fn change_executable_repairs_moved_path_and_preserves_state() {
        let mut store = OverlayTargetStore::default();
        store
            .upsert_rule(
                r"C:\Games\A\client.exe",
                Some("My App"),
                true,
                TargetRuleSource::Manual,
                1,
            )
            .unwrap();
        let old_id = store.rules[0].id.clone();
        let outcome = store
            .change_executable(&old_id, r"E:\NewLibrary\A\client.exe")
            .unwrap();
        assert_eq!(outcome, UpsertOutcome::Added(0));
        assert!(store.find_by_path(r"C:\Games\A\client.exe").is_none());
        let repaired = store.find_by_path(r"E:\NewLibrary\A\client.exe").unwrap();
        assert_eq!(repaired.display_name, "My App");
        assert!(repaired.enabled);
    }

    #[test]
    fn legacy_migration_is_idempotent_and_strict() {
        let mut store = OverlayTargetStore::default();
        let legacy = vec![
            LegacyOverlayChoice {
                legacy_key: "c:\\games\\disabled.exe:Disabled".into(),
                name: "Disabled".into(),
                raw_exe: r"C:\Games\disabled.exe".into(),
                resolved_exe: None,
                enable_overlay: Some(false),
                enable_overlay_v3: None,
            },
            LegacyOverlayChoice {
                legacy_key: "c:\\games\\enabled.exe:Enabled".into(),
                name: "Enabled".into(),
                raw_exe: r"C:\Games\enabled.exe".into(),
                resolved_exe: None,
                enable_overlay: None,
                enable_overlay_v3: Some(true),
            },
            LegacyOverlayChoice {
                legacy_key: "c:\\games\\default.exe:Default".into(),
                name: "Default".into(),
                raw_exe: r"C:\Games\default.exe".into(),
                resolved_exe: None,
                enable_overlay: None,
                enable_overlay_v3: None,
            },
            LegacyOverlayChoice {
                legacy_key: "steam://rungameid/570:Dota 2".into(),
                name: "Dota 2".into(),
                raw_exe: "steam://rungameid/570".into(),
                resolved_exe: None,
                enable_overlay: None,
                enable_overlay_v3: Some(true),
            },
            LegacyOverlayChoice {
                legacy_key: "steam://rungameid/730:CS2".into(),
                name: "CS2".into(),
                raw_exe: "steam://rungameid/730".into(),
                resolved_exe: Some(r"D:\Steam\steamapps\common\CS2\cs2.exe".into()),
                enable_overlay: None,
                enable_overlay_v3: Some(true),
            },
        ];

        assert!(store.reconcile_legacy(&legacy, 10));
        // Second migration call is a strict no-op.
        assert!(!store.reconcile_legacy(&legacy, 20));

        assert!(store.find_by_path(r"C:\Games\disabled.exe").is_none());
        assert!(store.find_by_path(r"C:\Games\default.exe").is_none());
        assert_eq!(
            store
                .find_by_path(r"C:\Games\enabled.exe")
                .map(|r| r.enabled),
            Some(true)
        );
        assert_eq!(
            store
                .find_by_path(r"D:\Steam\steamapps\common\CS2\cs2.exe")
                .map(|r| r.enabled),
            Some(true)
        );
        assert_eq!(store.ambiguous_legacy.len(), 1);
        assert_eq!(store.ambiguous_legacy[0].name, "Dota 2");
        assert!(!store.ambiguous_legacy[0].resolved);
    }

    #[test]
    fn tolerant_deserialization_skips_malformed_entries_and_unknown_sources() {
        let raw = json!({
            "version": 1,
            "rules": [
                {
                    "exe_path": "C:\\Games\\Good\\app.exe",
                    "display_name": "Good",
                    "enabled": true,
                    "source": "future_source_v9",
                    "extra_unknown_key": 123
                },
                {
                    "exe_path": "bare.exe",
                    "display_name": "Invalid",
                    "enabled": true
                },
                "not_an_object"
            ],
            "unknown_root_field": true
        });
        let loaded = OverlayTargetStore::load_from_value(Some(&raw));
        assert_eq!(loaded.rules.len(), 1);
        assert_eq!(loaded.rules[0].source, TargetRuleSource::Unknown);
        assert_eq!(loaded.rules[0].display_name, "Good");

        let broken = json!("totally malformed");
        let empty = OverlayTargetStore::load_from_value(Some(&broken));
        assert!(empty.rules.is_empty());
    }
}
