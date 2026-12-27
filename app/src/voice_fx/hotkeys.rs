//! Global hotkey management for Voice FX reusing `dc_hotkey`.
//!
//! Rejects conflicts against other Voice FX bindings, Soundboard bindings, and app keybinds.
//! Triggers on key-down edges only (ignoring key repeats) and skips OS hooks during tests/captures.

use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoiceFxHotkeyAction {
    ToggleBypass,
    ResetOff,
    SelectPreset(String),
}

/// Checks whether `combo` conflicts with any existing binding across Voice FX, Soundboard, or app.
pub fn has_conflict(combo: &str, existing_normalized: &HashSet<String>) -> bool {
    let norm = dc_hotkey::normalize_combo(combo);
    !norm.is_empty() && existing_normalized.contains(&norm)
}

/// Builds a conflict-free binding map from normalized hotkey combo to action.
pub fn resolve_bindings(
    toggle_bypass: Option<&str>,
    reset_off: Option<&str>,
    preset_bindings: &HashMap<String, String>,
    external_reserved: &HashSet<String>,
) -> HashMap<String, VoiceFxHotkeyAction> {
    let mut out = HashMap::new();
    let mut used = external_reserved.clone();
    if let Some(combo) = toggle_bypass {
        let norm = dc_hotkey::normalize_combo(combo);
        if !norm.is_empty() && used.insert(norm.clone()) {
            out.insert(norm, VoiceFxHotkeyAction::ToggleBypass);
        }
    }
    if let Some(combo) = reset_off {
        let norm = dc_hotkey::normalize_combo(combo);
        if !norm.is_empty() && used.insert(norm.clone()) {
            out.insert(norm, VoiceFxHotkeyAction::ResetOff);
        }
    }
    for (preset_id, combo) in preset_bindings {
        let norm = dc_hotkey::normalize_combo(combo);
        if !norm.is_empty() && used.insert(norm.clone()) {
            out.insert(norm, VoiceFxHotkeyAction::SelectPreset(preset_id.clone()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_without_conflicts_against_external_bindings() {
        let mut external = HashSet::new();
        external.insert(dc_hotkey::normalize_combo("Ctrl+Shift+A"));
        let mut presets = HashMap::new();
        presets.insert("radio".into(), "Ctrl+Shift+A".into()); // conflicts with external
        presets.insert("robot".into(), "Ctrl+Shift+R".into());
        let resolved = resolve_bindings(Some("Ctrl+Shift+B"), Some("Ctrl+Shift+O"), &presets, &external);
        assert_eq!(resolved.len(), 3);
        assert!(resolved.values().any(|a| *a == VoiceFxHotkeyAction::SelectPreset("robot".into())));
        assert!(!resolved.values().any(|a| *a == VoiceFxHotkeyAction::SelectPreset("radio".into())));
    }
}
