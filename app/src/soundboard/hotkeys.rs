//! Global hotkey formatting, conflict detection, and out-of-process Win32 hook lifecycle
//! for the Private Soundboard (backed by `dc_hotkey::start_named`).

use super::contract::{HotkeyCombo, PrivateSoundId, PrivateSoundLibrary};

/// Events dispatched when a registered global Private Soundboard hotkey fires.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrivateHotkeyEvent {
    PlaySound(PrivateSoundId),
    StopAll,
}

/// Describes an existing owner of a conflicting hotkey combination.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotkeyConflict {
    pub owner_name: String,
    /// `None` indicates the built-in Stop All hotkey owns the combo.
    pub owner_id: Option<PrivateSoundId>,
}

fn modifier_sort_rank(code: u32) -> Option<u8> {
    match code {
        162 => Some(0), // Left Ctrl
        163 => Some(1), // Right Ctrl
        17 => Some(2),  // Ctrl
        164 => Some(3), // Left Alt
        165 => Some(4), // Right Alt
        18 => Some(5),  // Alt
        160 => Some(6), // Left Shift
        161 => Some(7), // Right Shift
        16 => Some(8),  // Shift
        91 => Some(9),  // Left Win
        92 => Some(10), // Right Win
        _ => None,
    }
}

/// Returns a canonically sorted and deduplicated copy of `combo` while strictly preserving
/// numpad vs number-row virtual key codes and side-specific modifiers.
pub fn normalize_combo(combo: &HotkeyCombo) -> HotkeyCombo {
    let mut out = combo.clone();
    out.sort_by_key(|part| {
        let [kind, code, platform] = *part;
        if kind == dc_hotkey::KEYBOARD_KEY || kind == dc_hotkey::KEYBOARD_MODIFIER_KEY {
            if let Some(rank) = modifier_sort_rank(code) {
                return (0u8, rank as u32, kind, code, platform);
            }
        }
        (1u8, 0u32, kind, code, platform)
    });
    out.dedup();
    out
}

/// Checks whether `combo` conflicts with any other private sound's hotkey or the Stop All
/// hotkey inside `lib`.
pub fn find_hotkey_conflict(
    lib: &PrivateSoundLibrary,
    combo: &HotkeyCombo,
    exclude_sound_id: Option<&str>,
) -> Option<HotkeyConflict> {
    if combo.is_empty() {
        return None;
    }
    let target = normalize_combo(combo);
    for sound in &lib.sounds {
        if exclude_sound_id == Some(sound.id.as_str()) {
            continue;
        }
        if let Some(existing) = sound.hotkey.as_ref()
            && !existing.is_empty()
            && normalize_combo(existing) == target
        {
            return Some(HotkeyConflict {
                owner_name: sound.name.clone(),
                owner_id: Some(sound.id.clone()),
            });
        }
    }
    if let Some(stop_all) = lib.stop_all_hotkey.as_ref()
        && !stop_all.is_empty()
        && normalize_combo(stop_all) == target
    {
        return Some(HotkeyConflict {
            owner_name: "Stop All Sounds".to_owned(),
            owner_id: None,
        });
    }
    None
}

fn format_part(part: &[u32; 3]) -> String {
    let [kind, code, _platform] = *part;
    if kind == dc_hotkey::MOUSE_BUTTON {
        return format!("Mouse {}", code.saturating_add(1));
    }
    match code {
        // Modifiers (preserving side-specific codes)
        16 => "Shift".to_owned(),
        160 => "Left Shift".to_owned(),
        161 => "Right Shift".to_owned(),
        17 => "Ctrl".to_owned(),
        162 => "Left Ctrl".to_owned(),
        163 => "Right Ctrl".to_owned(),
        18 => "Alt".to_owned(),
        164 => "Left Alt".to_owned(),
        165 => "Right Alt".to_owned(),
        91 => "Left Win".to_owned(),
        92 => "Right Win".to_owned(),

        // Main-row digits (0x30..=0x39)
        0x30..=0x39 => ((b'0' + (code - 0x30) as u8) as char).to_string(),
        // Letters (0x41..=0x5A)
        0x41..=0x5A => ((b'A' + (code - 0x41) as u8) as char).to_string(),
        // Numpad digits (0x60..=0x69) — strictly distinct from number row
        0x60..=0x69 => format!("Num {}", code - 0x60),
        0x6A => "Num *".to_owned(),
        0x6B => "Num +".to_owned(),
        0x6D => "Num -".to_owned(),
        0x6E => "Num .".to_owned(),
        0x6F => "Num /".to_owned(),
        // Function keys F1..F24
        0x70..=0x87 => format!("F{}", code - 0x6F),

        // Common navigation and editing keys
        0x08 => "Backspace".to_owned(),
        0x09 => "Tab".to_owned(),
        0x0D => "Enter".to_owned(),
        0x13 => "Pause".to_owned(),
        0x14 => "Caps Lock".to_owned(),
        0x1B => "Esc".to_owned(),
        0x20 => "Space".to_owned(),
        0x21 => "Page Up".to_owned(),
        0x22 => "Page Down".to_owned(),
        0x23 => "End".to_owned(),
        0x24 => "Home".to_owned(),
        0x25 => "Left".to_owned(),
        0x26 => "Up".to_owned(),
        0x27 => "Right".to_owned(),
        0x28 => "Down".to_owned(),
        0x2C => "Print Screen".to_owned(),
        0x2D => "Insert".to_owned(),
        0x2E => "Delete".to_owned(),
        0x90 => "Num Lock".to_owned(),
        0x91 => "Scroll Lock".to_owned(),

        // Common OEM punctuation (US layout)
        0xBA => ";".to_owned(),
        0xBB => "=".to_owned(),
        0xBC => ",".to_owned(),
        0xBD => "-".to_owned(),
        0xBE => ".".to_owned(),
        0xBF => "/".to_owned(),
        0xC0 => "`".to_owned(),
        0xDB => "[".to_owned(),
        0xDC => "\\".to_owned(),
        0xDD => "]".to_owned(),
        0xDE => "'".to_owned(),

        other => format!("Key 0x{other:02X}"),
    }
}

/// Formats a hotkey combo into a clean English label (e.g. `Ctrl + Num 1`, `Alt + F5`).
pub fn format_hotkey(combo: &HotkeyCombo) -> String {
    if combo.is_empty() {
        return String::new();
    }
    let normalized = normalize_combo(combo);
    normalized
        .iter()
        .map(format_part)
        .collect::<Vec<_>>()
        .join(" + ")
}

/// Manages active global `dc_hotkey::Hook` registrations for private sounds and Stop All.
pub struct PrivateHotkeyManager {
    hooks: Vec<dc_hotkey::Hook>,
}

impl Default for PrivateHotkeyManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PrivateHotkeyManager {
    /// Creates an inactive manager with no OS hooks installed.
    pub fn new() -> Self {
        Self { hooks: Vec::new() }
    }

    /// Re-registers all active hotkeys from `lib`. Skips starting OS hooks during unit tests
    /// or `--capture` harness runs.
    pub fn sync(
        &mut self,
        lib: &PrivateSoundLibrary,
        enabled: bool,
        on_event: impl Fn(PrivateHotkeyEvent) + Send + Sync + 'static,
    ) {
        self.stop_all();
        if !enabled || !lib.global_hotkeys_enabled {
            return;
        }
        if cfg!(test) || crate::storage::is_capture_run() {
            return;
        }

        let callback = std::sync::Arc::new(on_event);
        for sound in &lib.sounds {
            let Some(combo) = sound.hotkey.as_ref().filter(|c| !c.is_empty()) else {
                continue;
            };
            let normalized = normalize_combo(combo);
            let sound_id = sound.id.clone();
            let cb = callback.clone();
            let hook_name = format!("soundboard:{sound_id}");
            let hook_label = format!("Soundboard: {}", sound.name);
            if let Ok(hook) =
                dc_hotkey::start_named(&hook_name, &hook_label, normalized, move |down| {
                    if down {
                        cb(PrivateHotkeyEvent::PlaySound(sound_id.clone()));
                    }
                })
            {
                self.hooks.push(hook);
            }
        }

        if let Some(stop_combo) = lib.stop_all_hotkey.as_ref().filter(|c| !c.is_empty()) {
            let normalized = normalize_combo(stop_combo);
            let cb = callback;
            if let Ok(hook) = dc_hotkey::start_named(
                "soundboard:stop_all",
                "Soundboard: Stop All Sounds",
                normalized,
                move |down| {
                    if down {
                        cb(PrivateHotkeyEvent::StopAll);
                    }
                },
            ) {
                self.hooks.push(hook);
            }
        }
    }

    /// Releases and drops all registered OS hotkey hooks.
    pub fn stop_all(&mut self) {
        for hook in self.hooks.drain(..) {
            hook.stop();
        }
    }

    /// Number of currently active OS hotkey registrations.
    pub fn active_count(&self) -> usize {
        self.hooks.len()
    }
}

impl Drop for PrivateHotkeyManager {
    fn drop(&mut self) {
        self.stop_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::soundboard::contract::PrivateSoundEntry;

    #[test]
    fn normalize_combo_sorts_dedups_and_preserves_distinct_codes() {
        let a = vec![[0, 0x61, 0], [0, 17, 0], [0, 0x61, 0]];
        let b = vec![[0, 17, 0], [0, 0x61, 0]];
        assert_eq!(normalize_combo(&a), normalize_combo(&b));

        // Numpad 1 (0x61) must stay distinct from main-row 1 (0x31).
        assert_ne!(
            normalize_combo(&vec![[0, 0x61, 0]]),
            normalize_combo(&vec![[0, 0x31, 0]])
        );
        // Left Ctrl (162) must stay distinct from Right Ctrl (163).
        assert_ne!(
            normalize_combo(&vec![[0, 162, 0]]),
            normalize_combo(&vec![[0, 163, 0]])
        );
    }

    #[test]
    fn format_hotkey_distinguishes_numpad_digits_and_mouse_buttons() {
        assert_eq!(
            format_hotkey(&vec![[0, 17, 0], [0, 0x61, 0]]),
            "Ctrl + Num 1"
        );
        assert_eq!(format_hotkey(&vec![[0, 16, 0], [0, 0x31, 0]]), "Shift + 1");
        assert_eq!(format_hotkey(&vec![[0, 18, 0], [0, 0x74, 0]]), "Alt + F5");
        assert_eq!(
            format_hotkey(&vec![[dc_hotkey::MOUSE_BUTTON, 3, 0]]),
            "Mouse 4"
        );
        assert_eq!(format_hotkey(&vec![]), "");
    }

    #[test]
    fn find_hotkey_conflict_detects_sounds_and_stop_all() {
        let mut lib = PrivateSoundLibrary::default();
        lib.stop_all_hotkey = Some(vec![[0, 17, 0], [0, 0x1B, 0]]);
        lib.sounds.push(PrivateSoundEntry {
            id: "s1".to_owned(),
            name: "Airhorn".to_owned(),
            hotkey: Some(vec![[0, 0x61, 0], [0, 17, 0]]),
            ..PrivateSoundEntry::default()
        });

        let same = vec![[0, 17, 0], [0, 0x61, 0]];
        let conflict = find_hotkey_conflict(&lib, &same, None).unwrap();
        assert_eq!(conflict.owner_name, "Airhorn");
        assert_eq!(conflict.owner_id.as_deref(), Some("s1"));

        // Excluding the owning sound clears the conflict.
        assert!(find_hotkey_conflict(&lib, &same, Some("s1")).is_none());

        // Main-row 1 does not conflict with Numpad 1.
        assert!(find_hotkey_conflict(&lib, &vec![[0, 17, 0], [0, 0x31, 0]], None).is_none());

        // Stop All conflict is reported with owner_id == None.
        let stop_conflict =
            find_hotkey_conflict(&lib, &vec![[0, 0x1B, 0], [0, 17, 0]], None).unwrap();
        assert_eq!(stop_conflict.owner_name, "Stop All Sounds");
        assert_eq!(stop_conflict.owner_id, None);
    }

    #[test]
    fn manager_skips_os_hooks_in_tests() {
        let mut mgr = PrivateHotkeyManager::new();
        let mut lib = PrivateSoundLibrary::default();
        lib.sounds.push(PrivateSoundEntry {
            id: "s1".to_owned(),
            name: "Test".to_owned(),
            hotkey: Some(vec![[0, 0x61, 0]]),
            ..PrivateSoundEntry::default()
        });
        mgr.sync(&lib, true, |_| {});
        assert_eq!(mgr.active_count(), 0);
        mgr.stop_all();
        assert_eq!(mgr.active_count(), 0);
    }
}
