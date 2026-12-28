//! Per-device audio presets and auto-switching keyed by audio device ID/name.
//!
//! Persists cleanly in `storage.json` under [`DEVICE_PROFILES_STORAGE_KEY`] and
//! [`DUCKING_STORAGE_KEY`] with `#[serde(default)]` for full backward compatibility.

use dc_voice::{DuckingSnapshot, NoiseSuppressionMode};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// `storage.json` key holding [`DeviceProfileStore`].
pub const DEVICE_PROFILES_STORAGE_KEY: &str = "audio.device_profiles";

/// `storage.json` key holding [`DuckingSnapshot`].
pub const DUCKING_STORAGE_KEY: &str = "audio.ducking";

/// `storage.json` key holding [`dc_voice::FocusVoiceSnapshot`].
pub const FOCUS_VOICE_STORAGE_KEY: &str = "audio.focus_voice";

/// Saved audio preset associated with one input or output device ID/name.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceAudioProfile {
    pub input_gain: f32,
    pub output_gain: f32,
    pub noise_suppression: NoiseSuppressionMode,
    pub isolation_strength: f32,
    pub echo_cancellation: bool,
    pub room_echo: bool,
    pub automatic_gain_control: bool,
    pub tx_volume: f32,
    pub monitor_volume: f32,
}

impl Default for DeviceAudioProfile {
    fn default() -> Self {
        Self {
            input_gain: 1.0,
            output_gain: 1.0,
            noise_suppression: NoiseSuppressionMode::KrispBalanced,
            isolation_strength: 0.70,
            echo_cancellation: true,
            room_echo: false,
            automatic_gain_control: true,
            tx_volume: 1.0,
            monitor_volume: 1.0,
        }
    }
}

impl DeviceAudioProfile {
    /// Captures the currently active `dc-voice` engine settings and soundboard mixer levels.
    pub fn capture_current(tx_volume: f32, monitor_volume: f32) -> Self {
        let p = dc_voice::prefs();
        let proc = &p.processing;
        Self {
            input_gain: p.input_gain().clamp(0.0, 1.0),
            output_gain: p.output_gain().clamp(0.0, 2.0),
            noise_suppression: proc.suppression(),
            isolation_strength: proc.isolation_strength().clamp(0.0, 1.0),
            echo_cancellation: proc.echo_cancellation(),
            room_echo: proc.room_echo(),
            automatic_gain_control: proc.automatic_gain_control(),
            tx_volume: if tx_volume.is_finite() {
                tx_volume.clamp(0.0, 1.0)
            } else {
                1.0
            },
            monitor_volume: if monitor_volume.is_finite() {
                monitor_volume.clamp(0.0, 1.0)
            } else {
                1.0
            },
        }
    }

    /// Applies this profile directly to `dc-voice` atomics (zero audio callback locking).
    pub fn apply_to_engine(&self) {
        let clean = self.sanitized();
        let p = dc_voice::prefs();
        p.set_input_gain(clean.input_gain);
        p.set_output_gain(clean.output_gain);
        p.processing.set_suppression(clean.noise_suppression);
        p.processing
            .set_isolation_strength(clean.isolation_strength);
        p.processing.set_echo_cancellation(clean.echo_cancellation);
        p.processing.set_room_echo(clean.room_echo);
        p.processing
            .set_automatic_gain_control(clean.automatic_gain_control);
    }

    pub fn sanitized(&self) -> Self {
        let clamp = |v: f32, lo: f32, hi: f32, fallback: f32| {
            if v.is_finite() {
                v.clamp(lo, hi)
            } else {
                fallback
            }
        };
        Self {
            input_gain: clamp(self.input_gain, 0.0, 1.0, 1.0),
            output_gain: clamp(self.output_gain, 0.0, 2.0, 1.0),
            noise_suppression: self.noise_suppression,
            isolation_strength: clamp(self.isolation_strength, 0.0, 1.0, 0.70),
            echo_cancellation: self.echo_cancellation,
            room_echo: self.room_echo,
            automatic_gain_control: self.automatic_gain_control,
            tx_volume: clamp(self.tx_volume, 0.0, 1.0, 1.0),
            monitor_volume: clamp(self.monitor_volume, 0.0, 1.0, 1.0),
        }
    }
}

/// Persisted map of audio device IDs/names to their saved [`DeviceAudioProfile`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceProfileStore {
    pub auto_switch_enabled: bool,
    pub profiles: BTreeMap<String, DeviceAudioProfile>,
}

impl DeviceProfileStore {
    /// Normalizes a device ID/name key (empty means system default).
    pub fn normalize_key(device: Option<&str>) -> String {
        match device.map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => name.to_owned(),
            None => "__default__".to_owned(),
        }
    }

    pub fn save_profile(&mut self, device: Option<&str>, profile: DeviceAudioProfile) {
        let key = Self::normalize_key(device);
        self.profiles.insert(key, profile.sanitized());
    }

    pub fn get_profile(&self, device: Option<&str>) -> Option<&DeviceAudioProfile> {
        let key = Self::normalize_key(device);
        self.profiles.get(&key)
    }

    pub fn remove_profile(&mut self, device: Option<&str>) -> bool {
        let key = Self::normalize_key(device);
        self.profiles.remove(&key).is_some()
    }
}

/// Loads [`DeviceProfileStore`] from `storage.json`.
pub fn load_device_profiles() -> DeviceProfileStore {
    crate::storage::get(DEVICE_PROFILES_STORAGE_KEY)
        .and_then(|v| serde_json::from_value::<DeviceProfileStore>(v).ok())
        .unwrap_or_default()
}

/// Persists [`DeviceProfileStore`] to `storage.json`.
pub fn save_device_profiles(store: &DeviceProfileStore) {
    if let Ok(value) = serde_json::to_value(store) {
        crate::storage::set(DEVICE_PROFILES_STORAGE_KEY, value);
    }
}

/// Loads [`DuckingSnapshot`] from `storage.json` and pushes it to `dc-voice`.
pub fn load_and_apply_ducking() -> DuckingSnapshot {
    let snap = crate::storage::get(DUCKING_STORAGE_KEY)
        .and_then(|v| serde_json::from_value::<DuckingSnapshot>(v).ok())
        .unwrap_or_default()
        .sanitized();
    dc_voice::prefs().ducking.apply(snap);
    snap
}

/// Persists [`DuckingSnapshot`] to `storage.json` and pushes it to `dc-voice`.
pub fn save_and_apply_ducking(snap: DuckingSnapshot) {
    let clean = snap.sanitized();
    dc_voice::prefs().ducking.apply(clean);
    if let Ok(value) = serde_json::to_value(clean) {
        crate::storage::set(DUCKING_STORAGE_KEY, value);
    }
}

/// Loads [`dc_voice::FocusVoiceSnapshot`] from `storage.json` and pushes it to `dc-voice`.
pub fn load_and_apply_focus_voice() -> dc_voice::FocusVoiceSnapshot {
    let snap = crate::storage::get(FOCUS_VOICE_STORAGE_KEY)
        .and_then(|v| serde_json::from_value::<dc_voice::FocusVoiceSnapshot>(v).ok())
        .unwrap_or_default()
        .sanitized();
    dc_voice::prefs().focus_duck.apply(snap);
    snap
}

/// Persists [`dc_voice::FocusVoiceSnapshot`] to `storage.json` and pushes it to `dc-voice`.
pub fn save_and_apply_focus_voice(snap: dc_voice::FocusVoiceSnapshot) {
    let clean = snap.sanitized();
    dc_voice::prefs().focus_duck.apply(clean);
    if let Ok(value) = serde_json::to_value(clean) {
        crate::storage::set(FOCUS_VOICE_STORAGE_KEY, value);
    }
}

/// Auto-switches engine settings to the saved profile for `device` if enabled and present.
pub fn maybe_auto_switch(device: Option<&str>) -> Option<DeviceAudioProfile> {
    let store = load_device_profiles();
    if !store.auto_switch_enabled {
        return None;
    }
    let profile = store.get_profile(device)?.sanitized();
    profile.apply_to_engine();
    Some(profile)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_profile_store_normalizes_keys_and_sanitizes() {
        let mut store = DeviceProfileStore::default();
        assert_eq!(DeviceProfileStore::normalize_key(None), "__default__");
        assert_eq!(DeviceProfileStore::normalize_key(Some("  ")), "__default__");
        assert_eq!(
            DeviceProfileStore::normalize_key(Some("Mic USB")),
            "Mic USB"
        );
        store.save_profile(
            Some("Mic USB"),
            DeviceAudioProfile {
                input_gain: 9.0,
                output_gain: -1.0,
                tx_volume: f32::NAN,
                noise_suppression: NoiseSuppressionMode::RnNoise2Balanced,
                ..DeviceAudioProfile::default()
            },
        );
        let loaded = store.get_profile(Some("Mic USB")).expect("saved");
        assert_eq!(loaded.input_gain, 1.0);
        assert_eq!(loaded.output_gain, 0.0);
        assert_eq!(loaded.tx_volume, 1.0);
        assert_eq!(
            loaded.noise_suppression,
            NoiseSuppressionMode::RnNoise2Balanced
        );
        assert!(store.remove_profile(Some("Mic USB")));
        assert!(store.get_profile(Some("Mic USB")).is_none());
    }

    #[test]
    fn focus_voice_snapshot_serde_default_and_clamping() {
        let legacy: dc_voice::FocusVoiceSnapshot = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.duck_db, -15.0);
        assert_eq!(legacy.release_speed, dc_voice::FocusReleaseSpeed::Balanced);
        assert!(legacy.clear_on_leave);
        assert_eq!(legacy.clarity_boost_db, 0.0);

        let extreme = dc_voice::FocusVoiceSnapshot {
            duck_db: -999.0,
            attack_ms: 0.1,
            clarity_boost_db: 20.0,
            speech_threshold: f32::NAN,
            release_speed: dc_voice::FocusReleaseSpeed::Smooth,
            clear_on_leave: false,
        }
        .sanitized();
        assert_eq!(extreme.duck_db, -36.0);
        assert_eq!(extreme.attack_ms, 5.0);
        assert_eq!(extreme.clarity_boost_db, 4.0);
        assert_eq!(extreme.speech_threshold, 0.012);
        assert!(!extreme.clear_on_leave);
    }
}
