//! Persistent Voice FX store synced with `dc_voice::prefs().processing` and legacy `audio.voice_fx`.

use dc_voice::voice_fx::{CompiledVoiceFx, VoiceFxPreset, VoiceFxRecipe};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const VOICE_FX_STORAGE_KEY: &str = "gravecord.voice_fx.v1";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedVoiceFx {
    pub id: String,
    pub recipe: VoiceFxRecipe,
    pub source: String,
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
        for saved in &mut self.saved_recipes {
            saved.recipe = saved.recipe.clone().sanitized();
        }
        self.saved_recipes.retain(|s| !s.id.trim().is_empty());
    }

    pub fn active_builtin(&self) -> Option<VoiceFxPreset> {
        VoiceFxPreset::ALL
            .into_iter()
            .find(|p| p.id() == self.active_id)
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

    pub fn resolve_tx_compiled(&self) -> CompiledVoiceFx {
        if self.master_bypass {
            return CompiledVoiceFx::bypass();
        }
        let recipe = self.active_recipe();
        CompiledVoiceFx::compile(&recipe.params)
    }

    pub fn sync_to_audio(&self) {
        let compiled = self.resolve_tx_compiled();
        let processing = &dc_voice::prefs().processing;
        processing.set_tx_voice_fx_compiled(&compiled);
        let legacy = if self.master_bypass {
            VoiceFxPreset::Off
        } else {
            self.active_builtin().unwrap_or(VoiceFxPreset::Off)
        };
        processing.set_voice_fx(legacy);
    }

    pub fn set_active(&mut self, id: &str) {
        self.active_id = id.to_owned();
        self.master_bypass = false;
        self.sync_to_audio();
        self.save();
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

    pub fn upsert_saved(&mut self, mut recipe: VoiceFxRecipe, source: &str, now_ms: u64) -> String {
        recipe = recipe.sanitized();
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
        } else {
            self.saved_recipes.push(SavedVoiceFx {
                id: id.clone(),
                recipe,
                source: source.to_owned(),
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
}
