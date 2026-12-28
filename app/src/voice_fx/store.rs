//! Persistent Voice FX store synced with `dc_voice::prefs().processing` and legacy `audio.voice_fx`.

use dc_voice::voice_fx::{CompiledVoiceFx, VoiceFxPreset, VoiceFxRecipe};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const VOICE_FX_STORAGE_KEY: &str = "gravecord.voice_fx.v1";

fn default_unit_f32() -> f32 {
    1.0
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedVoiceFx {
    pub id: String,
    pub recipe: VoiceFxRecipe,
    pub source: String,
    /// Original catalog ID when saved from the online catalog (prevents duplicates & enables "Saved ✓").
    pub origin_id: Option<String>,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceFxHotkeyMap {
    pub toggle_bypass: Option<String>,
    pub reset_off: Option<String>,
    pub preset_bindings: HashMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceFxStore {
    pub active_id: String,
    pub master_bypass: bool,
    /// Global wet mix multiplier applied across the active preset or recipe (`0.0..=1.0`).
    #[serde(default = "default_unit_f32")]
    pub master_mix: f32,
    /// Hear Myself local monitor gain (`0.0..=2.0`, 1.0 = 100%).
    #[serde(default = "default_unit_f32")]
    pub monitor_gain: f32,
    pub saved_recipes: Vec<SavedVoiceFx>,
    pub favorites: Vec<String>,
    pub pinned: Vec<String>,
    pub hotkeys: VoiceFxHotkeyMap,
}

impl Default for VoiceFxStore {
    fn default() -> Self {
        Self {
            active_id: VoiceFxPreset::Off.id().to_owned(),
            master_bypass: false,
            master_mix: 1.0,
            monitor_gain: 1.0,
            saved_recipes: Vec::new(),
            favorites: Vec::new(),
            pinned: Vec::new(),
            hotkeys: VoiceFxHotkeyMap::default(),
        }
    }
}

impl VoiceFxStore {
    pub fn load() -> Self {
        if let Some(val) = crate::storage::get(VOICE_FX_STORAGE_KEY)
            && let Ok(mut store) = serde_json::from_value::<Self>(val)
        {
            store.sanitize();
            return store;
        }
        // Tolerant fallback to legacy `audio.voice_fx` setting.
        let mut store = Self::default();
        if let Some(raw) = crate::storage::get("audio.voice_fx")
            && let Ok(preset) = serde_json::from_value::<VoiceFxPreset>(raw)
        {
            store.active_id = preset.id().to_owned();
        }
        store
    }

    pub fn save(&self) {
        if crate::storage::is_capture_run() {
            return;
        }
        if let Ok(val) = serde_json::to_value(self) {
            crate::storage::set(VOICE_FX_STORAGE_KEY, val);
        }
        // Keep legacy `audio.voice_fx` synchronized for built-in presets & backups.
        let legacy = self.active_builtin().unwrap_or(VoiceFxPreset::Off);
        if let Ok(v) = serde_json::to_value(legacy) {
            crate::storage::set("audio.voice_fx", v);
        }
    }

    pub fn sanitize(&mut self) {
        if self.active_id.trim().is_empty() {
            self.active_id = VoiceFxPreset::Off.id().to_owned();
        }
        self.master_mix = if self.master_mix.is_finite() {
            self.master_mix.clamp(0.0, 1.0)
        } else {
            1.0
        };
        self.monitor_gain = if self.monitor_gain.is_finite() {
            self.monitor_gain.clamp(0.0, 2.0)
        } else {
            1.0
        };
        for saved in &mut self.saved_recipes {
            saved.recipe = saved.recipe.clone().sanitized();
        }
        self.saved_recipes.retain(|s| !s.id.trim().is_empty());
        // If active_id references a deleted saved preset, fall back safely to Off.
        if self.resolve_recipe(&self.active_id).is_none() {
            self.active_id = VoiceFxPreset::Off.id().to_owned();
        }
    }

    pub fn active_builtin(&self) -> Option<VoiceFxPreset> {
        VoiceFxPreset::ALL
            .into_iter()
            .find(|p| p.id() == self.active_id)
    }

    pub fn is_effect_active(&self) -> bool {
        !self.master_bypass && self.active_id != VoiceFxPreset::Off.id()
    }

    pub fn active_display(&self) -> (String, String, String) {
        if let Some(builtin) = self.active_builtin() {
            return (
                builtin.emoji().to_owned(),
                builtin.label().to_owned(),
                builtin.short_label().to_owned(),
            );
        }
        if let Some(saved) = self.saved_recipes.iter().find(|s| s.id == self.active_id) {
            return (
                saved.recipe.meta.emoji.clone(),
                saved.recipe.meta.name.clone(),
                saved.recipe.meta.name.clone(),
            );
        }
        let off = VoiceFxPreset::Off;
        (
            off.emoji().to_owned(),
            off.label().to_owned(),
            off.short_label().to_owned(),
        )
    }

    pub fn resolve_recipe(&self, id: &str) -> Option<VoiceFxRecipe> {
        if let Some(builtin) = VoiceFxPreset::ALL.into_iter().find(|p| p.id() == id) {
            return Some(builtin.recipe());
        }
        self.saved_recipes
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.recipe.clone())
    }

    pub fn active_recipe(&self) -> VoiceFxRecipe {
        self.resolve_recipe(&self.active_id)
            .unwrap_or_else(|| VoiceFxPreset::Off.recipe())
    }

    pub fn compiled_with_mix(&self, recipe: &VoiceFxRecipe) -> CompiledVoiceFx {
        let mut params = recipe.params.sanitized();
        let mix = if self.master_mix.is_finite() {
            self.master_mix.clamp(0.0, 1.0)
        } else {
            1.0
        };
        params.dry_wet = (params.dry_wet * mix).clamp(0.0, 1.0);
        CompiledVoiceFx::compile(&params)
    }

    pub fn resolve_tx_compiled(&self) -> CompiledVoiceFx {
        if self.master_bypass {
            return CompiledVoiceFx::bypass();
        }
        let recipe = self.active_recipe();
        self.compiled_with_mix(&recipe)
    }

    pub fn sync_to_audio(&self) {
        let compiled = self.resolve_tx_compiled();
        let processing = &dc_voice::prefs().processing;
        let legacy = if self.master_bypass {
            VoiceFxPreset::Off
        } else {
            self.active_builtin().unwrap_or(VoiceFxPreset::Off)
        };
        // CRITICAL: Never follow set_tx_voice_fx_compiled with set_voice_fx(Off),
        // because set_voice_fx(Off) overwrites tx_voice_fx with bypass!
        processing.set_tx_voice_fx_recipe(&compiled, legacy);
        processing.set_voice_fx_monitor_gain(self.monitor_gain);
    }

    pub fn set_active(&mut self, id: &str) {
        self.active_id = id.to_owned();
        self.master_bypass = false;
        self.sync_to_audio();
        self.save();
    }

    pub fn set_master_bypass(&mut self, bypass: bool) {
        self.master_bypass = bypass;
        self.sync_to_audio();
        self.save();
    }

    pub fn set_master_mix(&mut self, mix: f32) {
        self.master_mix = if mix.is_finite() {
            mix.clamp(0.0, 1.0)
        } else {
            1.0
        };
        self.sync_to_audio();
    }

    pub fn set_monitor_gain(&mut self, gain: f32) {
        self.monitor_gain = if gain.is_finite() {
            gain.clamp(0.0, 2.0)
        } else {
            1.0
        };
        dc_voice::prefs()
            .processing
            .set_voice_fx_monitor_gain(self.monitor_gain);
    }

    pub fn is_favorite(&self, id: &str) -> bool {
        self.favorites.iter().any(|x| x == id)
    }

    pub fn toggle_favorite(&mut self, id: &str) {
        if let Some(pos) = self.favorites.iter().position(|x| x == id) {
            self.favorites.remove(pos);
        } else {
            self.favorites.push(id.to_owned());
        }
        self.save();
    }

    pub fn toggle_pin(&mut self, id: &str) {
        if let Some(pos) = self.pinned.iter().position(|x| x == id) {
            self.pinned.remove(pos);
        } else {
            self.pinned.push(id.to_owned());
        }
        self.save();
    }

    pub fn find_saved_by_origin(&self, origin_id: &str) -> Option<&SavedVoiceFx> {
        let needle = origin_id.trim();
        if needle.is_empty() {
            return None;
        }
        self.saved_recipes
            .iter()
            .find(|s| s.origin_id.as_deref() == Some(needle))
    }

    pub fn upsert_saved(&mut self, recipe: VoiceFxRecipe, source: &str, now_ms: u64) -> String {
        self.upsert_saved_with_origin(recipe, source, None, now_ms)
    }

    pub fn upsert_saved_with_origin(
        &mut self,
        mut recipe: VoiceFxRecipe,
        source: &str,
        origin_id: Option<String>,
        now_ms: u64,
    ) -> String {
        recipe = recipe.sanitized();
        let origin_clean = origin_id
            .map(|o| o.trim().to_owned())
            .filter(|o| !o.is_empty());

        if let Some(ref origin) = origin_clean
            && let Some(existing) = self
                .saved_recipes
                .iter_mut()
                .find(|s| s.origin_id.as_deref() == Some(origin.as_str()))
        {
            let existing_id = existing.id.clone();
            recipe.meta.id = existing_id.clone();
            existing.recipe = recipe;
            existing.source = source.to_owned();
            self.save();
            return existing_id;
        }

        let id = if recipe.meta.id.starts_with("saved:") || recipe.meta.id.starts_with("custom:") {
            recipe.meta.id.clone()
        } else {
            let clean: String = recipe
                .meta
                .name
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .take(32)
                .collect::<String>()
                .to_lowercase();
            format!(
                "saved:{}:{now_ms}",
                if clean.is_empty() { "voice" } else { &clean }
            )
        };
        recipe.meta.id = id.clone();
        if let Some(existing) = self.saved_recipes.iter_mut().find(|s| s.id == id) {
            existing.recipe = recipe;
            existing.source = source.to_owned();
            if origin_clean.is_some() {
                existing.origin_id = origin_clean;
            }
        } else {
            self.saved_recipes.push(SavedVoiceFx {
                id: id.clone(),
                recipe,
                source: source.to_owned(),
                origin_id: origin_clean,
                created_at_ms: now_ms,
            });
        }
        self.save();
        id
    }

    pub fn remove_saved(&mut self, id: &str) -> bool {
        let before = self.saved_recipes.len();
        self.saved_recipes.retain(|s| s.id != id);
        if self.saved_recipes.len() == before {
            return false;
        }
        self.favorites.retain(|x| x != id);
        self.pinned.retain(|x| x != id);
        self.hotkeys.preset_bindings.remove(id);
        if self.active_id == id {
            self.active_id = VoiceFxPreset::Off.id().to_owned();
            self.sync_to_audio();
        }
        self.save();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_snapshot_survives_and_bypass_preserves_active_id() {
        let mut store = VoiceFxStore::default();
        let mut recipe = VoiceFxPreset::Robot.recipe();
        recipe.meta.name = "My Robot".into();
        let id = store.upsert_saved(recipe, "online", 42);
        assert!(id.starts_with("saved:"));
        store.active_id = id.clone();
        store.master_bypass = true;
        assert!(store.resolve_tx_compiled().bypass);
        assert_eq!(store.active_id, id);
        store.master_bypass = false;
        assert!(!store.resolve_tx_compiled().bypass);
    }

    #[test]
    fn legacy_store_deserializes_with_default_mix_and_monitor_gain() {
        let raw = r#"{"active_id":"robot","master_bypass":false,"saved_recipes":[],"favorites":[],"pinned":[]}"#;
        let parsed: VoiceFxStore = serde_json::from_str(raw).expect("parse legacy store");
        assert_eq!(parsed.master_mix, 1.0);
        assert_eq!(parsed.monitor_gain, 1.0);
        assert_eq!(parsed.active_id, "robot");
    }

    #[test]
    fn upsert_with_origin_deduplicates_online_saves() {
        let mut store = VoiceFxStore::default();
        let r1 = VoiceFxPreset::Dalek.recipe();
        let id1 = store.upsert_saved_with_origin(
            r1.clone(),
            "online",
            Some("darth_breathing".into()),
            100,
        );
        let id2 = store.upsert_saved_with_origin(r1, "online", Some("darth_breathing".into()), 200);
        assert_eq!(id1, id2);
        assert_eq!(store.saved_recipes.len(), 1);
        assert!(store.find_saved_by_origin("darth_breathing").is_some());
    }

    #[test]
    fn sync_to_audio_keeps_saved_online_recipe_active_not_bypass() {
        let mut store = VoiceFxStore::default();
        let mut recipe = VoiceFxPreset::Chipmunk.recipe();
        recipe.meta.name = "Darth Breathing".into();
        let id =
            store.upsert_saved_with_origin(recipe, "online", Some("darth_breathing".into()), 77);
        store.active_id = id;
        store.master_bypass = false;
        store.master_mix = 0.8;
        store.monitor_gain = 1.25;
        store.sync_to_audio();
        assert!(!store.resolve_tx_compiled().bypass);
        assert_eq!(dc_voice::prefs().processing.voice_fx(), VoiceFxPreset::Off);
        assert!((dc_voice::prefs().processing.voice_fx_monitor_gain() - 1.25).abs() < 1e-4);
        // Clean up global atomic after test
        dc_voice::prefs()
            .processing
            .set_tx_voice_fx_recipe(&CompiledVoiceFx::bypass(), VoiceFxPreset::Off);
        dc_voice::prefs().processing.set_voice_fx_monitor_gain(1.0);
    }
}
