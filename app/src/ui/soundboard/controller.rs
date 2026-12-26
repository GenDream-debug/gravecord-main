//! Orchestration glue connecting the Private Soundboard library, `dc-voice` multi-layer mixer,
//! global hotkeys, drag-and-drop import, waveform trimmer modal, share picker, and in-chat cards
//! to `Root`.

use super::{
    pack_card::{self, PackCardAction, PackCardProps, PackCardStatus},
    share_card::{self, ShareCardAction, ShareCardProps, ShareCardStatus},
    share_picker::{self, SharePickerProps, SharePickerStatus, ShareTarget},
    trimmer_modal::{self, TrimmerLocalEvent, TrimmerState},
};
use crate::{
    editor::{Editor, EditorEvent},
    net::{Request, Update, Upload},
    soundboard::{
        audio_io,
        contract::{
            ActiveSoundTelemetry, CallEventSlotKind, OnlineSoundItem, PrivateSoundEntry,
            SUPPORTED_AUDIO_EXTENSIONS, SoundboardDragTarget, SoundboardMixMode,
            SoundboardPlaybackSnapshot, SoundboardPopoutTab, SoundboardUiAction,
        },
        hotkeys::{self, PrivateHotkeyEvent},
        online, pack, share, store,
    },
    ui::{Root, color, saved::ToastIcon},
};
use dc_state::{ChannelKind, Id, Message};
use dc_voice::sound::{self, Decoded, Handle, Output};
use gpui::{
    AnyElement, ClipboardItem, Context, Entity, FontWeight, IntoElement, MouseButton,
    PathPromptOptions, ScrollHandle, SharedString, Subscription, Window, div, prelude::*, px, rgba,
};
use serde_json::Value;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tracing::warn;

/// Compact picker state for assigning a custom local-only Join/Leave sound to a friend.
#[derive(Clone, Debug)]
pub(in crate::ui) struct FriendSoundPickerState {
    pub user_id: Id,
    pub display_name: String,
    pub active_slot: CallEventSlotKind,
}

/// Live playback state tracked in the UI for decoding/downloading clips, local-only
/// playback (while self-muted or alone in VC), and Server Sounds.
#[derive(Clone)]
pub(in crate::ui) struct ActiveLocalPlayback {
    pub sound_id: String,
    pub name: String,
    pub handle: Handle,
    pub started_at: Instant,
    pub duration_ms: u32,
    pub looping: bool,
    pub is_tx: bool,
    pub is_loading: bool,
    pub has_local_monitor: bool,
    pub tx_submitted: bool,
}

impl ActiveLocalPlayback {
    pub fn progress(&self) -> f32 {
        if self.is_loading || self.duration_ms == 0 {
            return 0.0;
        }
        let elapsed_ms = self.started_at.elapsed().as_secs_f32() * 1000.0;
        let dur = self.duration_ms as f32;
        if self.looping {
            (elapsed_ms % dur) / dur
        } else {
            (elapsed_ms / dur).clamp(0.0, 1.0)
        }
    }
}

/// Self-contained UI and async state for the GIF-style Online Soundboard tab.
pub(in crate::ui) struct OnlineTabState {
    pub category: String,
    pub query: String,
    pub items: Vec<OnlineSoundItem>,
    pub page: u32,
    pub has_more: bool,
    pub loading: bool,
    pub loading_more: bool,
    pub error: Option<String>,
    pub initial_loaded: bool,
    fresh_until: Option<std::time::Instant>,
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
    pub request_gen: u64,
    pub search_gen: u64,
    pub search: Option<(Entity<Editor>, Subscription)>,
    pub scroll: ScrollHandle,
    pub clip_cache: Arc<Mutex<online::OnlineClipCache>>,
    pub saving_ids: HashSet<String>,
    pub saved_ids: HashSet<String>,
    pub loading_ids: HashSet<String>,
}

impl OnlineTabState {
    fn invalidate_results(&mut self) {
        self.cancel.take();
        self.search_gen = self.search_gen.wrapping_add(1);
        self.items.clear();
        self.has_more = false;
        self.page = 1;
        self.error = None;
        self.loading = true;
        self.loading_more = false;
    }

    fn accepts(&self, generation: u64, request: u64, query: &str, category: &str) -> bool {
        self.search_gen == generation
            && self.request_gen == request
            && self.query.trim().to_lowercase() == query
            && self.category == category
    }
}

#[test]
fn soundboard_rejects_stale_progress_during_debounce() {
    let mut tab = OnlineTabState::default();
    tab.query = " Dune ".into();
    let (cancel, mut rx) = tokio::sync::oneshot::channel();
    tab.cancel = Some(cancel);
    tab.invalidate_results();
    assert_eq!(
        rx.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Closed)
    );
    assert!(!tab.accepts(0, 0, "", "Trending"));
    assert!(!tab.accepts(1, 0, "dune", "New"));
    assert!(tab.accepts(1, 0, "dune", "Trending"));
    tab.invalidate_results();
    assert!(!tab.accepts(1, 0, "dune", "Trending"));
}

impl Default for OnlineTabState {
    fn default() -> Self {
        Self {
            category: "Trending".to_owned(),
            query: String::new(),
            items: Vec::new(),
            page: 1,
            has_more: false,
            loading: false,
            loading_more: false,
            error: None,
            initial_loaded: false,
            fresh_until: None,
            cancel: None,
            request_gen: 0,
            search_gen: 0,
            search: None,
            scroll: ScrollHandle::new(),
            clip_cache: Arc::new(Mutex::new(online::OnlineClipCache::default())),
            saving_ids: HashSet::new(),
            saved_ids: HashSet::new(),
            loading_ids: HashSet::new(),
        }
    }
}

const AUDIO_FILE_FILTERS: &[crate::ui::native_dialog::FileFilter] = &[
    crate::ui::native_dialog::FileFilter {
        name: "Audio, video clips, and Gravecord sounds",
        spec: "*.mp3;*.wav;*.ogg;*.opus;*.flac;*.m4a;*.aac;*.webm;*.mp4;*.m4v;*.mov;*.mkv;*.gcsound;*.gcpack",
    },
    crate::ui::native_dialog::FileFilter {
        name: "All files",
        spec: "*.*",
    },
];

fn to_voice_mix_mode(mode: SoundboardMixMode) -> dc_voice::SoundboardMixMode {
    match mode {
        SoundboardMixMode::Replace => dc_voice::SoundboardMixMode::Replace,
        SoundboardMixMode::Overlap => dc_voice::SoundboardMixMode::Overlap,
    }
}

fn build_play_spec(
    entry: &PrivateSoundEntry,
    mix_mode: SoundboardMixMode,
    gain: f32,
) -> dc_voice::SoundboardPlaySpec {
    dc_voice::SoundboardPlaySpec {
        sound_id: entry.id.clone(),
        name: entry.name.clone(),
        trim_start_ms: entry.trim_start_ms,
        trim_end_ms: entry.trim_end_ms,
        fade_in_ms: entry.fade_in_ms,
        fade_out_ms: entry.fade_out_ms,
        gain,
        loop_enabled: entry.loop_enabled,
        mix_mode: to_voice_mix_mode(mix_mode),
    }
}

fn is_supported_audio_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("gcsound")
                || ext.eq_ignore_ascii_case("gcpack")
                || SUPPORTED_AUDIO_EXTENSIONS
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(ext))
        })
}

fn sanitize_export_stem(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = clean.trim().trim_matches('.');
    if trimmed.is_empty() {
        "sound".to_owned()
    } else {
        trimmed.chars().take(48).collect()
    }
}

impl Root {
    pub(in crate::ui) fn ensure_private_search(&mut self, cx: &mut Context<Self>) {
        if self.soundboard.private.private_search.is_some() {
            return;
        }
        let search = cx.new(|cx| {
            let mut editor = Editor::search(crate::ui::editor_style(), cx);
            editor.set_keeps_text(true);
            editor.set_placeholder("Search sounds or hotkeys…".to_owned());
            editor
        });
        let sub = cx.subscribe(&search, |this, _, event: &EditorEvent, cx| {
            match event {
                EditorEvent::Cancel => this.close_panel_popout(cx),
                EditorEvent::Edited => {
                    this.soundboard
                        .private
                        .private_scroll
                        .set_offset(gpui::point(px(0.), px(0.)));
                }
                EditorEvent::Submit(_) => {}
            }
            cx.notify();
        });
        self.soundboard.private.private_search = Some((search, sub));
    }

    pub(in crate::ui) fn has_active_local_playbacks(&self) -> bool {
        self.soundboard
            .private
            .active_playbacks
            .iter()
            .any(|p| !p.handle.is_finished() && !p.handle.is_stopped())
    }

    pub(in crate::ui) fn prune_finished_playbacks(&mut self) {
        let tx_ids: HashSet<String> = self
            .call
            .as_ref()
            .map(|call| {
                call.controls
                    .soundboard_telemetry()
                    .active
                    .into_iter()
                    .map(|info| info.sound_id)
                    .collect()
            })
            .unwrap_or_default();
        self.soundboard.private.active_playbacks.retain(|p| {
            if p.handle.is_stopped() || p.handle.is_finished() {
                return false;
            }
            if p.is_loading {
                return p.started_at.elapsed() <= Duration::from_secs(15);
            }
            if !p.has_local_monitor && !p.tx_submitted {
                return false;
            }
            if !p.has_local_monitor && p.tx_submitted {
                return !tx_ids.contains(&p.sound_id)
                    && p.started_at.elapsed() <= Duration::from_millis(300);
            }
            // Local monitor is playing: allow looping or duration + 2.5s grace.
            p.looping
                || p.duration_ms == 0
                || p.started_at.elapsed() <= Duration::from_millis(u64::from(p.duration_ms) + 2500)
        });
        self.soundboard
            .private
            .local_handles
            .retain(|h| !h.is_finished() && !h.is_stopped());
    }

    pub(in crate::ui) fn register_active_playback(&mut self, entry: ActiveLocalPlayback) {
        self.soundboard.private.active_playbacks.retain(|p| {
            !p.handle.is_finished() && !p.handle.is_stopped() && p.sound_id != entry.sound_id
        });
        self.soundboard.private.active_playbacks.push(entry);
    }

    fn apply_drag_ratio(&mut self, target: SoundboardDragTarget, ratio: f32) {
        let ratio = ratio.clamp(0.0, 1.0);
        match target {
            SoundboardDragTarget::TxVolume => {
                self.soundboard.private.library.tx_volume = ratio;
                self.soundboard.external_volumes.tx_volume = ratio;
            }
            SoundboardDragTarget::MonitorVolume => {
                self.soundboard.private.library.monitor_volume = ratio;
                self.soundboard.private.library.monitor_muted = false;
                self.soundboard.external_volumes.monitor_volume = ratio;
            }
            SoundboardDragTarget::EditorGain => {
                if let Some(trimmer) = self.soundboard.private.trimmer.as_mut() {
                    trimmer.gain = (ratio * 2.0).clamp(0.0, 2.0);
                }
            }
            SoundboardDragTarget::EditorFadeIn => {
                if let Some(trimmer) = self.soundboard.private.trimmer.as_mut() {
                    trimmer.fade_in_ms = (ratio * 500.0).round() as u16;
                }
            }
            SoundboardDragTarget::EditorFadeOut => {
                if let Some(trimmer) = self.soundboard.private.trimmer.as_mut() {
                    trimmer.fade_out_ms = (ratio * 500.0).round() as u16;
                }
            }
            SoundboardDragTarget::TrimmerStart => {
                if let Some(trimmer) = self.soundboard.private.trimmer.as_mut() {
                    let target_ms = (ratio * trimmer.duration_ms as f32).round() as u32;
                    let cur_end = trimmer.trim_end_ms.unwrap_or(trimmer.duration_ms);
                    let (next_start, next_end) = trimmer_modal::clamp_trim_range(
                        trimmer_modal::TrimHandle::Start,
                        target_ms,
                        trimmer.trim_start_ms,
                        cur_end,
                        trimmer.duration_ms,
                    );
                    trimmer.trim_start_ms = next_start;
                    trimmer.trim_end_ms = if next_end >= trimmer.duration_ms {
                        None
                    } else {
                        Some(next_end)
                    };
                }
            }
            SoundboardDragTarget::TrimmerEnd => {
                if let Some(trimmer) = self.soundboard.private.trimmer.as_mut() {
                    let target_ms = (ratio * trimmer.duration_ms as f32).round() as u32;
                    let cur_end = trimmer.trim_end_ms.unwrap_or(trimmer.duration_ms);
                    let (next_start, next_end) = trimmer_modal::clamp_trim_range(
                        trimmer_modal::TrimHandle::End,
                        target_ms,
                        trimmer.trim_start_ms,
                        cur_end,
                        trimmer.duration_ms,
                    );
                    trimmer.trim_start_ms = next_start;
                    trimmer.trim_end_ms = if next_end >= trimmer.duration_ms {
                        None
                    } else {
                        Some(next_end)
                    };
                }
            }
        }
    }

    pub(in crate::ui) fn handle_soundboard_drag_move(
        &mut self,
        event: &gpui::MouseMoveEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(target) = self.soundboard.private.active_drag else {
            return false;
        };
        if event.pressed_button != Some(gpui::MouseButton::Left) {
            self.handle_soundboard_drag_end(cx);
            return false;
        }
        let Some(bounds) = self
            .soundboard
            .private
            .slider_bounds
            .borrow()
            .get(&target)
            .copied()
        else {
            return false;
        };
        let ratio = ((f32::from(event.position.x) - f32::from(bounds.origin.x))
            / f32::from(bounds.size.width).max(1.0))
        .clamp(0.0, 1.0);
        self.apply_drag_ratio(target, ratio);
        cx.notify();
        true
    }

    pub(in crate::ui) fn handle_soundboard_drag_end(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(target) = self.soundboard.private.active_drag.take() else {
            return false;
        };
        if matches!(
            target,
            SoundboardDragTarget::TxVolume | SoundboardDragTarget::MonitorVolume
        ) {
            self.save_private_library();
            self.save_external_volumes();
        }
        if let Some(trimmer) = self.soundboard.private.trimmer.as_mut() {
            trimmer.dragging_handle = None;
        }
        cx.notify();
        true
    }

    pub(in crate::ui) fn private_sound_playback_snapshot(&self) -> SoundboardPlaybackSnapshot {
        let mut active: Vec<ActiveSoundTelemetry> = Vec::new();
        if let Some(call) = self.call.as_ref() {
            for info in call.controls.soundboard_telemetry().active {
                let entry = ActiveSoundTelemetry {
                    sound_id: info.sound_id,
                    name: info.name,
                    progress: info.progress.clamp(0.0, 1.0),
                    looping: info.looping,
                    is_tx: true,
                    is_loading: false,
                };
                if let Some(pos) = active.iter().position(|a| a.sound_id == entry.sound_id) {
                    active.remove(pos);
                }
                active.push(entry);
            }
        }
        for local in &self.soundboard.private.active_playbacks {
            if local.handle.is_finished() || local.handle.is_stopped() {
                continue;
            }
            if active.iter().any(|a| a.sound_id == local.sound_id) {
                continue;
            }
            let include = local.is_loading
                || local.has_local_monitor
                || (local.tx_submitted
                    && local.started_at.elapsed() < Duration::from_millis(300)
                    && (local.looping || local.duration_ms == 0 || local.progress() < 1.));
            if !include {
                continue;
            }
            active.push(ActiveSoundTelemetry {
                sound_id: local.sound_id.clone(),
                name: local.name.clone(),
                progress: local.progress(),
                looping: local.looping,
                is_tx: local.is_tx,
                is_loading: local.is_loading,
            });
        }
        let (preview_active, preview_sound_id, preview_name, preview_progress) = self
            .soundboard
            .private
            .active_preview
            .as_ref()
            .filter(|h| h.is_active())
            .map(|h| {
                (
                    true,
                    Some(h.sound_id().to_owned()),
                    Some(h.name().to_owned()),
                    h.progress().clamp(0.0, 1.0),
                )
            })
            .unwrap_or((false, None, None, 0.0));
        SoundboardPlaybackSnapshot {
            active,
            preview_active,
            preview_sound_id,
            preview_name,
            preview_progress,
        }
    }

    pub(in crate::ui) fn sync_private_hotkeys(&mut self) {
        let enabled = crate::plugin_on!("ExternalSoundboard")
            && self.soundboard.private.library.global_hotkeys_enabled;
        let updates = self.updates.clone();
        self.soundboard.private.hotkeys_synced_on = Some(enabled);
        self.soundboard.private.hotkeys.sync(
            &self.soundboard.private.library,
            enabled,
            move |ev| {
                let _ = updates.send(Update::PrivateSoundHotkey(ev));
            },
        );
    }

    pub(in crate::ui) fn ensure_private_hotkeys_synced(&mut self) {
        let wanted = crate::plugin_on!("ExternalSoundboard")
            && self.soundboard.private.library.global_hotkeys_enabled;
        if self.soundboard.private.hotkeys_synced_on != Some(wanted) {
            self.sync_private_hotkeys();
        }
    }

    fn stop_single_sound(&mut self, sound_id: &str, cx: &mut Context<Self>) {
        if let Some(call) = &self.call {
            call.controls.stop_soundboard_id(sound_id);
        }
        self.soundboard.private.active_playbacks.retain(|p| {
            if p.sound_id == sound_id {
                p.handle.stop();
                false
            } else {
                !p.handle.is_finished() && !p.handle.is_stopped()
            }
        });
        if self
            .soundboard
            .private
            .active_preview
            .as_ref()
            .is_some_and(|p| p.sound_id() == sound_id)
            && let Some(prev) = self.soundboard.private.active_preview.take()
        {
            prev.stop();
        }
        self.soundboard.private.online.loading_ids.remove(sound_id);
        self.soundboard
            .private
            .local_handles
            .retain(|h| !h.is_finished() && !h.is_stopped());
        if self
            .soundboard
            .private
            .call_event_lifecycle
            .is_leaving_with_new_sound()
        {
            let leave_id = self
                .soundboard
                .private
                .library
                .call_event_sounds
                .leave
                .sound_id
                .as_deref()
                .unwrap_or("call_event:leave");
            if sound_id == leave_id {
                self.finish_leave_voice(cx);
                return;
            }
        }
        cx.notify();
    }

    pub(super) fn private_stop_all(&mut self, smooth: bool) {
        self.soundboard.private.play_gen = self.soundboard.private.play_gen.wrapping_add(1);
        if let Some(preview) = self.soundboard.private.active_preview.take() {
            preview.stop();
        }
        self.soundboard.private.share_preview_msg_id = None;
        for entry in self.soundboard.private.active_playbacks.drain(..) {
            entry.handle.stop();
        }
        for handle in self.soundboard.private.local_handles.drain(..) {
            handle.stop();
        }
        if let Some(inj) = self.soundboard.injected.take() {
            inj.stop();
        }
        self.soundboard.private.online.loading_ids.clear();
        if let Some(call) = &self.call {
            if smooth && !self.engine_mute() {
                call.controls.stop_soundboard_smooth();
            } else {
                call.controls.stop_soundboard();
            }
        }
    }

    pub(super) fn start_private_telemetry_pulse(&mut self, cx: &mut Context<Self>) {
        if self.soundboard.private.telemetry_pulse_active {
            return;
        }
        self.soundboard.private.telemetry_pulse_active = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
                let keep_going = this
                    .update(cx, |root, cx| {
                        root.prune_finished_playbacks();
                        let active =
                            root.any_soundboard_playing() || root.has_active_local_playbacks();
                        if !active {
                            root.soundboard.private.telemetry_pulse_active = false;
                            root.soundboard.private.share_preview_msg_id = None;
                        }
                        cx.notify();
                        active
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    pub(in crate::ui) fn save_private_library(&self) {
        store::save_library(&self.soundboard.private.library);
    }

    fn is_sound_actively_playing(&self, sound_id: &str) -> bool {
        if self.call.as_ref().is_some_and(|call| {
            call.controls
                .soundboard_telemetry()
                .active
                .iter()
                .any(|a| a.sound_id == sound_id)
        }) {
            return true;
        }
        self.soundboard
            .private
            .active_playbacks
            .iter()
            .any(|p| p.sound_id == sound_id && !p.handle.is_finished() && !p.handle.is_stopped())
    }

    fn play_private_sound_in_call(&mut self, sound_id: &str, cx: &mut Context<Self>) {
        if !crate::plugin_on!("ExternalSoundboard") {
            return;
        }
        let Some(entry) = self.soundboard.private.library.find(sound_id).cloned() else {
            return;
        };
        let mix_mode = self.soundboard.private.library.mix_mode;
        // Clicking an already-playing sound in Replace mode or Loop mode stops it cleanly.
        if self.is_sound_actively_playing(sound_id)
            && (entry.loop_enabled || mix_mode == SoundboardMixMode::Replace)
        {
            self.stop_single_sound(sound_id, cx);
            return;
        }
        let Some(dir) = store::private_soundboard_dir() else {
            return;
        };
        let Some(path) = store::resolve_sound_path(&dir, &entry) else {
            return;
        };
        let lib_tx_vol = self.soundboard.private.library.tx_volume.clamp(0.0, 1.0);
        let lib_mon_vol = if self.soundboard.private.library.monitor_muted || self.self_deaf {
            0.0
        } else {
            self.soundboard
                .private
                .library
                .monitor_volume
                .clamp(0.0, 1.0)
        };
        let tx_allowed = self.private_tx_allowed();
        if self.call.is_some() && !tx_allowed {
            if self.engine_mute() {
                self.show_toast(
                    "Unmute your mic to transmit sounds to call".to_owned(),
                    ToastIcon::Clock,
                    cx,
                );
            }
            if lib_mon_vol <= 0.0 {
                return;
            }
        }
        let controls = tx_allowed
            .then(|| self.call.as_ref().map(|c| c.controls.clone()))
            .flatten();
        let output_gain = dc_voice::prefs().output_gain();
        let tx_gain = (entry.effective_gain() * lib_tx_vol).clamp(0.0, 2.0);
        let mon_gain = (entry.effective_gain() * lib_mon_vol).clamp(0.0, 1.0);
        let is_tx = controls.is_some() && tx_gain > 0.0;
        if !is_tx && mon_gain <= 0.0 {
            return;
        }
        let tx_spec = build_play_spec(&entry, mix_mode, tx_gain);
        let mon_spec = build_play_spec(&entry, mix_mode, mon_gain);

        let handle = Handle::new();
        self.soundboard
            .private
            .local_handles
            .retain(|h| !h.is_finished() && !h.is_stopped());
        self.soundboard
            .private
            .active_playbacks
            .retain(|p| !p.handle.is_finished() && !p.handle.is_stopped());
        let my_gen = if mix_mode == SoundboardMixMode::Replace {
            self.soundboard.private.play_gen = self.soundboard.private.play_gen.wrapping_add(1);
            if let Some(prev) = self.soundboard.private.active_preview.take() {
                prev.stop();
            }
            for p in self.soundboard.private.active_playbacks.drain(..) {
                p.handle.stop();
            }
            for h in self.soundboard.private.local_handles.drain(..) {
                h.stop();
            }
            self.soundboard.private.online.loading_ids.clear();
            if let Some(prev_inj) = self.soundboard.injected.take() {
                prev_inj.stop();
            }
            if let Some(call) = &self.call {
                if self.engine_mute() {
                    call.controls.stop_soundboard();
                } else {
                    call.controls.stop_soundboard_smooth();
                }
            }
            self.soundboard.private.play_gen
        } else {
            let cur_gen = self.soundboard.private.play_gen;
            self.soundboard.private.active_playbacks.retain(|p| {
                if p.sound_id == entry.id {
                    p.handle.stop();
                    false
                } else {
                    true
                }
            });
            while self.soundboard.private.active_playbacks.len() >= 4 {
                self.soundboard
                    .private
                    .active_playbacks
                    .remove(0)
                    .handle
                    .stop();
            }
            cur_gen
        };
        let cached_pcm = self
            .soundboard
            .private
            .pcm_cache
            .try_lock()
            .ok()
            .and_then(|mut c| c.get(&entry.id));
        if is_tx {
            self.soundboard.injected = Some(handle.clone());
        }
        if mon_gain > 0.0 {
            self.soundboard.private.local_handles.push(handle.clone());
        }
        self.register_active_playback(ActiveLocalPlayback {
            sound_id: entry.id.clone(),
            name: entry.name.clone(),
            handle: handle.clone(),
            started_at: Instant::now(),
            duration_ms: entry.effective_duration_ms(),
            looping: entry.loop_enabled,
            is_tx,
            is_loading: cached_pcm.is_none(),
            has_local_monitor: false,
            tx_submitted: false,
        });

        let play_pcm = move |pcm: Arc<[f32]>,
                             ctrl: Option<dc_voice::Controls>,
                             tx_spec: dc_voice::SoundboardPlaySpec,
                             mon_spec: dc_voice::SoundboardPlaySpec,
                             tx_gain: f32,
                             mon_gain: f32,
                             output_gain: f32,
                             handle: Handle|
              -> (bool, bool) {
            if handle.is_stopped() || pcm.is_empty() {
                return (false, false);
            }
            let mut tx_started = false;
            if let Some(ctrl) = ctrl
                && tx_gain > 0.0
            {
                ctrl.send_soundboard_pcm(pcm.clone(), tx_spec, handle.clone());
                tx_started = true;
            }
            let mut mon_started = false;
            if mon_gain > 0.0 && !handle.is_stopped() {
                let rendered = dc_voice::render_trimmed_pcm(&pcm, &mon_spec);
                if !rendered.is_empty() {
                    let decoded = Arc::new(Decoded {
                        rate: audio_io::SOUNDBOARD_SAMPLE_RATE,
                        channels: 1,
                        samples: rendered,
                    });
                    let factor = crate::ui::soundboard::engine_factor(mon_gain, output_gain);
                    if mon_spec.loop_enabled {
                        sound::play_looped(decoded, factor, Output::Voice, &handle);
                    } else {
                        sound::play(decoded, factor, Output::Voice, &handle);
                    }
                    mon_started = true;
                }
            }
            (tx_started, mon_started)
        };

        if let Some(pcm) = cached_pcm {
            let (tx_started, mon_started) = play_pcm(
                pcm,
                controls,
                tx_spec,
                mon_spec,
                tx_gain,
                mon_gain,
                output_gain,
                handle.clone(),
            );
            if tx_started || mon_started {
                if let Some(active) = self
                    .soundboard
                    .private
                    .active_playbacks
                    .iter_mut()
                    .find(|p| p.sound_id == entry.id)
                {
                    active.is_loading = false;
                    active.started_at = Instant::now();
                    active.tx_submitted = tx_started;
                    active.has_local_monitor = mon_started;
                }
                self.start_private_telemetry_pulse(cx);
            } else {
                handle.stop();
                self.soundboard
                    .private
                    .active_playbacks
                    .retain(|p| p.sound_id != entry.id);
            }
            cx.notify();
            return;
        }

        let cache = self.soundboard.private.pcm_cache.clone();
        let id = entry.id.clone();
        let updates = self.updates.clone();
        let needs_analysis = entry.duration_ms == 0 || entry.waveform_peaks.is_empty();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let analysis = audio_io::decode_and_analyze_file(&path)?;
                    let pcm = analysis.pcm_48k_mono.clone();
                    if let Ok(mut c) = cache.lock() {
                        c.insert(id.clone(), pcm.clone());
                    }
                    if needs_analysis {
                        let _ = updates.send(Update::PrivateSoundAnalyzed {
                            sound_id: id,
                            result: Ok((
                                analysis.duration_ms,
                                analysis.waveform_peaks,
                                analysis.norm_gain,
                            )),
                        });
                    }
                    Ok::<(Arc<[f32]>, u32), String>((pcm, analysis.duration_ms))
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                if (mix_mode == SoundboardMixMode::Replace
                    && root.soundboard.private.play_gen != my_gen)
                    || handle.is_stopped()
                {
                    return;
                }
                match res {
                    Ok((pcm, analyzed_dur)) => {
                        let (tx_started, mon_started) = play_pcm(
                            pcm,
                            controls,
                            tx_spec,
                            mon_spec,
                            tx_gain,
                            mon_gain,
                            output_gain,
                            handle.clone(),
                        );
                        if tx_started || mon_started {
                            if let Some(active) = root
                                .soundboard
                                .private
                                .active_playbacks
                                .iter_mut()
                                .find(|p| p.sound_id == entry.id)
                            {
                                active.is_loading = false;
                                active.started_at = Instant::now();
                                active.tx_submitted = tx_started;
                                active.has_local_monitor = mon_started;
                                if active.duration_ms == 0 {
                                    active.duration_ms = analyzed_dur;
                                }
                            }
                            root.start_private_telemetry_pulse(cx);
                        } else {
                            handle.stop();
                            root.soundboard
                                .private
                                .active_playbacks
                                .retain(|p| p.sound_id != entry.id);
                        }
                        cx.notify();
                    }
                    Err(err) => {
                        warn!(sound_id = %entry.id, "failed to decode private sound: {err}");
                        root.soundboard
                            .private
                            .active_playbacks
                            .retain(|p| p.sound_id != entry.id);
                        root.show_toast("Failed to decode audio".to_owned(), ToastIcon::Clock, cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        self.start_private_telemetry_pulse(cx);
        cx.notify();
    }

    pub(in crate::ui) fn reset_online_scroll(&self) {
        self.soundboard
            .private
            .online
            .scroll
            .set_offset(gpui::point(px(0.), px(0.)));
    }

    pub(in crate::ui) fn reset_private_scroll(&self) {
        self.soundboard
            .private
            .private_scroll
            .set_offset(gpui::point(px(0.), px(0.)));
    }

    pub(in crate::ui) fn backfill_missing_sound_metadata(&mut self) {
        let Some(dir) = store::private_soundboard_dir() else {
            return;
        };
        let private = &mut self.soundboard.private;
        let to_backfill: Vec<PrivateSoundEntry> = private
            .library
            .sounds
            .iter()
            .filter(|entry| {
                (entry.duration_ms == 0 || entry.waveform_peaks.is_empty())
                    && private.backfilled_ids.insert(entry.id.clone())
            })
            .cloned()
            .collect();
        for entry in to_backfill {
            if let Some(path) = store::resolve_sound_path(&dir, &entry) {
                let updates = self.updates.clone();
                audio_io::spawn_background_analysis(
                    entry.id,
                    path,
                    self.soundboard.private.pcm_cache.clone(),
                    move |sound_id, res| {
                        let mapped = res.map(|a| (a.duration_ms, a.waveform_peaks, a.norm_gain));
                        let _ = updates.send(Update::PrivateSoundAnalyzed {
                            sound_id,
                            result: mapped,
                        });
                    },
                );
            }
        }
    }

    pub(in crate::ui) fn ensure_online_search(&mut self, cx: &mut Context<Self>) {
        if self.soundboard.private.online.search.is_some() {
            return;
        }
        let search = cx.new(|cx| {
            let mut editor = Editor::search(crate::ui::editor_style(), cx);
            editor.set_keeps_text(true);
            editor.set_placeholder("Search online sounds…".to_owned());
            editor
        });
        let sub = cx.subscribe(&search, |this, ed, event: &EditorEvent, cx| {
            match event {
                EditorEvent::Cancel => this.close_panel_popout(cx),
                EditorEvent::Edited => {
                    let query = ed.read(cx).text().to_owned();
                    this.soundboard.private.online.query = query;
                    this.reset_online_scroll();
                    this.soundboard.private.online.invalidate_results();
                    let search_gen = this.soundboard.private.online.search_gen;
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(280))
                            .await;
                        let _ = this.update(cx, |root, cx| {
                            if root.soundboard.private.online.search_gen == search_gen {
                                root.fetch_online_page(1, false, cx);
                            }
                        });
                    })
                    .detach();
                }
                EditorEvent::Submit(_) => {
                    this.soundboard.private.online.query = ed.read(cx).text().to_owned();
                    this.soundboard.private.online.invalidate_results();
                    this.reset_online_scroll();
                    this.fetch_online_page(1, false, cx);
                }
            }
            cx.notify();
        });
        self.soundboard.private.online.search = Some((search, sub));
    }

    pub(in crate::ui) fn ensure_online_initial_load(&mut self, cx: &mut Context<Self>) {
        let state = &self.soundboard.private.online;
        let expired = state.category == "New"
            && state.query.is_empty()
            && state
                .fresh_until
                .is_some_and(|t| t <= std::time::Instant::now());
        if (state.initial_loaded && !expired) || state.loading || state.loading_more {
            return;
        }
        self.soundboard.private.online.initial_loaded = true;
        self.fetch_online_page(1, false, cx);
    }

    fn fetch_online_page(&mut self, page: u32, append: bool, cx: &mut Context<Self>) {
        if !append {
            self.reset_online_scroll();
        }
        self.soundboard.private.online.request_gen =
            self.soundboard.private.online.request_gen.wrapping_add(1);
        let req_gen = self.soundboard.private.online.request_gen;
        if !append {
            self.soundboard.private.online.invalidate_results();
            self.soundboard.private.online.fresh_until =
                Some(std::time::Instant::now() + std::time::Duration::from_secs(150));
        }
        self.soundboard.private.online.loading = !append;
        self.soundboard.private.online.loading_more = append;
        self.soundboard.private.online.error = None;
        let (cancel, cancelled) = tokio::sync::oneshot::channel();
        self.soundboard.private.online.cancel = Some(cancel);
        let generation = self.soundboard.private.online.search_gen;
        let query = self.soundboard.private.online.query.trim().to_lowercase();
        let category = self.soundboard.private.online.category.clone();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let params = (query.clone(), category.clone());
            let task = cx.background_executor().spawn(async move {
                online::fetch_online_sounds(&params.0, &params.1, page, cancelled, |items| {
                    let _ = tx.send(items);
                })
            });
            while let Some(items) = rx.recv().await {
                if !this
                    .update(cx, |root, cx| {
                        let state = &mut root.soundboard.private.online;
                        if !state.accepts(generation, req_gen, &query, &category) {
                            return false;
                        }
                        state.items = items;
                        cx.notify();
                        true
                    })
                    .unwrap_or(false)
                {
                    return;
                }
            }
            let res = task.await;
            let _ = this.update(cx, |root, cx| {
                if !root
                    .soundboard
                    .private
                    .online
                    .accepts(generation, req_gen, &query, &category)
                {
                    return;
                }
                root.soundboard.private.online.loading = false;
                root.soundboard.private.online.loading_more = false;
                match res {
                    Ok(result) => {
                        root.soundboard.private.online.page = result.page;
                        root.soundboard.private.online.has_more = result.has_more;
                        if append {
                            for item in result.items {
                                if !root.soundboard.private.online.items.iter().any(|existing| {
                                    existing.id == item.id
                                        || online::normalize_title_for_dedup(&existing.title)
                                            == online::normalize_title_for_dedup(&item.title)
                                }) {
                                    root.soundboard.private.online.items.push(item);
                                }
                            }
                        } else {
                            root.soundboard.private.online.items = result.items;
                            root.reset_online_scroll();
                        }
                        online::rank_search(&mut root.soundboard.private.online.items, &query);
                        for item in &root.soundboard.private.online.items {
                            let fp = item.fingerprint();
                            if root
                                .soundboard
                                .private
                                .library
                                .sounds
                                .iter()
                                .any(|s| s.source_fingerprint.as_deref() == Some(fp.as_str()))
                            {
                                root.soundboard
                                    .private
                                    .online
                                    .saved_ids
                                    .insert(item.id.clone());
                            }
                        }
                    }
                    Err(err) => {
                        root.soundboard.private.online.error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn play_online_sound(
        &mut self,
        item: OnlineSoundItem,
        preview_only: bool,
        cx: &mut Context<Self>,
    ) {
        if preview_only {
            if let Some(prev) = self.soundboard.private.active_preview.as_ref()
                && prev.sound_id() == item.id
                && prev.is_active()
            {
                if let Some(prev) = self.soundboard.private.active_preview.take() {
                    prev.stop();
                }
                cx.notify();
                return;
            }
        } else {
            let mix_mode = self.soundboard.private.library.mix_mode;
            if self.is_sound_actively_playing(&item.id) && mix_mode == SoundboardMixMode::Replace {
                self.stop_single_sound(&item.id, cx);
                return;
            }
        }

        let lib_tx_vol = self.soundboard.private.library.tx_volume.clamp(0.0, 1.0);
        let lib_mon_vol = if self.soundboard.private.library.monitor_muted || self.self_deaf {
            0.0
        } else {
            self.soundboard
                .private
                .library
                .monitor_volume
                .clamp(0.0, 1.0)
        };
        let mix_mode = self.soundboard.private.library.mix_mode;
        let tx_allowed = !preview_only && self.private_tx_allowed();
        if !preview_only && self.call.is_some() && !tx_allowed {
            if self.engine_mute() {
                self.show_toast(
                    "Unmute your mic to transmit sounds to call".to_owned(),
                    ToastIcon::Clock,
                    cx,
                );
            }
            if lib_mon_vol <= 0.0 {
                return;
            }
        }
        let controls = tx_allowed
            .then(|| self.call.as_ref().map(|c| c.controls.clone()))
            .flatten();
        let output_gain = dc_voice::prefs().output_gain();
        let tx_gain = lib_tx_vol.clamp(0.0, 1.0);
        let mon_gain = if preview_only {
            self.soundboard
                .private
                .library
                .monitor_volume
                .clamp(0.1, 1.0)
        } else {
            lib_mon_vol.clamp(0.0, 1.0)
        };
        let is_tx = controls.is_some() && tx_gain > 0.0;
        if !preview_only && !is_tx && mon_gain <= 0.0 {
            return;
        }
        let handle = Handle::new();
        let my_gen = if !preview_only {
            self.soundboard
                .private
                .local_handles
                .retain(|h| !h.is_finished() && !h.is_stopped());
            self.soundboard
                .private
                .active_playbacks
                .retain(|p| !p.handle.is_finished() && !p.handle.is_stopped());
            let online_gen = if mix_mode == SoundboardMixMode::Replace {
                self.soundboard.private.play_gen = self.soundboard.private.play_gen.wrapping_add(1);
                if let Some(prev) = self.soundboard.private.active_preview.take() {
                    prev.stop();
                }
                for p in self.soundboard.private.active_playbacks.drain(..) {
                    p.handle.stop();
                }
                for h in self.soundboard.private.local_handles.drain(..) {
                    h.stop();
                }
                self.soundboard.private.online.loading_ids.clear();
                if let Some(prev_inj) = self.soundboard.injected.take() {
                    prev_inj.stop();
                }
                if let Some(call) = &self.call {
                    if self.engine_mute() {
                        call.controls.stop_soundboard();
                    } else {
                        call.controls.stop_soundboard_smooth();
                    }
                }
                self.soundboard.private.play_gen
            } else {
                let cur_gen = self.soundboard.private.play_gen;
                self.soundboard.private.active_playbacks.retain(|p| {
                    if p.sound_id == item.id {
                        p.handle.stop();
                        false
                    } else {
                        true
                    }
                });
                while self.soundboard.private.active_playbacks.len() >= 4 {
                    self.soundboard
                        .private
                        .active_playbacks
                        .remove(0)
                        .handle
                        .stop();
                }
                cur_gen
            };
            if is_tx {
                self.soundboard.injected = Some(handle.clone());
            }
            if mon_gain > 0.0 {
                self.soundboard.private.local_handles.push(handle.clone());
            }
            self.register_active_playback(ActiveLocalPlayback {
                sound_id: item.id.clone(),
                name: item.title.clone(),
                handle: handle.clone(),
                started_at: Instant::now(),
                duration_ms: 0,
                looping: false,
                is_tx,
                is_loading: true,
                has_local_monitor: false,
                tx_submitted: false,
            });
            self.soundboard
                .private
                .online
                .loading_ids
                .insert(item.id.clone());
            self.start_private_telemetry_pulse(cx);
            online_gen
        } else {
            self.soundboard
                .private
                .online
                .loading_ids
                .insert(item.id.clone());
            self.soundboard.private.play_gen
        };
        cx.notify();

        let clip_cache = self.soundboard.private.online.clip_cache.clone();
        let item_c = item.clone();
        let item_id = item.id.clone();
        let item_title = item.title.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let cached = clip_cache.lock().ok().and_then(|mut c| c.get(&item_c.id));
                    let (bytes, ext) = match cached {
                        Some(pair) => pair,
                        None => {
                            let downloaded = online::download_online_audio(&item_c)?;
                            if let Ok(mut c) = clip_cache.lock() {
                                c.insert(item_c.id.clone(), downloaded.0.clone(), downloaded.1);
                            }
                            downloaded
                        }
                    };
                    let pcm = dc_voice::decode_audio_to_48k_mono(&bytes, Some(ext))
                        .map_err(|e| e.to_owned())?;
                    Ok::<Vec<f32>, String>(pcm)
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                let superseded = root.soundboard.private.play_gen != my_gen;
                if preview_only {
                    if superseded {
                        return;
                    }
                    root.soundboard.private.online.loading_ids.remove(&item_id);
                } else {
                    if (mix_mode == SoundboardMixMode::Replace && superseded) || handle.is_stopped()
                    {
                        return;
                    }
                    root.soundboard.private.online.loading_ids.remove(&item_id);
                }
                match res {
                    Ok(pcm) => {
                        let duration_ms = ((pcm.len() as u64).saturating_mul(1000)
                            / audio_io::SOUNDBOARD_SAMPLE_RATE as u64)
                            .min(u32::MAX as u64) as u32;
                        let pcm_arc: Arc<[f32]> = Arc::from(pcm);
                        if preview_only {
                            if let Some(prev) = root.soundboard.private.active_preview.take() {
                                prev.stop();
                            }
                            let spec = dc_voice::SoundboardPlaySpec {
                                sound_id: item_id,
                                name: item_title,
                                trim_start_ms: 0,
                                trim_end_ms: None,
                                fade_in_ms: 0,
                                fade_out_ms: 0,
                                gain: 1.0,
                                loop_enabled: false,
                                mix_mode: dc_voice::SoundboardMixMode::Replace,
                            };
                            let preview_handle =
                                dc_voice::play_local_preview(pcm_arc, spec, mon_gain);
                            root.soundboard.private.active_preview = Some(preview_handle);
                            root.start_private_telemetry_pulse(cx);
                        } else {
                            let tx_spec = dc_voice::SoundboardPlaySpec {
                                sound_id: item_id.clone(),
                                name: item_title.clone(),
                                trim_start_ms: 0,
                                trim_end_ms: None,
                                fade_in_ms: 0,
                                fade_out_ms: 0,
                                gain: tx_gain,
                                loop_enabled: false,
                                mix_mode: to_voice_mix_mode(mix_mode),
                            };
                            let mon_spec = dc_voice::SoundboardPlaySpec {
                                gain: mon_gain,
                                ..tx_spec.clone()
                            };
                            let mut tx_started = false;
                            if !pcm_arc.is_empty()
                                && let Some(ctrl) = controls
                                && tx_gain > 0.0
                            {
                                ctrl.send_soundboard_pcm(pcm_arc.clone(), tx_spec, handle.clone());
                                tx_started = true;
                            }
                            let mut mon_started = false;
                            if !pcm_arc.is_empty() && mon_gain > 0.0 && !handle.is_stopped() {
                                let rendered = dc_voice::render_trimmed_pcm(&pcm_arc, &mon_spec);
                                if !rendered.is_empty() {
                                    let decoded = Arc::new(Decoded {
                                        rate: audio_io::SOUNDBOARD_SAMPLE_RATE,
                                        channels: 1,
                                        samples: rendered,
                                    });
                                    let factor =
                                        crate::ui::soundboard::engine_factor(mon_gain, output_gain);
                                    sound::play(decoded, factor, Output::Voice, &handle);
                                    mon_started = true;
                                }
                            }
                            if tx_started || mon_started {
                                if let Some(active) = root
                                    .soundboard
                                    .private
                                    .active_playbacks
                                    .iter_mut()
                                    .find(|p| p.sound_id == item_id)
                                {
                                    active.is_loading = false;
                                    active.started_at = Instant::now();
                                    active.duration_ms = duration_ms;
                                    active.tx_submitted = tx_started;
                                    active.has_local_monitor = mon_started;
                                }
                                root.start_private_telemetry_pulse(cx);
                            } else {
                                handle.stop();
                                root.soundboard
                                    .private
                                    .active_playbacks
                                    .retain(|p| p.sound_id != item_id);
                            }
                        }
                    }
                    Err(err) => {
                        root.soundboard
                            .private
                            .active_playbacks
                            .retain(|p| p.sound_id != item_id);
                        root.show_toast(err, ToastIcon::Clock, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_online_sound(&mut self, item: OnlineSoundItem, cx: &mut Context<Self>) {
        if self.soundboard.private.online.saving_ids.contains(&item.id) {
            return;
        }
        self.soundboard
            .private
            .online
            .saving_ids
            .insert(item.id.clone());
        cx.notify();

        let clip_cache = self.soundboard.private.online.clip_cache.clone();
        let item_c = item.clone();
        let item_id = item.id.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let cached = clip_cache.lock().ok().and_then(|mut c| c.get(&item_c.id));
                    let (bytes, ext) = match cached {
                        Some(pair) => pair,
                        None => {
                            let downloaded = online::download_online_audio(&item_c)?;
                            if let Ok(mut c) = clip_cache.lock() {
                                c.insert(item_c.id.clone(), downloaded.0.clone(), downloaded.1);
                            }
                            downloaded
                        }
                    };
                    let analysis = audio_io::decode_and_analyze_bytes(&bytes, Some(ext))?;
                    Ok::<(Vec<u8>, &'static str, audio_io::AudioAnalysis), String>((
                        bytes, ext, analysis,
                    ))
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                root.soundboard.private.online.saving_ids.remove(&item_id);
                match res {
                    Ok((bytes, ext, analysis)) => {
                        let Some(dir) = store::private_soundboard_dir() else {
                            root.show_toast(
                                "Storage folder unavailable".to_owned(),
                                ToastIcon::Clock,
                                cx,
                            );
                            cx.notify();
                            return;
                        };
                        match store::save_online_sound_to_library(
                            &mut root.soundboard.private.library,
                            &dir,
                            &item,
                            &bytes,
                            ext,
                            Some(&analysis),
                        ) {
                            Ok((entry, created)) => {
                                root.soundboard
                                    .private
                                    .online
                                    .saved_ids
                                    .insert(item.id.clone());
                                if created {
                                    if let Ok(mut c) = root.soundboard.private.pcm_cache.lock() {
                                        c.insert(entry.id, analysis.pcm_48k_mono);
                                    }
                                    root.save_private_library();
                                    root.show_toast(
                                        "Saved to My Sounds!".to_owned(),
                                        ToastIcon::Bookmark,
                                        cx,
                                    );
                                } else {
                                    root.show_toast(
                                        "Already in My Sounds".to_owned(),
                                        ToastIcon::Bookmark,
                                        cx,
                                    );
                                }
                            }
                            Err(err) => {
                                root.show_toast(err, ToastIcon::Clock, cx);
                            }
                        }
                    }
                    Err(err) => {
                        root.show_toast(err, ToastIcon::Clock, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn preview_private_sound_spec(
        &mut self,
        id: &str,
        trim_start_ms: u32,
        trim_end_ms: Option<u32>,
        fade_in_ms: u16,
        fade_out_ms: u16,
        gain: f32,
        auto_normalize: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(prev) = self.soundboard.private.active_preview.take() {
            let same = prev.sound_id() == id && prev.is_active();
            prev.stop();
            if same {
                cx.notify();
                return;
            }
        }
        let Some(entry) = self.soundboard.private.library.find(id).cloned() else {
            return;
        };
        let Some(dir) = store::private_soundboard_dir() else {
            return;
        };
        let Some(path) = store::resolve_sound_path(&dir, &entry) else {
            return;
        };
        let mon_vol = self
            .soundboard
            .private
            .library
            .monitor_volume
            .clamp(0.0, 1.0);
        let volume = (mon_vol.max(0.1)).clamp(0.0, 1.0);
        let norm = if auto_normalize {
            entry.norm_gain.clamp(0.25, 2.0)
        } else {
            1.0
        };
        let effective_gain = (gain.clamp(0.0, 2.0) * norm).clamp(0.0, 2.0);
        let spec = dc_voice::SoundboardPlaySpec {
            sound_id: entry.id.clone(),
            name: entry.name.clone(),
            trim_start_ms,
            trim_end_ms,
            fade_in_ms,
            fade_out_ms,
            gain: effective_gain,
            loop_enabled: false,
            mix_mode: dc_voice::SoundboardMixMode::Replace,
        };
        let cached = self
            .soundboard
            .private
            .pcm_cache
            .try_lock()
            .ok()
            .and_then(|mut c| c.get(id));
        if let Some(pcm) = cached {
            let handle = dc_voice::play_local_preview(pcm, spec, volume);
            self.soundboard.private.active_preview = Some(handle);
            self.start_private_telemetry_pulse(cx);
            cx.notify();
            return;
        }
        let cache = self.soundboard.private.pcm_cache.clone();
        let sound_id = entry.id.clone();
        let updates = self.updates.clone();
        let needs_analysis = entry.duration_ms == 0 || entry.waveform_peaks.is_empty();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { audio_io::decode_and_analyze_file(&path) })
                .await;
            if let Ok(analysis) = res {
                let pcm = analysis.pcm_48k_mono.clone();
                if let Ok(mut c) = cache.lock() {
                    c.insert(sound_id.clone(), pcm.clone());
                }
                if needs_analysis {
                    let _ = updates.send(Update::PrivateSoundAnalyzed {
                        sound_id,
                        result: Ok((
                            analysis.duration_ms,
                            analysis.waveform_peaks,
                            analysis.norm_gain,
                        )),
                    });
                }
                let _ = this.update(cx, |root, cx| {
                    let handle = dc_voice::play_local_preview(pcm, spec, volume);
                    root.soundboard.private.active_preview = Some(handle);
                    root.start_private_telemetry_pulse(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn test_in_call_selection(
        &mut self,
        id: &str,
        trim_start_ms: u32,
        trim_end_ms: Option<u32>,
        fade_in_ms: u16,
        fade_out_ms: u16,
        gain: f32,
        auto_normalize: bool,
        cx: &mut Context<Self>,
    ) {
        if self.call.is_none() {
            self.show_toast(
                "Join a voice channel to test in call".to_owned(),
                ToastIcon::Clock,
                cx,
            );
            return;
        }
        if !self.private_tx_allowed() {
            if self.engine_mute() {
                self.show_toast(
                    "Unmute your mic to transmit sounds to call".to_owned(),
                    ToastIcon::Clock,
                    cx,
                );
            }
            return;
        }
        let Some(entry) = self.soundboard.private.library.find(id).cloned() else {
            return;
        };
        let Some(dir) = store::private_soundboard_dir() else {
            return;
        };
        let Some(path) = store::resolve_sound_path(&dir, &entry) else {
            return;
        };
        let Some(ctrl) = self.call.as_ref().map(|c| c.controls.clone()) else {
            return;
        };
        let norm = if auto_normalize {
            entry.norm_gain.clamp(0.25, 2.0)
        } else {
            1.0
        };
        let effective_gain = (gain.clamp(0.0, 2.0) * norm).clamp(0.0, 2.0);
        let lib_tx_vol = self.soundboard.private.library.tx_volume.clamp(0.0, 1.0);
        let lib_mon_vol = if self.soundboard.private.library.monitor_muted || self.self_deaf {
            0.0
        } else {
            self.soundboard
                .private
                .library
                .monitor_volume
                .clamp(0.0, 1.0)
        };
        let tx_gain = (effective_gain * lib_tx_vol).clamp(0.0, 2.0);
        let mon_gain = (effective_gain * lib_mon_vol).clamp(0.0, 1.0);
        if tx_gain <= 0.0 && mon_gain <= 0.0 {
            return;
        }
        let output_gain = dc_voice::prefs().output_gain();
        let start_ms = trim_start_ms;
        let end_ms = trim_end_ms.unwrap_or(entry.duration_ms);
        let sel_dur_ms = end_ms.saturating_sub(start_ms);
        let tx_spec = dc_voice::SoundboardPlaySpec {
            sound_id: entry.id.clone(),
            name: entry.name.clone(),
            trim_start_ms,
            trim_end_ms,
            fade_in_ms,
            fade_out_ms,
            gain: tx_gain,
            loop_enabled: false,
            mix_mode: dc_voice::SoundboardMixMode::Replace,
        };
        let mon_spec = dc_voice::SoundboardPlaySpec {
            gain: mon_gain,
            ..tx_spec.clone()
        };

        let handle = Handle::new();
        for p in self.soundboard.private.active_playbacks.drain(..) {
            p.handle.stop();
        }
        for h in self.soundboard.private.local_handles.drain(..) {
            h.stop();
        }
        if let Some(prev) = self.soundboard.private.active_preview.take() {
            prev.stop();
        }
        let cached_pcm = self
            .soundboard
            .private
            .pcm_cache
            .try_lock()
            .ok()
            .and_then(|mut c| c.get(&entry.id));
        if tx_gain > 0.0 {
            self.soundboard.injected = Some(handle.clone());
        }
        if mon_gain > 0.0 {
            self.soundboard.private.local_handles.push(handle.clone());
        }
        self.register_active_playback(ActiveLocalPlayback {
            sound_id: entry.id.clone(),
            name: entry.name.clone(),
            handle: handle.clone(),
            started_at: Instant::now(),
            duration_ms: sel_dur_ms,
            looping: false,
            is_tx: tx_gain > 0.0,
            is_loading: cached_pcm.is_none(),
            has_local_monitor: false,
            tx_submitted: false,
        });

        let play_selection = move |pcm: Arc<[f32]>, handle: Handle| -> (bool, bool) {
            if handle.is_stopped() || pcm.is_empty() {
                return (false, false);
            }
            let mut tx_started = false;
            if tx_gain > 0.0 {
                ctrl.send_soundboard_pcm(pcm.clone(), tx_spec, handle.clone());
                tx_started = true;
            }
            let mut mon_started = false;
            if mon_gain > 0.0 && !handle.is_stopped() {
                let rendered = dc_voice::render_trimmed_pcm(&pcm, &mon_spec);
                if !rendered.is_empty() {
                    let decoded = Arc::new(Decoded {
                        rate: audio_io::SOUNDBOARD_SAMPLE_RATE,
                        channels: 1,
                        samples: rendered,
                    });
                    let factor = crate::ui::soundboard::engine_factor(mon_gain, output_gain);
                    sound::play(decoded, factor, Output::Voice, &handle);
                    mon_started = true;
                }
            }
            (tx_started, mon_started)
        };

        if let Some(pcm) = cached_pcm {
            let (tx_started, mon_started) = play_selection(pcm, handle.clone());
            if tx_started || mon_started {
                if let Some(active) = self
                    .soundboard
                    .private
                    .active_playbacks
                    .iter_mut()
                    .find(|p| p.sound_id == entry.id)
                {
                    active.is_loading = false;
                    active.started_at = Instant::now();
                    active.tx_submitted = tx_started;
                    active.has_local_monitor = mon_started;
                }
                self.start_private_telemetry_pulse(cx);
            } else {
                handle.stop();
                self.soundboard
                    .private
                    .active_playbacks
                    .retain(|p| p.sound_id != entry.id);
            }
            cx.notify();
            return;
        }

        let cache = self.soundboard.private.pcm_cache.clone();
        let sound_id = entry.id.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { audio_io::decode_and_analyze_file(&path) })
                .await;
            let _ = this.update(cx, |root, cx| match res {
                Ok(analysis) => {
                    let pcm = analysis.pcm_48k_mono.clone();
                    if let Ok(mut c) = cache.lock() {
                        c.insert(sound_id.clone(), pcm.clone());
                    }
                    if handle.is_stopped() {
                        root.soundboard
                            .private
                            .active_playbacks
                            .retain(|p| p.sound_id != sound_id);
                        return;
                    }
                    let (tx_started, mon_started) = play_selection(pcm, handle.clone());
                    if tx_started || mon_started {
                        if let Some(active) = root
                            .soundboard
                            .private
                            .active_playbacks
                            .iter_mut()
                            .find(|p| p.sound_id == sound_id)
                        {
                            active.is_loading = false;
                            active.started_at = Instant::now();
                            active.tx_submitted = tx_started;
                            active.has_local_monitor = mon_started;
                            if active.duration_ms == 0 {
                                active.duration_ms = analysis.duration_ms;
                            }
                        }
                        root.start_private_telemetry_pulse(cx);
                    } else {
                        handle.stop();
                        root.soundboard
                            .private
                            .active_playbacks
                            .retain(|p| p.sound_id != sound_id);
                    }
                    cx.notify();
                }
                Err(err) => {
                    warn!(sound_id = %sound_id, "failed to decode sound for call test: {err}");
                    root.soundboard
                        .private
                        .active_playbacks
                        .retain(|p| p.sound_id != sound_id);
                    root.show_toast("Failed to decode audio".to_owned(), ToastIcon::Clock, cx);
                    cx.notify();
                }
            });
        })
        .detach();
        self.start_private_telemetry_pulse(cx);
        cx.notify();
    }

    fn import_private_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(dir) = store::private_soundboard_dir() else {
            return;
        };
        let category = (self.soundboard.private.selected_category != "All")
            .then(|| self.soundboard.private.selected_category.clone());
        let mut staging = crate::soundboard::contract::PrivateSoundLibrary {
            categories: self.soundboard.private.library.categories.clone(),
            ..Default::default()
        };
        let offset = self.soundboard.private.library.sounds.len();
        cx.spawn(async move |this, cx| {
            let (entries, imported_categories, failed, open_trimmer_id) = cx
                .background_executor()
                .spawn(async move {
                    let _permit = crate::hardware::acquire_bg_worker(2);
                    crate::hardware::lower_current_thread_priority();
                    let mut failed = 0usize;
                    let mut auto_trim_id: Option<String> = None;
                    for src in paths {
                        if !is_supported_audio_path(&src) {
                            continue;
                        }
                        let is_video = src
                            .extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(audio_io::is_video_extension);
                        if let Err(err) =
                            store::import_audio_file(&mut staging, &dir, &src, category.as_deref())
                        {
                            warn!(path = %src.display(), "failed to import private sound: {err}");
                            failed += 1;
                        } else if !src.extension().is_some_and(|ext| {
                            ext.eq_ignore_ascii_case("gcsound")
                                || ext.eq_ignore_ascii_case("gcpack")
                        }) {
                            let index = offset + staging.sounds.len() - 1;
                            if let Some(entry) = staging.sounds.last_mut() {
                                let palette = crate::soundboard::contract::ACCENT_PALETTE;
                                entry.accent_color = palette[index % palette.len()];
                                if is_video && auto_trim_id.is_none() {
                                    auto_trim_id = Some(entry.id.clone());
                                }
                            }
                        }
                    }
                    (staging.sounds, staging.categories, failed, auto_trim_id)
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                let imported = entries.len();
                let Some(dir) = store::private_soundboard_dir() else {
                    return;
                };
                for cat in imported_categories {
                    store::add_category(&mut root.soundboard.private.library, &cat);
                }
                for entry in entries {
                    root.soundboard.private.library.sounds.push(entry.clone());
                    if (entry.waveform_peaks.is_empty() || entry.duration_ms == 0)
                        && let Some(dest) = store::resolve_sound_path(&dir, &entry)
                    {
                        let updates = root.updates.clone();
                        audio_io::spawn_background_analysis(
                            entry.id,
                            dest,
                            root.soundboard.private.pcm_cache.clone(),
                            move |sound_id, res| {
                                let mapped =
                                    res.map(|a| (a.duration_ms, a.waveform_peaks, a.norm_gain));
                                let _ = updates.send(Update::PrivateSoundAnalyzed {
                                    sound_id,
                                    result: mapped,
                                });
                            },
                        );
                    }
                }
                if imported > 0 {
                    root.save_private_library();
                    root.sync_private_hotkeys();
                }
                if let Some(trim_id) = open_trimmer_id
                    && let Some(entry) = root.soundboard.private.library.find(&trim_id).cloned()
                {
                    let name_editor = cx.new(|cx| {
                        let mut ed = Editor::search(crate::ui::editor_style(), cx);
                        ed.set_keeps_text(true);
                        ed.set_text(&entry.name);
                        ed
                    });
                    let category_editor = cx.new(|cx| {
                        let mut ed = Editor::search(crate::ui::editor_style(), cx);
                        ed.set_keeps_text(true);
                        ed.set_placeholder("Category".to_owned());
                        ed.set_text(&entry.category);
                        ed
                    });
                    root.soundboard.private.trimmer = Some(TrimmerState::from_entry(
                        &entry,
                        name_editor,
                        category_editor,
                    ));
                }
                let message = match (imported, failed) {
                    (0, _) => {
                        "No sounds added. Choose audio, video clip, or .gcsound/.gcpack.".to_owned()
                    }
                    (1, 0) => "Added 1 sound to My Sounds".to_owned(),
                    (_, 0) => format!("Added {imported} sounds to My Sounds"),
                    _ => format!("Added {imported} · Failed {failed}"),
                };
                root.show_toast(message, ToastIcon::Bookmark, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn open_private_import_dialog(&mut self, cx: &mut Context<Self>) {
        let rx = crate::ui::native_dialog::open_paths(
            PathPromptOptions {
                files: true,
                directories: false,
                multiple: true,
                prompt: Some("Add Sounds to Private Soundboard".into()),
            },
            AUDIO_FILE_FILTERS,
            cx,
        );
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && !paths.is_empty()
            {
                let _ = this.update(cx, |root, cx| {
                    root.import_private_files(paths, cx);
                });
            }
        })
        .detach();
    }

    fn export_private_sound(&mut self, sound_id: &str, cx: &mut Context<Self>) {
        let Some(entry) = self.soundboard.private.library.find(sound_id).cloned() else {
            return;
        };
        let Some(dir) = store::private_soundboard_dir() else {
            return;
        };
        let Some(src_path) = store::resolve_sound_path(&dir, &entry) else {
            return;
        };
        let ext = src_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("ogg")
            .to_owned();
        let suggested = format!("{}.gcsound", sanitize_export_stem(&entry.name));
        let start_dir = crate::storage::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let filters = vec![
            ("Gravecord Sound Bundle".to_owned(), "*.gcsound".to_owned()),
            (format!("Audio File (.{ext})"), format!("*.{ext}")),
            ("All files".to_owned(), "*.*".to_owned()),
        ];
        let rx =
            crate::ui::native_dialog::save_path_with(&start_dir, Some(&suggested), filters, cx);
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(dest))) = rx.await {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let bytes = std::fs::read(&src_path)
                            .map_err(|e| format!("Could not read audio file: {e}"))?;
                        let is_bundle = dest
                            .extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("gcsound"));
                        if is_bundle {
                            let bundle = share::export_gcsound_bundle(&entry, &bytes)?;
                            std::fs::write(&dest, bundle)
                                .map_err(|e| format!("Could not write bundle: {e}"))?;
                        } else {
                            std::fs::write(&dest, bytes)
                                .map_err(|e| format!("Could not write file: {e}"))?;
                        }
                        Ok::<(), String>(())
                    })
                    .await;
                let _ = this.update(cx, |root, cx| match res {
                    Ok(()) => root.show_toast("Sound exported".to_owned(), ToastIcon::Bookmark, cx),
                    Err(err) => root.show_toast(err, ToastIcon::Clock, cx),
                });
            }
        })
        .detach();
    }

    fn start_share_upload(&mut self, sound_id: &str, channel_id: u64, cx: &mut Context<Self>) {
        let Some(entry) = self.soundboard.private.library.find(sound_id).cloned() else {
            return;
        };
        let Some(dir) = store::private_soundboard_dir() else {
            return;
        };
        let Some(src_path) = store::resolve_sound_path(&dir, &entry) else {
            return;
        };
        self.soundboard.private.share_picker_status = SharePickerStatus::Uploading;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let prep = cx
                .background_executor()
                .spawn(async move { share::prepare_share_upload(&entry, &src_path) })
                .await;
            let _ = this.update(cx, |root, cx| match prep {
                Ok((code, upload_path, upload_filename, is_temp)) => {
                    let key = format!("private-sound-share:{channel_id}:{}", uuid::Uuid::new_v4());
                    let _ = root.requests.send(Request::PublishPrivateSound {
                        key,
                        channel: channel_id,
                        content: code,
                        file: Upload {
                            path: upload_path,
                            name: upload_filename,
                            description: Some("Gravecord shared sound".to_owned()),
                            is_clip: false,
                            clip: None,
                        },
                        cleanup_temp: is_temp,
                    });
                }
                Err(err) => {
                    root.soundboard.private.share_picker_status = SharePickerStatus::Error(err);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(in crate::ui) fn handle_private_sound_publish_result(
        &mut self,
        body: &Value,
        cx: &mut Context<Self>,
    ) {
        if body["ok"].as_bool() == Some(true) {
            self.soundboard.private.share_picker_status = SharePickerStatus::Sent;
            self.show_toast("Sound shared!".to_owned(), ToastIcon::Bookmark, cx);
        } else {
            let err = body["error"]
                .as_str()
                .unwrap_or("Failed to share sound.")
                .to_owned();
            self.soundboard.private.share_picker_status = SharePickerStatus::Error(err.clone());
            self.show_toast(err, ToastIcon::Clock, cx);
        }
        cx.notify();
    }

    pub(in crate::ui) fn handle_private_hotkey_event(
        &mut self,
        event: PrivateHotkeyEvent,
        cx: &mut Context<Self>,
    ) {
        if !crate::plugin_on!("ExternalSoundboard")
            || !self.soundboard.private.library.global_hotkeys_enabled
        {
            return;
        }
        match event {
            PrivateHotkeyEvent::PlaySound(id) => self.play_private_sound_in_call(&id, cx),
            PrivateHotkeyEvent::StopAll => self.stop_external_soundboard(cx),
        }
    }

    pub(in crate::ui) fn handle_private_sound_analyzed(
        &mut self,
        sound_id: String,
        result: Result<(u32, Vec<u8>, f32), String>,
        cx: &mut Context<Self>,
    ) {
        let Ok((duration_ms, peaks, norm_gain)) = result else {
            return;
        };
        if let Some(entry) = self.soundboard.private.library.find_mut(&sound_id) {
            entry.duration_ms = duration_ms;
            entry.waveform_peaks = peaks.clone();
            entry.norm_gain = norm_gain;
            entry.sanitized();
            self.save_private_library();
        }
        if let Some(trimmer) = self.soundboard.private.trimmer.as_mut()
            && trimmer.id == sound_id
        {
            trimmer.duration_ms = duration_ms;
            trimmer.waveform_peaks = peaks;
        }
        cx.notify();
    }

    pub(in crate::ui) fn handle_private_sound_share_fetched(
        &mut self,
        message_id: u64,
        for_save: bool,
        allow_duplicate: bool,
        author_name: String,
        payload: crate::soundboard::contract::SoundSharePayload,
        result: Result<(Vec<u8>, &'static str), String>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok((bytes, ext)) => {
                if for_save {
                    if !allow_duplicate
                        && let Some(existing) = share::find_duplicate_in_library(
                            &self.soundboard.private.library,
                            &payload,
                        )
                    {
                        self.soundboard
                            .private
                            .share_card_status
                            .insert(message_id, ShareCardStatus::Saved(existing.id.clone()));
                        cx.notify();
                        return;
                    }
                    let Some(dir) = store::private_soundboard_dir() else {
                        self.soundboard.private.share_card_status.insert(
                            message_id,
                            ShareCardStatus::Error("Storage folder unavailable.".to_owned()),
                        );
                        cx.notify();
                        return;
                    };
                    let template = share::payload_to_entry(&payload, Some(author_name));
                    match store::import_audio_bytes(
                        &mut self.soundboard.private.library,
                        &dir,
                        &bytes,
                        ext,
                        template,
                    ) {
                        Ok(entry) => {
                            let new_id = entry.id.clone();
                            self.save_private_library();
                            if let Some(dest) = store::resolve_sound_path(&dir, &entry) {
                                let updates = self.updates.clone();
                                audio_io::spawn_background_analysis(
                                    entry.id,
                                    dest,
                                    self.soundboard.private.pcm_cache.clone(),
                                    move |sound_id, res| {
                                        let mapped = res.map(|a| {
                                            (a.duration_ms, a.waveform_peaks, a.norm_gain)
                                        });
                                        let _ = updates.send(Update::PrivateSoundAnalyzed {
                                            sound_id,
                                            result: mapped,
                                        });
                                    },
                                );
                            }
                            self.soundboard
                                .private
                                .share_card_status
                                .insert(message_id, ShareCardStatus::Saved(new_id));
                            self.show_toast(
                                "Added to My Soundboard!".to_owned(),
                                ToastIcon::Bookmark,
                                cx,
                            );
                        }
                        Err(err) => {
                            self.soundboard
                                .private
                                .share_card_status
                                .insert(message_id, ShareCardStatus::Error(err));
                        }
                    }
                } else {
                    // Local ear-only preview!
                    let mon_vol = self
                        .soundboard
                        .private
                        .library
                        .monitor_volume
                        .clamp(0.1, 1.0);
                    let spec = dc_voice::SoundboardPlaySpec {
                        sound_id: format!("share-preview:{message_id}"),
                        name: payload.name.clone(),
                        trim_start_ms: payload.trim_start_ms,
                        trim_end_ms: payload.trim_end_ms,
                        fade_in_ms: payload.fade_in_ms,
                        fade_out_ms: payload.fade_out_ms,
                        gain: (payload.gain
                            * if payload.auto_normalize {
                                payload.norm_gain
                            } else {
                                1.0
                            })
                        .clamp(0.0, 2.0),
                        loop_enabled: false,
                        mix_mode: dc_voice::SoundboardMixMode::Replace,
                    };
                    match dc_voice::decode_audio_to_48k_mono(&bytes, Some(ext)) {
                        Ok(pcm) => {
                            let handle =
                                dc_voice::play_local_preview(Arc::from(pcm), spec, mon_vol);
                            self.soundboard.private.active_preview = Some(handle);
                            self.soundboard.private.share_preview_msg_id = Some(message_id);
                            self.soundboard
                                .private
                                .share_card_status
                                .insert(message_id, ShareCardStatus::Ready);
                            self.start_private_telemetry_pulse(cx);
                        }
                        Err(err) => {
                            self.soundboard
                                .private
                                .share_card_status
                                .insert(message_id, ShareCardStatus::Error(err.to_owned()));
                        }
                    }
                }
            }
            Err(err) => {
                self.soundboard
                    .private
                    .share_card_status
                    .insert(message_id, ShareCardStatus::Error(err));
            }
        }
        cx.notify();
    }

    pub(in crate::ui) fn dispatch_soundboard_action(
        &mut self,
        action: SoundboardUiAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            SoundboardUiAction::PlayInCall(id) => self.play_private_sound_in_call(&id, cx),
            SoundboardUiAction::PreviewLocal(id) => {
                if let Some(entry) = self.soundboard.private.library.find(&id).cloned() {
                    self.preview_private_sound_spec(
                        &id,
                        entry.trim_start_ms,
                        entry.trim_end_ms,
                        entry.fade_in_ms,
                        entry.fade_out_ms,
                        entry.gain,
                        entry.auto_normalize,
                        cx,
                    );
                }
            }
            SoundboardUiAction::PreviewSelection {
                id,
                trim_start_ms,
                trim_end_ms,
                fade_in_ms,
                fade_out_ms,
                gain,
                auto_normalize,
            } => {
                self.preview_private_sound_spec(
                    &id,
                    trim_start_ms,
                    trim_end_ms,
                    fade_in_ms,
                    fade_out_ms,
                    gain,
                    auto_normalize,
                    cx,
                );
            }
            SoundboardUiAction::TestInCallSelection {
                id,
                trim_start_ms,
                trim_end_ms,
                fade_in_ms,
                fade_out_ms,
                gain,
                auto_normalize,
            } => {
                self.test_in_call_selection(
                    &id,
                    trim_start_ms,
                    trim_end_ms,
                    fade_in_ms,
                    fade_out_ms,
                    gain,
                    auto_normalize,
                    cx,
                );
            }
            SoundboardUiAction::StopPreview => {
                if let Some(prev) = self.soundboard.private.active_preview.take() {
                    prev.stop();
                }
                self.stop_external_soundboard(cx);
            }
            SoundboardUiAction::BeginDrag { target, ratio } => {
                self.soundboard.private.active_drag = Some(target);
                self.apply_drag_ratio(target, ratio);
                if let Some(trimmer) = self.soundboard.private.trimmer.as_mut() {
                    trimmer.dragging_handle = match target {
                        SoundboardDragTarget::TrimmerStart => {
                            Some(trimmer_modal::TrimHandle::Start)
                        }
                        SoundboardDragTarget::TrimmerEnd => Some(trimmer_modal::TrimHandle::End),
                        _ => None,
                    };
                }
                cx.notify();
            }
            SoundboardUiAction::StopSound(id) => self.stop_single_sound(&id, cx),
            SoundboardUiAction::StopAll => self.stop_external_soundboard(cx),
            SoundboardUiAction::OnlineSetCategory(category) => {
                if !self.soundboard.private.online.query.is_empty() {
                    let state = &mut self.soundboard.private.online;
                    state.query.clear();
                    state.search_gen = state.search_gen.wrapping_add(1);
                    if let Some((ed, _)) = &state.search {
                        ed.update(cx, |e, cx| {
                            e.set_text("");
                            cx.notify();
                        });
                    }
                }
                self.soundboard.private.online.category = category;
                self.reset_online_scroll();
                self.fetch_online_page(1, false, cx);
            }
            SoundboardUiAction::OnlineLoadMore => {
                if !self.soundboard.private.online.loading
                    && !self.soundboard.private.online.loading_more
                    && self.soundboard.private.online.has_more
                {
                    let next_page = self.soundboard.private.online.page.saturating_add(1);
                    self.fetch_online_page(next_page, true, cx);
                }
            }
            SoundboardUiAction::OnlineRetry => {
                self.reset_online_scroll();
                self.fetch_online_page(1, false, cx);
            }
            SoundboardUiAction::OnlinePlayInCall(item) => {
                self.play_online_sound(item, false, cx);
            }
            SoundboardUiAction::OnlinePreviewLocal(item) => {
                self.play_online_sound(item, true, cx);
            }
            SoundboardUiAction::OnlineSaveToLibrary(item) => {
                self.save_online_sound(item, cx);
            }
            SoundboardUiAction::OpenEditor(id) => {
                if let Some(entry) = self.soundboard.private.library.find(&id).cloned() {
                    let name_editor = cx.new(|cx| {
                        let mut ed = Editor::search(crate::ui::editor_style(), cx);
                        ed.set_keeps_text(true);
                        ed.set_text(&entry.name);
                        ed
                    });
                    let category_editor = cx.new(|cx| {
                        let mut ed = Editor::search(crate::ui::editor_style(), cx);
                        ed.set_keeps_text(true);
                        ed.set_placeholder("Category".to_owned());
                        ed.set_text(&entry.category);
                        ed
                    });
                    window.focus(&gpui::Focusable::focus_handle(name_editor.read(cx), cx), cx);
                    self.soundboard.private.trimmer = Some(TrimmerState::from_entry(
                        &entry,
                        name_editor,
                        category_editor,
                    ));
                    if (entry.waveform_peaks.is_empty() || entry.duration_ms == 0)
                        && let Some(dir) = store::private_soundboard_dir()
                        && let Some(path) = store::resolve_sound_path(&dir, &entry)
                    {
                        let updates = self.updates.clone();
                        audio_io::spawn_background_analysis(
                            entry.id,
                            path,
                            self.soundboard.private.pcm_cache.clone(),
                            move |sound_id, res| {
                                let mapped =
                                    res.map(|a| (a.duration_ms, a.waveform_peaks, a.norm_gain));
                                let _ = updates.send(Update::PrivateSoundAnalyzed {
                                    sound_id,
                                    result: mapped,
                                });
                            },
                        );
                    }
                    cx.notify();
                }
            }
            SoundboardUiAction::CloseEditor => {
                self.soundboard.private.trimmer = None;
                cx.notify();
            }
            SoundboardUiAction::ShareToCurrentChat(id) => {
                if let Some(channel_id) = self.channel {
                    self.start_share_upload(&id, channel_id, cx);
                } else {
                    self.dispatch_soundboard_action(
                        SoundboardUiAction::OpenSharePicker(id),
                        window,
                        cx,
                    );
                }
            }
            SoundboardUiAction::OpenSharePicker(id) => {
                let search = cx.new(|cx| {
                    let mut ed = Editor::search(crate::ui::editor_style(), cx);
                    ed.set_keeps_text(true);
                    ed.set_placeholder("Search DMs, friends, or channels…".to_owned());
                    ed
                });
                let sub = cx.subscribe(&search, |this, _, event: &EditorEvent, cx| {
                    if matches!(event, EditorEvent::Cancel) {
                        this.soundboard.private.share_picker_sound_id = None;
                    }
                    cx.notify();
                });
                window.focus(&gpui::Focusable::focus_handle(search.read(cx), cx), cx);
                self.soundboard.private.share_picker_sound_id = Some(id);
                self.soundboard.private.share_picker_search = Some((search, sub));
                self.soundboard.private.share_picker_status = SharePickerStatus::Idle;
                cx.notify();
            }
            SoundboardUiAction::ShareToChannel {
                sound_id,
                channel_id,
            } => {
                self.start_share_upload(&sound_id, channel_id, cx);
            }
            SoundboardUiAction::CloseSharePicker => {
                self.soundboard.private.share_picker_sound_id = None;
                self.soundboard.private.share_picker_status = SharePickerStatus::Idle;
                cx.notify();
            }
            SoundboardUiAction::ToggleFavorite(id) => {
                if store::toggle_favorite(&mut self.soundboard.private.library, &id).is_some() {
                    self.save_private_library();
                    cx.notify();
                }
            }
            SoundboardUiAction::ImportFiles(paths) => self.import_private_files(paths, cx),
            SoundboardUiAction::CleanOrphans => {
                let Some(dir) = store::private_soundboard_dir() else {
                    return;
                };
                if crate::storage::settings_writes_blocked()
                    || self.soundboard.private.library.sounds.is_empty()
                {
                    self.show_toast(
                        "Library unavailable or empty. No files moved.",
                        ToastIcon::Bookmark,
                        cx,
                    );
                    return;
                }
                let library = self.soundboard.private.library.clone();
                cx.spawn(async move |this, cx| {
                    let count = cx
                        .background_executor()
                        .spawn(async move { store::archive_orphans(&library, &dir) })
                        .await;
                    let _ = this.update(cx, |root, cx| {
                        root.show_toast(
                            format!("Moved {count} unused files to recovery"),
                            ToastIcon::Bookmark,
                            cx,
                        );
                    });
                })
                .detach();
            }
            SoundboardUiAction::OpenImportDialog => self.open_private_import_dialog(cx),
            SoundboardUiAction::Delete(id) => {
                if let Some(dir) = store::private_soundboard_dir() {
                    store::delete_sound(&mut self.soundboard.private.library, &dir, &id);
                }
                if let Ok(mut c) = self.soundboard.private.pcm_cache.lock() {
                    c.remove(&id);
                }
                if self
                    .soundboard
                    .private
                    .trimmer
                    .as_ref()
                    .is_some_and(|t| t.id == id)
                {
                    self.soundboard.private.trimmer = None;
                }
                self.save_private_library();
                self.sync_private_hotkeys();
                cx.notify();
            }
            SoundboardUiAction::Duplicate(id) => {
                if let Some(dir) = store::private_soundboard_dir()
                    && store::duplicate_sound(&mut self.soundboard.private.library, &dir, &id)
                        .is_ok()
                {
                    self.save_private_library();
                    cx.notify();
                }
            }
            SoundboardUiAction::MoveCategory { id, category } => {
                if store::move_category(&mut self.soundboard.private.library, &id, &category) {
                    self.save_private_library();
                    cx.notify();
                }
            }
            SoundboardUiAction::SelectCategory(category) => {
                self.soundboard.private.selected_category = category;
                self.soundboard
                    .private
                    .private_scroll
                    .set_offset(gpui::point(px(0.), px(0.)));
                cx.notify();
            }
            SoundboardUiAction::StartAddCategory => {
                self.soundboard.private.renaming_category = None;
                self.soundboard.private.rename_category_editor = None;
                let ed = cx.new(|cx| {
                    let mut ed = Editor::search(crate::ui::editor_style(), cx);
                    ed.set_keeps_text(true);
                    ed.set_placeholder("Category".to_owned());
                    ed
                });
                let sub = cx.subscribe(&ed, |this, ed, event: &EditorEvent, cx| match event {
                    EditorEvent::Submit(_) => {
                        let name = ed.read(cx).text().trim().to_owned();
                        if !name.is_empty()
                            && let Some(added) =
                                store::add_category(&mut this.soundboard.private.library, &name)
                        {
                            this.soundboard.private.selected_category = added;
                            this.save_private_library();
                        }
                        this.soundboard.private.adding_category = false;
                        this.soundboard.private.new_category_editor = None;
                        this.soundboard.private.new_category_sub = None;
                        cx.notify();
                    }
                    EditorEvent::Cancel => {
                        this.soundboard.private.adding_category = false;
                        this.soundboard.private.new_category_editor = None;
                        this.soundboard.private.new_category_sub = None;
                        cx.notify();
                    }
                    EditorEvent::Edited => {}
                });
                window.focus(&gpui::Focusable::focus_handle(ed.read(cx), cx), cx);
                self.soundboard.private.new_category_editor = Some(ed);
                self.soundboard.private.new_category_sub = Some(sub);
                self.soundboard.private.adding_category = true;
                cx.notify();
            }
            SoundboardUiAction::AddCategory(name) => {
                if let Some(added) =
                    store::add_category(&mut self.soundboard.private.library, &name)
                {
                    self.soundboard.private.selected_category = added;
                    self.save_private_library();
                }
                self.soundboard.private.adding_category = false;
                self.soundboard.private.new_category_editor = None;
                self.soundboard.private.new_category_sub = None;
                cx.notify();
            }
            SoundboardUiAction::CancelAddCategory => {
                self.soundboard.private.adding_category = false;
                self.soundboard.private.new_category_editor = None;
                self.soundboard.private.new_category_sub = None;
                cx.notify();
            }
            SoundboardUiAction::DeleteCategory(name) => {
                if store::delete_category(&mut self.soundboard.private.library, &name) {
                    if self
                        .soundboard
                        .private
                        .selected_category
                        .eq_ignore_ascii_case(&name)
                    {
                        self.soundboard.private.selected_category = "All".to_owned();
                    }
                    if self
                        .soundboard
                        .private
                        .renaming_category
                        .as_deref()
                        .is_some_and(|r| r.eq_ignore_ascii_case(&name))
                    {
                        self.soundboard.private.renaming_category = None;
                        self.soundboard.private.rename_category_editor = None;
                    }
                    self.save_private_library();
                    self.show_toast(
                        "Category removed (sounds kept in Memes)".to_owned(),
                        ToastIcon::Bookmark,
                        cx,
                    );
                    cx.notify();
                }
            }
            SoundboardUiAction::StartRenameCategory(old_name) => {
                if crate::soundboard::contract::is_builtin_category(&old_name) {
                    return;
                }
                self.soundboard.private.adding_category = false;
                self.soundboard.private.new_category_editor = None;
                self.soundboard.private.new_category_sub = None;
                let initial = old_name.clone();
                let ed = cx.new(|cx| {
                    let mut ed = Editor::search(crate::ui::editor_style(), cx);
                    ed.set_keeps_text(true);
                    ed.set_placeholder("Rename category".to_owned());
                    ed.set_text(&initial);
                    ed
                });
                let old_for_sub = old_name.clone();
                let sub = cx.subscribe(&ed, move |this, ed, event: &EditorEvent, cx| {
                    match event {
                        EditorEvent::Submit(_) => {
                            let new_name = ed.read(cx).text().trim().to_owned();
                            if let Some(renamed) = store::rename_category(
                                &mut this.soundboard.private.library,
                                &old_for_sub,
                                &new_name,
                            ) {
                                if this
                                    .soundboard
                                    .private
                                    .selected_category
                                    .eq_ignore_ascii_case(&old_for_sub)
                                {
                                    this.soundboard.private.selected_category = renamed;
                                }
                                this.save_private_library();
                            }
                            this.soundboard.private.renaming_category = None;
                            this.soundboard.private.rename_category_editor = None;
                            cx.notify();
                        }
                        EditorEvent::Cancel => {
                            this.soundboard.private.renaming_category = None;
                            this.soundboard.private.rename_category_editor = None;
                            cx.notify();
                        }
                        EditorEvent::Edited => {}
                    }
                });
                window.focus(&gpui::Focusable::focus_handle(ed.read(cx), cx), cx);
                self.soundboard.private.renaming_category = Some(old_name);
                self.soundboard.private.rename_category_editor = Some((ed, sub));
                cx.notify();
            }
            SoundboardUiAction::RenameCategory { old_name, new_name } => {
                if let Some(renamed) = store::rename_category(
                    &mut self.soundboard.private.library,
                    &old_name,
                    &new_name,
                ) {
                    if self
                        .soundboard
                        .private
                        .selected_category
                        .eq_ignore_ascii_case(&old_name)
                    {
                        self.soundboard.private.selected_category = renamed;
                    }
                    self.save_private_library();
                }
                self.soundboard.private.renaming_category = None;
                self.soundboard.private.rename_category_editor = None;
                cx.notify();
            }
            SoundboardUiAction::CancelRenameCategory => {
                self.soundboard.private.renaming_category = None;
                self.soundboard.private.rename_category_editor = None;
                cx.notify();
            }
            SoundboardUiAction::ToggleCallSoundsExpanded => {
                self.soundboard.private.call_sounds_expanded =
                    !self.soundboard.private.call_sounds_expanded;
                cx.notify();
            }
            SoundboardUiAction::ToggleOnlineCallSoundsExpanded => {
                self.soundboard.private.online_call_sounds_expanded =
                    !self.soundboard.private.online_call_sounds_expanded;
                cx.notify();
            }
            SoundboardUiAction::ToggleFriendSoundsExpanded => {
                self.soundboard.private.friend_sounds_expanded =
                    !self.soundboard.private.friend_sounds_expanded;
                cx.notify();
            }
            SoundboardUiAction::OpenFriendSoundPicker {
                user_id,
                display_name,
            } => {
                self.soundboard.private.friend_sound_picker = Some(FriendSoundPickerState {
                    user_id,
                    display_name,
                    active_slot: CallEventSlotKind::Join,
                });
                cx.notify();
            }
            SoundboardUiAction::PreviewFriendCallEvent { user_id, slot } => {
                self.preview_friend_call_event(user_id, slot, cx);
            }
            SoundboardUiAction::ClearFriendCallEvent { user_id, slot } => {
                match slot {
                    Some(kind) => self
                        .soundboard
                        .private
                        .library
                        .call_event_sounds
                        .clear_friend_slot(user_id, kind),
                    None => self
                        .soundboard
                        .private
                        .library
                        .call_event_sounds
                        .clear_friend(user_id),
                }
                self.save_private_library();
                if let Some(ce_dir) = store::call_events_dir() {
                    let lib = self.soundboard.private.library.clone();
                    cx.background_executor()
                        .spawn(async move {
                            let _ = store::prune_orphan_call_event_files(&ce_dir, &lib);
                        })
                        .detach();
                }
                cx.notify();
            }
            SoundboardUiAction::ImportPackDialog => {
                self.open_import_pack_dialog(cx);
            }
            SoundboardUiAction::ExportFile(id) => self.export_private_sound(&id, cx),
            SoundboardUiAction::SaveEdit(draft) => {
                if store::apply_edit(&mut self.soundboard.private.library, &draft).is_some() {
                    if !draft.category.trim().is_empty() {
                        store::add_category(&mut self.soundboard.private.library, &draft.category);
                    }
                    if let Ok(mut c) = self.soundboard.private.pcm_cache.lock() {
                        c.remove(&draft.id);
                    }
                    self.save_private_library();
                    self.sync_private_hotkeys();
                    self.show_toast("Sound saved!".to_owned(), ToastIcon::Bookmark, cx);
                }
                self.soundboard.private.trimmer = None;
                cx.notify();
            }
            SoundboardUiAction::SetMixMode(mode) => {
                self.soundboard.private.library.mix_mode = mode;
                self.save_private_library();
                cx.notify();
            }
            SoundboardUiAction::SetGlobalHotkeysEnabled(enabled) => {
                self.soundboard.private.library.global_hotkeys_enabled = enabled;
                self.save_private_library();
                self.sync_private_hotkeys();
                cx.notify();
            }
            SoundboardUiAction::SetTxVolume(vol) => {
                let v = vol.clamp(0.0, 1.0);
                self.soundboard.private.library.tx_volume = v;
                self.soundboard.external_volumes.tx_volume = v;
                self.save_private_library();
                self.save_external_volumes();
                cx.notify();
            }
            SoundboardUiAction::SetMonitorVolume(vol) => {
                let v = vol.clamp(0.0, 1.0);
                self.soundboard.private.library.monitor_volume = v;
                self.soundboard.private.library.monitor_muted = false;
                self.soundboard.external_volumes.monitor_volume = v;
                self.save_private_library();
                self.save_external_volumes();
                cx.notify();
            }
            SoundboardUiAction::ToggleMonitorMute => {
                let muted = !self.soundboard.private.library.monitor_muted;
                self.soundboard.private.library.monitor_muted = muted;
                self.soundboard.external_volumes.monitor_volume = if muted {
                    0.0
                } else {
                    self.soundboard
                        .private
                        .library
                        .monitor_volume
                        .clamp(0.0, 1.0)
                };
                self.save_private_library();
                self.save_external_volumes();
                cx.notify();
            }
            SoundboardUiAction::SelectTab(tab) => {
                let online = &mut self.soundboard.private.online;
                if tab != SoundboardPopoutTab::Online && (online.loading || online.loading_more) {
                    online.cancel.take();
                    online.search_gen = online.search_gen.wrapping_add(1);
                    online.initial_loaded = !online.loading;
                    online.loading = false;
                    online.loading_more = false;
                }
                self.soundboard.private.active_tab = tab;
                self.soundboard.private.library.last_tab = tab;
                self.save_private_library();
                match tab {
                    SoundboardPopoutTab::Online => {
                        self.reset_online_scroll();
                        self.ensure_online_search(cx);
                        self.ensure_online_initial_load(cx);
                    }
                    SoundboardPopoutTab::MySounds | SoundboardPopoutTab::Favorites => {
                        self.reset_private_scroll();
                        self.backfill_missing_sound_metadata();
                    }
                    SoundboardPopoutTab::ServerSounds => {
                        if let Some(picker) = self.soundboard.picker.as_ref() {
                            picker.scroll.set_offset(gpui::point(px(0.), px(0.)));
                        }
                    }
                }
                cx.notify();
            }
            SoundboardUiAction::ClearPrivateSearch => {
                if let Some((ed, _)) = self.soundboard.private.private_search.as_ref() {
                    ed.update(cx, |e, cx| {
                        e.set_text("");
                        cx.notify();
                    });
                }
                self.soundboard
                    .private
                    .private_scroll
                    .set_offset(gpui::point(px(0.), px(0.)));
                cx.notify();
            }
            SoundboardUiAction::OnlineClearSearch => {
                if let Some((ed, _)) = self.soundboard.private.online.search.as_ref() {
                    ed.update(cx, |e, cx| {
                        e.set_text("");
                        cx.notify();
                    });
                }
                self.soundboard.private.online.query.clear();
                self.soundboard.private.online.search_gen =
                    self.soundboard.private.online.search_gen.wrapping_add(1);
                self.reset_online_scroll();
                self.fetch_online_page(1, false, cx);
            }
            SoundboardUiAction::OpenContextMenu { id, position } => {
                self.context.private_sound_id = Some(id);
                self.open_context_menu(
                    crate::ui::context_menu::Target::PrivateSound,
                    gpui::point(px(position.0), px(position.1)),
                    cx,
                );
            }
            SoundboardUiAction::SetCallEventFromOnline { slot, item } => {
                self.assign_call_event_from_online(slot, item, cx);
            }
            SoundboardUiAction::SetCallEventFromPrivate { slot, sound_id } => {
                self.assign_call_event_from_private(slot, &sound_id, cx);
            }
            SoundboardUiAction::ToggleCallEvent { slot } => {
                self.toggle_call_event(slot, cx);
            }
            SoundboardUiAction::PreviewCallEvent { slot } => {
                self.preview_call_event(slot, cx);
            }
            SoundboardUiAction::ClearCallEvent { slot } => {
                self.clear_call_event(slot, cx);
            }
            SoundboardUiAction::ToggleMicRecord => {
                self.toggle_soundboard_mic_record(window, cx);
            }
            SoundboardUiAction::ShareCategoryPack(category) => {
                self.share_category_pack(&category, cx);
            }
            SoundboardUiAction::ExportCategoryPack(category) => {
                self.export_category_pack(&category, cx);
            }
            SoundboardUiAction::ToggleDuckFriends => {
                let mut snap = dc_voice::prefs().ducking.snapshot();
                snap.duck_friends_enabled = !snap.duck_friends_enabled;
                crate::soundboard::device_profiles::save_and_apply_ducking(snap);
                self.show_toast(
                    if snap.duck_friends_enabled {
                        "Auto-duck friends on soundboard: ON"
                    } else {
                        "Auto-duck friends on soundboard: OFF"
                    },
                    ToastIcon::Bookmark,
                    cx,
                );
                cx.notify();
            }
            SoundboardUiAction::ToggleDuckSbOnMic => {
                let mut snap = dc_voice::prefs().ducking.snapshot();
                snap.duck_sb_on_mic_enabled = !snap.duck_sb_on_mic_enabled;
                crate::soundboard::device_profiles::save_and_apply_ducking(snap);
                self.show_toast(
                    if snap.duck_sb_on_mic_enabled {
                        "Auto-duck soundboard on mic: ON"
                    } else {
                        "Auto-duck soundboard on mic: OFF"
                    },
                    ToastIcon::Bookmark,
                    cx,
                );
                cx.notify();
            }
        }
    }

    fn toggle_soundboard_mic_record(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(recorder) = self.soundboard.private.mic_recorder.take() {
            match recorder.stop() {
                Ok(recording) => {
                    if recording.too_short() {
                        self.show_toast("Recording too short (< 0.5s)", ToastIcon::Bookmark, cx);
                        cx.notify();
                        return;
                    }
                    let Some(dir) = store::private_soundboard_dir() else {
                        return;
                    };
                    let category = (self.soundboard.private.selected_category != "All")
                        .then(|| self.soundboard.private.selected_category.clone());
                    let mut staging = crate::soundboard::contract::PrivateSoundLibrary {
                        categories: self.soundboard.private.library.categories.clone(),
                        sounds: Vec::new(),
                        ..Default::default()
                    };
                    let bytes = recording.file;
                    cx.spawn(async move |this, cx| {
                        let res = cx
                            .background_executor()
                            .spawn(async move {
                                let _permit = crate::hardware::acquire_bg_worker(2);
                                crate::hardware::lower_current_thread_priority();
                                store::import_recorded_clip(
                                    &mut staging,
                                    &dir,
                                    &bytes,
                                    category.as_deref(),
                                    None,
                                )
                            })
                            .await;
                        let _ = this.update(cx, |root, cx| {
                            match res {
                                Ok(entry) => {
                                    let name_editor = cx.new(|cx| {
                                        let mut ed = Editor::search(crate::ui::editor_style(), cx);
                                        ed.set_keeps_text(true);
                                        ed.set_text(&entry.name);
                                        ed
                                    });
                                    let category_editor = cx.new(|cx| {
                                        let mut ed = Editor::search(crate::ui::editor_style(), cx);
                                        ed.set_keeps_text(true);
                                        ed.set_placeholder("Category".to_owned());
                                        ed.set_text(&entry.category);
                                        ed
                                    });
                                    root.soundboard.private.library.sounds.push(entry.clone());
                                    root.save_private_library();
                                    root.sync_private_hotkeys();
                                    root.soundboard.private.trimmer =
                                        Some(TrimmerState::from_entry(
                                            &entry,
                                            name_editor,
                                            category_editor,
                                        ));
                                    root.show_toast(
                                        "Recorded clip ready in Trimmer",
                                        ToastIcon::Bookmark,
                                        cx,
                                    );
                                }
                                Err(err) => {
                                    root.show_toast(
                                        format!("Could not save recording: {err}"),
                                        ToastIcon::Bookmark,
                                        cx,
                                    );
                                }
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                }
                Err(err) => {
                    self.show_toast(format!("Recording failed: {err}"), ToastIcon::Bookmark, cx);
                }
            }
            cx.notify();
            return;
        }
        let _ = window;
        match dc_voice::voice_recorder::Recorder::start_microphone() {
            Ok(recorder) => {
                self.soundboard.private.mic_recorder = Some(recorder);
                self.show_toast(
                    "Recording mic… click the red dot again to open Trimmer",
                    ToastIcon::Bookmark,
                    cx,
                );
            }
            Err(err) => {
                self.show_toast(format!("Mic unavailable: {err}"), ToastIcon::Bookmark, cx);
            }
        }
        cx.notify();
    }

    fn share_category_pack(&mut self, category: &str, cx: &mut Context<Self>) {
        let Some(dir) = store::private_soundboard_dir() else {
            return;
        };
        let lib = self.soundboard.private.library.clone();
        let cat = category.to_owned();
        let channel = self.channel;
        self.show_toast(format!("Packing '{cat}'…"), ToastIcon::Bookmark, cx);
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _permit = crate::hardware::acquire_bg_worker(2);
                    crate::hardware::lower_current_thread_priority();
                    crate::soundboard::pack::prepare_category_pack_upload(
                        &lib,
                        &dir,
                        &cat,
                        Some(crate::soundboard::contract::MAX_DISCORD_UPLOAD_BYTES),
                    )
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                match res {
                    Ok((token, path, filename, manifest)) => {
                        if let Some(ch) = channel {
                            let key = format!("private-sound-pack:{ch}:{}", uuid::Uuid::new_v4());
                            let _ = root.requests.send(Request::PublishPrivateSound {
                                key,
                                channel: ch,
                                content: format!("Sound Pack: {}\n{token}", manifest.category),
                                file: Upload {
                                    path,
                                    name: filename,
                                    description: Some(format!(
                                        "Gravecord sound pack: {} ({} sounds)",
                                        manifest.category,
                                        manifest.clips.len()
                                    )),
                                    is_clip: false,
                                    clip: None,
                                },
                                cleanup_temp: true,
                            });
                            root.show_toast(
                                format!(
                                    "Shared '{}' pack ({} sounds)",
                                    manifest.category,
                                    manifest.clips.len()
                                ),
                                ToastIcon::Bookmark,
                                cx,
                            );
                        } else {
                            let _ = std::fs::remove_file(&path);
                            cx.write_to_clipboard(ClipboardItem::new_string(token));
                            root.show_toast(
                                format!("Copied '{}' pack token to clipboard", manifest.category),
                                ToastIcon::Bookmark,
                                cx,
                            );
                        }
                    }
                    Err(err) => {
                        root.show_toast(
                            format!("Pack share failed: {err}"),
                            ToastIcon::Bookmark,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_import_pack_dialog(&mut self, cx: &mut Context<Self>) {
        const PACK_FILTERS: &[crate::ui::native_dialog::FileFilter] = &[
            crate::ui::native_dialog::FileFilter {
                name: "Gravecord Sound Pack",
                extensions: &["gcpack"],
            },
        ];
        let rx = crate::ui::native_dialog::open_paths(
            PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("Import Sound Pack (.gcpack)".into()),
            },
            PACK_FILTERS,
            cx,
        );
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(pack_path) = paths.into_iter().next() else {
                return;
            };
            let Some(dir) = store::private_soundboard_dir() else {
                return;
            };
            let lib_snapshot = this
                .update(cx, |root, _| root.soundboard.private.library.clone())
                .ok();
            let Some(mut staging) = lib_snapshot else {
                return;
            };
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _permit = crate::hardware::acquire_bg_worker(2);
                    crate::hardware::lower_current_thread_priority();
                    crate::soundboard::pack::import_gcpack_file(&mut staging, &dir, &pack_path, None)
                        .map(|summary| (summary, staging))
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                match res {
                    Ok(((category, imported, skipped), staging)) => {
                        for cat in staging.categories {
                            store::add_category(&mut root.soundboard.private.library, &cat);
                        }
                        for entry in staging.sounds {
                            if root
                                .soundboard
                                .private
                                .library
                                .find(&entry.id)
                                .is_none()
                            {
                                root.soundboard.private.library.sounds.push(entry);
                            }
                        }
                        root.save_private_library();
                        root.sync_private_hotkeys();
                        let msg = if skipped > 0 {
                            format!(
                                "Imported {imported} sound(s) into {category} ({skipped} skipped duplicate(s))."
                            )
                        } else {
                            format!("Imported {imported} sound(s) into {category}.")
                        };
                        root.show_toast(msg, ToastIcon::Bookmark, cx);
                    }
                    Err(err) => {
                        root.show_toast(format!("Pack import failed: {err}"), ToastIcon::Clock, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::ui) fn open_friend_sound_picker(&mut self, user: Id, cx: &mut Context<Self>) {
        let display_name = self
            .stores
            .users
            .get(&user)
            .map(|u| {
                u.global_name
                    .clone()
                    .unwrap_or_else(|| u.username.clone())
            })
            .unwrap_or_else(|| format!("User {user}"));
        self.soundboard.private.friend_sound_picker = Some(FriendSoundPickerState {
            user_id: user,
            display_name,
            active_slot: CallEventSlotKind::Join,
        });
        cx.notify();
    }

    fn assign_friend_call_event_from_private(
        &mut self,
        user_id: Id,
        display_name: String,
        kind: CallEventSlotKind,
        sound_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.soundboard.private.library.find(&sound_id).cloned() else {
            return;
        };
        let Some(priv_dir) = store::private_soundboard_dir() else {
            return;
        };
        let Some(ce_dir) = store::call_events_dir() else {
            return;
        };
        let src_path = store::resolve_sound_path(&priv_dir, &entry);
        let Some(src_path) = src_path else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _permit = crate::hardware::acquire_bg_worker(2);
                    crate::hardware::lower_current_thread_priority();
                    let raw = std::fs::read(&src_path)
                        .map_err(|e| format!("Failed reading sound: {e}"))?;
                    let ext = src_path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("ogg");
                    let pcm = dc_voice::decode_audio_to_48k_mono(&raw, Some(ext))
                        .map_err(|e| format!("Failed decoding sound: {e}"))?;
                    let spec = dc_voice::SoundboardPlaySpec {
                        sound_id: entry.id.clone(),
                        name: entry.name.clone(),
                        trim_start_ms: entry.trim_start_ms,
                        trim_end_ms: entry.trim_end_ms,
                        fade_in_ms: entry.fade_in_ms,
                        fade_out_ms: entry.fade_out_ms,
                        gain: entry.gain
                            * if entry.auto_normalize {
                                entry.norm_gain
                            } else {
                                1.0
                            },
                        loop_enabled: false,
                        mix_mode: dc_voice::SoundboardMixMode::Replace,
                    };
                    let trimmed = dc_voice::render_trimmed_pcm(&pcm, &spec);
                    let encoded = dc_voice::encode_ogg_opus_48k_mono(&trimmed, 96_000)
                        .map_err(|e| format!("Failed encoding sound snapshot: {e}"))?;
                    let rel_name = format!(
                        "friend_{user_id}_{}_{}.ogg",
                        kind.key(),
                        uuid::Uuid::new_v4().simple()
                    );
                    std::fs::create_dir_all(&ce_dir)
                        .map_err(|e| format!("Failed creating call_events dir: {e}"))?;
                    let dest = ce_dir.join(&rel_name);
                    std::fs::write(&dest, &encoded)
                        .map_err(|e| format!("Failed writing snapshot: {e}"))?;
                    let duration_ms = ((trimmed.len() as u64 * 1000) / 48_000) as u32;
                    Ok::<_, String>((rel_name, duration_ms, entry.id, entry.name))
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                match res {
                    Ok((rel_name, duration_ms, sid, title)) => {
                        let slot = crate::soundboard::contract::CallEventSoundSlot {
                            enabled: true,
                            sound_id: Some(crate::soundboard::contract::local_sound_identity(&sid)),
                            title: title.clone(),
                            source_url: None,
                            cached_file: Some(rel_name),
                            duration_ms,
                            gain: 1.0,
                        };
                        root.soundboard
                            .private
                            .library
                            .call_event_sounds
                            .set_friend_slot(user_id, display_name.clone(), kind, slot);
                        root.save_private_library();
                        root.show_toast(
                            format!("Set {} {} sound to \"{}\".", display_name, kind.label(), title),
                            ToastIcon::Bookmark,
                            cx,
                        );
                    }
                    Err(err) => {
                        root.show_toast(
                            format!("Could not assign friend sound: {err}"),
                            ToastIcon::Clock,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::ui) fn preview_friend_call_event(
        &mut self,
        user_id: Id,
        kind: CallEventSlotKind,
        cx: &mut Context<Self>,
    ) {
        if self.self_deaf {
            return;
        }
        let Some(slot) = self
            .soundboard
            .private
            .library
            .call_event_sounds
            .friend_slot(user_id, kind)
            .cloned()
        else {
            return;
        };
        let mon_vol = self.soundboard.private.library.monitor_volume;
        self.play_friend_slot_local_only(slot, (mon_vol * 1.0).clamp(0.0, 1.0), cx);
    }

    pub(in crate::ui) fn trigger_friend_call_event_sound(
        &mut self,
        user_id: Id,
        kind: CallEventSlotKind,
        cx: &mut Context<Self>,
    ) {
        if crate::storage::is_capture_run() || crate::inert::active() {
            return;
        }
        let mon_muted = self.soundboard.private.library.monitor_muted;
        let mon_vol = self.soundboard.private.library.monitor_volume;
        let slot_opt = self
            .soundboard
            .private
            .library
            .call_event_sounds
            .friend_slot(user_id, kind)
            .cloned();
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        let Some(plan) = self.soundboard.private.friend_event_cooldowns.try_plan(
            now_ms,
            user_id,
            kind,
            self.self_deaf,
            mon_muted,
            mon_vol,
            slot_opt.as_ref(),
        ) else {
            return;
        };
        let Some(slot) = slot_opt else {
            return;
        };
        debug_assert!(plan.local_monitor_only);
        self.play_friend_slot_local_only(slot, plan.gain, cx);
    }

    /// Plays a friend's custom Join/Leave sound STRICTLY on local monitor (`Output::Voice`).
    /// NEVER touches `controls.send_soundboard_pcm`, so it can never echo into microphone TX.
    fn play_friend_slot_local_only(
        &mut self,
        slot: crate::soundboard::contract::CallEventSoundSlot,
        mon_gain: f32,
        cx: &mut Context<Self>,
    ) {
        let Some(file_name) = slot.cached_file.clone() else {
            return;
        };
        let Some(ce_dir) = store::call_events_dir() else {
            return;
        };
        let path = ce_dir.join(&file_name);
        if !path.is_file() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let pcm_res = cx
                .background_executor()
                .spawn(async move {
                    let bytes = std::fs::read(&path)
                        .map_err(|e| format!("Failed reading friend sound: {e}"))?;
                    let ext = path.extension().and_then(|e| e.to_str());
                    dc_voice::decode_audio_to_48k_mono(&bytes, ext)
                        .map_err(|e| format!("Failed decoding friend sound: {e}"))
                })
                .await;
            let Ok(pcm) = pcm_res else {
                return;
            };
            let _ = this.update(cx, |root, _| {
                if root.self_deaf {
                    return;
                }
                let decoded = Arc::new(dc_voice::sound::Decoded {
                    rate: crate::soundboard::audio_io::SOUNDBOARD_SAMPLE_RATE,
                    channels: 1,
                    samples: pcm,
                });
                let factor = crate::ui::soundboard::engine_factor(
                    mon_gain.clamp(0.0, 1.0),
                    dc_voice::prefs().output_gain(),
                );
                let handle = dc_voice::sound::Handle::new();
                dc_voice::sound::play(decoded, factor, dc_voice::sound::Output::Voice, &handle);
                root.soundboard.private.local_handles.push(handle);
            });
        })
        .detach();
    }

    fn export_category_pack(&mut self, category: &str, cx: &mut Context<Self>) {
        let Some(dir) = store::private_soundboard_dir() else {
            return;
        };
        let lib = self.soundboard.private.library.clone();
        let cat = category.to_owned();
        let all_mode = cat.trim().is_empty() || cat.eq_ignore_ascii_case("All");
        let export_label = if all_mode {
            "All Sounds".to_owned()
        } else {
            cat.clone()
        };
        let slug: String = export_label
            .to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let suggested = format!("{}.gcpack", slug.trim_matches('-'));
        let default_dir = crate::storage::home_dir().unwrap_or_else(std::env::temp_dir);
        let rx = crate::ui::native_dialog::save_path_with(
            &default_dir,
            Some(&suggested),
            vec![("Gravecord Sound Pack".to_owned(), "gcpack".to_owned())],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(dest_path))) = rx.await else {
                return;
            };
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _permit = crate::hardware::acquire_bg_worker(2);
                    crate::hardware::lower_current_thread_priority();
                    let entries: Vec<_> = lib
                        .sounds
                        .iter()
                        .filter(|s| all_mode || s.category.eq_ignore_ascii_case(&cat))
                        .take(crate::soundboard::pack::MAX_PACK_CLIPS)
                        .cloned()
                        .collect();
                    if entries.is_empty() {
                        return Err("No sounds found to export.".to_owned());
                    }
                    let mut clips = Vec::with_capacity(entries.len());
                    for entry in &entries {
                        let Some(path) = store::resolve_sound_path(&dir, entry) else {
                            continue;
                        };
                        let Ok(bytes) = std::fs::read(&path) else {
                            continue;
                        };
                        let ext = path
                            .extension()
                            .and_then(|e| e.to_str())
                            .unwrap_or("ogg")
                            .to_owned();
                        clips.push((
                            crate::soundboard::pack::SoundPackClipMeta {
                                name: entry.name.clone(),
                                emoji: entry.emoji.clone(),
                                accent_color: entry.accent_color,
                                duration_ms: entry.duration_ms,
                                trim_start_ms: entry.trim_start_ms,
                                trim_end_ms: entry.trim_end_ms,
                                fade_in_ms: entry.fade_in_ms,
                                fade_out_ms: entry.fade_out_ms,
                                gain: entry.gain,
                                auto_normalize: entry.auto_normalize,
                                norm_gain: entry.norm_gain,
                                ext,
                                offset: 0,
                                byte_len: bytes.len() as u64,
                                waveform_peaks: entry.waveform_peaks.clone(),
                                fingerprint: entry.source_fingerprint.clone(),
                            },
                            bytes,
                        ));
                    }
                    let (zip_bytes, manifest) =
                        crate::soundboard::pack::write_gcpack_zip(&export_label, &clips)?;
                    std::fs::write(&dest_path, &zip_bytes)
                        .map_err(|e| format!("Failed writing .gcpack: {e}"))?;
                    Ok::<_, String>((dest_path, manifest.clips.len()))
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                match res {
                    Ok((dest_path, count)) => {
                        let fname = dest_path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("pack.gcpack");
                        root.show_toast(
                            format!("Exported {count} sounds to {fname}"),
                            ToastIcon::Bookmark,
                            cx,
                        );
                    }
                    Err(err) => {
                        root.show_toast(
                            format!("Pack export failed: {err}"),
                            ToastIcon::Clock,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Preloads bounded 48 kHz mono PCM for enabled Join/Leave Call slots once in the background
    /// after the first useful frame, even if the Soundboard panel is closed. Never fetches online.
    pub(in crate::ui) fn preload_enabled_call_event_sounds(&mut self, cx: &mut Context<Self>) {
        if self.soundboard.private.call_events_preloaded {
            return;
        }
        self.soundboard.private.call_events_preloaded = true;
        let Some(dir) = store::call_events_dir() else {
            return;
        };
        for slot in crate::soundboard::contract::CallEventSlotKind::ALL {
            let idx = slot.index();
            let cfg = self
                .soundboard
                .private
                .library
                .call_event_sounds
                .slot(slot)
                .clone();
            if !cfg.enabled
                || !cfg.is_assigned()
                || self.soundboard.private.call_event_pcm[idx].is_some()
            {
                continue;
            }
            let rev = self.soundboard.private.call_event_revs[idx];
            let dir_c = dir.clone();
            let expected_file = cfg.cached_file.clone();
            cx.spawn(async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move { store::load_call_event_pcm(&dir_c, &cfg) })
                    .await;
                let _ = this.update(cx, |root, _| {
                    let current = root.soundboard.private.library.call_event_sounds.slot(slot);
                    if root.soundboard.private.call_event_revs[idx] != rev
                        || current.cached_file != expected_file
                    {
                        return;
                    }
                    if let Ok(pcm) = res {
                        root.soundboard.private.call_event_pcm[idx] = Some(pcm);
                    }
                });
            })
            .detach();
        }
    }

    /// Schedules the single delayed Join Call sound after actual TX readiness + 400 ms.
    pub(in crate::ui) fn schedule_join_call_event_sound(
        &mut self,
        guild: dc_state::Id,
        channel: dc_state::Id,
        cx: &mut Context<Self>,
    ) {
        let join_idx = crate::soundboard::contract::CallEventSlotKind::Join.index();
        let slot_cfg = self
            .soundboard
            .private
            .library
            .call_event_sounds
            .join
            .clone();
        if !crate::plugin_on!("ExternalSoundboard")
            || crate::plugins::bypassed()
            || !slot_cfg.enabled
            || !slot_cfg.is_assigned()
        {
            return;
        }
        let session_gen = self.soundboard.private.call_event_lifecycle.session_gen();
        let slot_rev = self.soundboard.private.call_event_revs[join_idx];
        cx.spawn(async move |this, cx| {
            // Wait up to 2 s for actual TX readiness after initial mixer flush.
            let ready_deadline = std::time::Instant::now() + Duration::from_millis(2000);
            loop {
                let status = this
                    .update(cx, |root, _| {
                        let call = root.call.as_ref()?;
                        if call.guild != guild
                            || call.channel != channel
                            || !call.connected
                            || root.soundboard.private.call_event_lifecycle.session_gen()
                                != session_gen
                            || root.soundboard.private.call_event_revs[join_idx] != slot_rev
                            || root.soundboard.private.call_event_lifecycle.is_leaving()
                        {
                            return Some(false);
                        }
                        if call.controls.soundboard_tx_ready() {
                            Some(true)
                        } else {
                            None
                        }
                    })
                    .ok()
                    .flatten();
                match status {
                    Some(true) => break,
                    Some(false) => return,
                    None if std::time::Instant::now() >= ready_deadline => return,
                    None => {
                        cx.background_executor()
                            .timer(Duration::from_millis(25))
                            .await
                    }
                }
            }
            let armed = this
                .update(cx, |root, _| {
                    let now_ms = crate::start_trace::now_ms();
                    root.soundboard
                        .private
                        .call_event_lifecycle
                        .on_connected_ready(now_ms, slot_rev)
                        .is_some()
                })
                .unwrap_or(false);
            if !armed {
                return;
            }
            cx.background_executor()
                .timer(Duration::from_millis(
                    crate::soundboard::call_events::JOIN_READY_DELAY_MS,
                ))
                .await;
            let _ = this.update(cx, |root, _| {
                let current_rev = root.soundboard.private.call_event_revs[join_idx];
                if !root
                    .soundboard
                    .private
                    .call_event_lifecycle
                    .take_matching_join(session_gen, guild, channel, slot_rev, current_rev)
                {
                    return;
                }
                let Some(call) = root.call.as_ref() else {
                    return;
                };
                if call.guild != guild || call.channel != channel || !call.connected {
                    return;
                }
                let slot = &root.soundboard.private.library.call_event_sounds.join;
                let pcm = root.soundboard.private.call_event_pcm[join_idx].clone();
                let gate = crate::soundboard::call_events::CallEventTxGate {
                    external_soundboard_on: crate::plugin_on!("ExternalSoundboard"),
                    global_plugins_bypassed: crate::plugins::bypassed(),
                    private_tx_allowed: root.private_tx_allowed(),
                    self_mute: root.self_mute,
                    self_deaf: root.self_deaf,
                    engine_mute: root.engine_mute(),
                    soundboard_disabled: root.soundboard_disabled().is_some(),
                    is_stage: root.is_stage_voice_channel(guild, channel),
                    tx_volume: root.soundboard.private.library.tx_volume,
                    slot_enabled: slot.enabled,
                    slot_gain: slot.gain,
                    transport_ready: call.controls.soundboard_tx_ready(),
                    has_pcm: pcm.is_some(),
                };
                let (Some(tx_gain), Some(pcm)) = (gate.tx_gain(), pcm) else {
                    return;
                };
                let handle = Handle::new();
                let spec = dc_voice::SoundboardPlaySpec {
                    sound_id: slot
                        .sound_id
                        .clone()
                        .unwrap_or_else(|| "call_event:join".to_owned()),
                    name: slot.title.clone(),
                    trim_start_ms: 0,
                    trim_end_ms: None,
                    fade_in_ms: 0,
                    fade_out_ms: 0,
                    gain: tx_gain,
                    loop_enabled: false,
                    mix_mode: dc_voice::SoundboardMixMode::Replace,
                };
                if !call
                    .controls
                    .try_send_soundboard_pcm(pcm.clone(), spec.clone(), handle.clone())
                {
                    handle.stop();
                    return;
                }
                let mon_vol = if root.soundboard.private.library.monitor_muted || root.self_deaf {
                    0.0
                } else {
                    root.soundboard
                        .private
                        .library
                        .monitor_volume
                        .clamp(0.0, 1.0)
                };
                let mon_gain = (slot.gain.clamp(0.0, 2.0) * mon_vol).clamp(0.0, 1.0);
                if mon_gain > 0.0 {
                    let mon_spec = dc_voice::SoundboardPlaySpec {
                        gain: mon_gain,
                        ..spec
                    };
                    let rendered = dc_voice::render_trimmed_pcm(&pcm, &mon_spec);
                    if !rendered.is_empty() {
                        let decoded = Arc::new(Decoded {
                            rate: audio_io::SOUNDBOARD_SAMPLE_RATE,
                            channels: 1,
                            samples: rendered,
                        });
                        let factor = crate::ui::soundboard::engine_factor(
                            mon_gain,
                            dc_voice::prefs().output_gain(),
                        );
                        sound::play(decoded, factor, Output::Voice, &handle);
                    }
                }
                root.soundboard.private.call_event_join_handle = Some(handle);
            });
        })
        .detach();
    }

    fn enqueue_call_event_cleanup(&mut self, old_file: Option<String>, cx: &mut Context<Self>) {
        let Some(name) = old_file.filter(|f| store::is_safe_rel_filename(f)) else {
            return;
        };
        if self
            .soundboard
            .private
            .library
            .call_event_sounds
            .references_file(&name)
        {
            return;
        }
        let target_gen = crate::storage::dirty_generation();
        self.soundboard
            .private
            .pending_call_event_cleanups
            .push((name, target_gen));
        let Some(dir) = store::call_events_dir() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            // Wait until storage::set has flushed to disk so a crash or rollback never leaves a dangling reference.
            for _ in 0..12 {
                if crate::storage::flushed_generation() >= target_gen {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
            }
            if crate::storage::flushed_generation() < target_gen {
                return;
            }
            let _ = this.update(cx, |root, _| {
                let flushed = crate::storage::flushed_generation();
                let mut remaining = Vec::new();
                let lib = &root.soundboard.private.library;
                for (file, cleanup_gen) in root
                    .soundboard
                    .private
                    .pending_call_event_cleanups
                    .drain(..)
                {
                    if flushed >= cleanup_gen {
                        let _ = store::remove_call_event_file_if_unreferenced(lib, &dir, &file);
                    } else {
                        remaining.push((file, cleanup_gen));
                    }
                }
                root.soundboard.private.pending_call_event_cleanups = remaining;
            });
        })
        .detach();
    }

    fn assign_call_event_from_online(
        &mut self,
        slot: crate::soundboard::contract::CallEventSlotKind,
        item: OnlineSoundItem,
        cx: &mut Context<Self>,
    ) {
        let Some(dir) = store::call_events_dir() else {
            self.show_toast(
                "Call sounds folder unavailable".to_owned(),
                ToastIcon::Clock,
                cx,
            );
            return;
        };
        let idx = slot.index();
        self.soundboard.private.call_event_revs[idx] =
            self.soundboard.private.call_event_revs[idx].wrapping_add(1);
        let my_rev = self.soundboard.private.call_event_revs[idx];
        self.soundboard.private.call_event_loading[idx] = true;
        self.soundboard.private.call_event_error[idx] = None;
        let clip_cache = self.soundboard.private.online.clip_cache.clone();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let dir_for_bg = dir.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    let cached = clip_cache.lock().ok().and_then(|mut c| c.get(&item.id));
                    let (bytes, ext) = match cached {
                        Some(pair) => pair,
                        None => {
                            let downloaded = online::download_online_audio(&item)?;
                            if let Ok(mut c) = clip_cache.lock() {
                                c.insert(item.id.clone(), downloaded.0.clone(), downloaded.1);
                            }
                            downloaded
                        }
                    };
                    store::cache_online_call_event_sound(&dir_for_bg, slot, &item, &bytes, ext)
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                if root.soundboard.private.call_event_revs[idx] != my_rev {
                    if let Ok((stale_slot, _)) = res
                        && let Some(stale_file) = stale_slot.cached_file.as_deref()
                    {
                        let _ = store::remove_call_event_file_if_unreferenced(
                            &root.soundboard.private.library,
                            &dir,
                            stale_file,
                        );
                    }
                    return;
                }
                root.soundboard.private.call_event_loading[idx] = false;
                match res {
                    Ok((new_slot, pcm)) => {
                        let old_file = root
                            .soundboard
                            .private
                            .library
                            .call_event_sounds
                            .slot(slot)
                            .cached_file
                            .clone();
                        *root
                            .soundboard
                            .private
                            .library
                            .call_event_sounds
                            .slot_mut(slot) = new_slot;
                        root.soundboard.private.call_event_pcm[idx] = Some(pcm);
                        root.soundboard.private.call_event_error[idx] = None;
                        root.save_private_library();
                        root.enqueue_call_event_cleanup(old_file, cx);
                        root.show_toast(
                            format!("Set as {} sound", slot.label()),
                            ToastIcon::Bookmark,
                            cx,
                        );
                    }
                    Err(err) => {
                        root.soundboard.private.call_event_error[idx] = Some(err.clone());
                        root.show_toast(err, ToastIcon::Clock, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn assign_call_event_from_private(
        &mut self,
        slot: crate::soundboard::contract::CallEventSlotKind,
        sound_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.soundboard.private.library.find(sound_id).cloned() else {
            return;
        };
        let (Some(dir), Some(private_dir)) =
            (store::call_events_dir(), store::private_soundboard_dir())
        else {
            self.show_toast(
                "Call sounds folder unavailable".to_owned(),
                ToastIcon::Clock,
                cx,
            );
            return;
        };
        let idx = slot.index();
        self.soundboard.private.call_event_revs[idx] =
            self.soundboard.private.call_event_revs[idx].wrapping_add(1);
        let my_rev = self.soundboard.private.call_event_revs[idx];
        self.soundboard.private.call_event_loading[idx] = true;
        self.soundboard.private.call_event_error[idx] = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let dir_for_bg = dir.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    store::cache_private_call_event_snapshot(
                        &dir_for_bg,
                        &private_dir,
                        slot,
                        &entry,
                    )
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                if root.soundboard.private.call_event_revs[idx] != my_rev {
                    if let Ok((stale_slot, _)) = res
                        && let Some(stale_file) = stale_slot.cached_file.as_deref()
                    {
                        let _ = store::remove_call_event_file_if_unreferenced(
                            &root.soundboard.private.library,
                            &dir,
                            stale_file,
                        );
                    }
                    return;
                }
                root.soundboard.private.call_event_loading[idx] = false;
                match res {
                    Ok((new_slot, pcm)) => {
                        let old_file = root
                            .soundboard
                            .private
                            .library
                            .call_event_sounds
                            .slot(slot)
                            .cached_file
                            .clone();
                        *root
                            .soundboard
                            .private
                            .library
                            .call_event_sounds
                            .slot_mut(slot) = new_slot;
                        root.soundboard.private.call_event_pcm[idx] = Some(pcm);
                        root.soundboard.private.call_event_error[idx] = None;
                        root.save_private_library();
                        root.enqueue_call_event_cleanup(old_file, cx);
                        root.show_toast(
                            format!("Set as {} sound", slot.label()),
                            ToastIcon::Bookmark,
                            cx,
                        );
                    }
                    Err(err) => {
                        root.soundboard.private.call_event_error[idx] = Some(err.clone());
                        root.show_toast(err, ToastIcon::Clock, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_call_event(
        &mut self,
        slot: crate::soundboard::contract::CallEventSlotKind,
        cx: &mut Context<Self>,
    ) {
        let idx = slot.index();
        let assigned = self
            .soundboard
            .private
            .library
            .call_event_sounds
            .slot(slot)
            .is_assigned();
        if !assigned {
            return;
        }
        self.soundboard.private.call_event_revs[idx] =
            self.soundboard.private.call_event_revs[idx].wrapping_add(1);
        let my_rev = self.soundboard.private.call_event_revs[idx];
        let next_enabled = !self
            .soundboard
            .private
            .library
            .call_event_sounds
            .slot(slot)
            .enabled;
        self.soundboard
            .private
            .library
            .call_event_sounds
            .slot_mut(slot)
            .enabled = next_enabled;
        self.soundboard.private.call_event_error[idx] = None;
        self.save_private_library();

        if next_enabled && self.soundboard.private.call_event_pcm[idx].is_none() {
            if let Some(dir) = store::call_events_dir() {
                let cfg = self
                    .soundboard
                    .private
                    .library
                    .call_event_sounds
                    .slot(slot)
                    .clone();
                let expected_file = cfg.cached_file.clone();
                cx.spawn(async move |this, cx| {
                    let res = cx
                        .background_executor()
                        .spawn(async move { store::load_call_event_pcm(&dir, &cfg) })
                        .await;
                    let _ = this.update(cx, |root, _| {
                        if root.soundboard.private.call_event_revs[idx] != my_rev {
                            return;
                        }
                        if root
                            .soundboard
                            .private
                            .library
                            .call_event_sounds
                            .slot(slot)
                            .cached_file
                            != expected_file
                        {
                            return;
                        }
                        if let Ok(pcm) = res {
                            root.soundboard.private.call_event_pcm[idx] = Some(pcm);
                        }
                    });
                })
                .detach();
            }
        } else if !next_enabled
            && slot == crate::soundboard::contract::CallEventSlotKind::Leave
            && self
                .soundboard
                .private
                .call_event_lifecycle
                .is_leaving_with_new_sound()
        {
            self.soundboard.private.call_event_lifecycle.abort_leaving();
            self.finish_leave_voice(cx);
            return;
        }
        cx.notify();
    }

    fn preview_call_event(
        &mut self,
        slot: crate::soundboard::contract::CallEventSlotKind,
        cx: &mut Context<Self>,
    ) {
        if self.soundboard.private.preview_call_event_slot == Some(slot)
            && self
                .soundboard
                .private
                .active_preview
                .as_ref()
                .is_some_and(|p| p.is_active())
        {
            if let Some(prev) = self.soundboard.private.active_preview.take() {
                prev.stop();
            }
            self.soundboard.private.preview_call_event_slot = None;
            cx.notify();
            return;
        }
        let idx = slot.index();
        let cfg = self
            .soundboard
            .private
            .library
            .call_event_sounds
            .slot(slot)
            .clone();
        if !cfg.is_assigned() {
            return;
        }
        let mon_vol = self
            .soundboard
            .private
            .library
            .monitor_volume
            .clamp(0.1, 1.0);
        let spec = dc_voice::SoundboardPlaySpec {
            sound_id: format!("call_event_preview:{}", slot.key()),
            name: if cfg.title.is_empty() {
                slot.label().to_owned()
            } else {
                cfg.title.clone()
            },
            trim_start_ms: 0,
            trim_end_ms: None,
            fade_in_ms: 0,
            fade_out_ms: 0,
            gain: cfg.gain.clamp(0.0, 2.0),
            loop_enabled: false,
            mix_mode: dc_voice::SoundboardMixMode::Replace,
        };
        if let Some(pcm) = self.soundboard.private.call_event_pcm[idx].clone() {
            if let Some(prev) = self.soundboard.private.active_preview.take() {
                prev.stop();
            }
            let handle = dc_voice::play_local_preview(pcm, spec, mon_vol);
            self.soundboard.private.active_preview = Some(handle);
            self.soundboard.private.preview_call_event_slot = Some(slot);
            self.start_private_telemetry_pulse(cx);
            cx.notify();
            return;
        }
        let Some(dir) = store::call_events_dir() else {
            return;
        };
        let rev = self.soundboard.private.call_event_revs[idx];
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { store::load_call_event_pcm(&dir, &cfg) })
                .await;
            let _ = this.update(cx, |root, cx| {
                if root.soundboard.private.call_event_revs[idx] != rev {
                    return;
                }
                match res {
                    Ok(pcm) => {
                        root.soundboard.private.call_event_pcm[idx] = Some(pcm.clone());
                        if let Some(prev) = root.soundboard.private.active_preview.take() {
                            prev.stop();
                        }
                        let handle = dc_voice::play_local_preview(pcm, spec, mon_vol);
                        root.soundboard.private.active_preview = Some(handle);
                        root.soundboard.private.preview_call_event_slot = Some(slot);
                        root.start_private_telemetry_pulse(cx);
                    }
                    Err(err) => {
                        root.soundboard.private.call_event_error[idx] = Some(err.clone());
                        root.show_toast(err, ToastIcon::Clock, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_call_event(
        &mut self,
        slot: crate::soundboard::contract::CallEventSlotKind,
        cx: &mut Context<Self>,
    ) {
        let idx = slot.index();
        self.soundboard.private.call_event_revs[idx] =
            self.soundboard.private.call_event_revs[idx].wrapping_add(1);
        self.soundboard.private.call_event_loading[idx] = false;
        self.soundboard.private.call_event_error[idx] = None;
        self.soundboard.private.call_event_pcm[idx] = None;
        if self.soundboard.private.preview_call_event_slot == Some(slot) {
            if let Some(prev) = self.soundboard.private.active_preview.take() {
                prev.stop();
            }
            self.soundboard.private.preview_call_event_slot = None;
        }
        let old_file = self
            .soundboard
            .private
            .library
            .call_event_sounds
            .slot(slot)
            .cached_file
            .clone();
        *self
            .soundboard
            .private
            .library
            .call_event_sounds
            .slot_mut(slot) = crate::soundboard::contract::CallEventSoundSlot::default();
        self.save_private_library();
        self.enqueue_call_event_cleanup(old_file, cx);

        if slot == crate::soundboard::contract::CallEventSlotKind::Leave
            && self
                .soundboard
                .private
                .call_event_lifecycle
                .is_leaving_with_new_sound()
        {
            self.soundboard.private.call_event_lifecycle.abort_leaving();
            self.finish_leave_voice(cx);
            return;
        }
        cx.notify();
    }

    pub(in crate::ui) fn handle_trimmer_local_event(
        &mut self,
        event: TrimmerLocalEvent,
        cx: &mut Context<Self>,
    ) {
        let Some(trimmer) = self.soundboard.private.trimmer.as_mut() else {
            return;
        };
        match event {
            TrimmerLocalEvent::SetEmoji(e) => trimmer.emoji = e,
            TrimmerLocalEvent::SetAccent(c) => trimmer.accent_color = c,
            TrimmerLocalEvent::SetCategory(c) => {
                trimmer.category = c.clone();
                trimmer.category_editor.update(cx, |ed, cx| {
                    ed.set_text(&c);
                    cx.notify();
                });
            }
            TrimmerLocalEvent::SetTrimStart(ms) => trimmer.trim_start_ms = ms,
            TrimmerLocalEvent::SetTrimEnd(ms) => trimmer.trim_end_ms = ms,
            TrimmerLocalEvent::SetFadeIn(ms) => trimmer.fade_in_ms = ms.min(500),
            TrimmerLocalEvent::SetFadeOut(ms) => trimmer.fade_out_ms = ms.min(500),
            TrimmerLocalEvent::SetGain(g) => trimmer.gain = g.clamp(0.0, 2.0),
            TrimmerLocalEvent::ToggleAutoNormalize => {
                trimmer.auto_normalize = !trimmer.auto_normalize;
            }
            TrimmerLocalEvent::ToggleLoop => trimmer.loop_enabled = !trimmer.loop_enabled,
            TrimmerLocalEvent::ToggleRecordHotkey => {
                trimmer.recording_hotkey = !trimmer.recording_hotkey;
            }
            TrimmerLocalEvent::ClearHotkey => {
                trimmer.hotkey = None;
                trimmer.recording_hotkey = false;
            }
            TrimmerLocalEvent::StopDrag => trimmer.dragging_handle = None,
        }
        cx.notify();
    }

    pub(in crate::ui) fn handle_trimmer_record_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(trimmer) = self.soundboard.private.trimmer.as_mut() else {
            return false;
        };
        if !trimmer.recording_hotkey {
            return false;
        }
        if event.keystroke.key == "escape" {
            trimmer.recording_hotkey = false;
            cx.notify();
            return true;
        }
        let mut parts: Vec<[u32; 3]> = Vec::new();
        let mods = &event.keystroke.modifiers;
        if mods.control {
            parts.push([dc_hotkey::KEYBOARD_KEY, 162, 1]);
        }
        if mods.shift {
            parts.push([dc_hotkey::KEYBOARD_KEY, 160, 1]);
        }
        if mods.alt {
            parts.push([dc_hotkey::KEYBOARD_KEY, 164, 1]);
        }
        if mods.platform {
            parts.push([dc_hotkey::KEYBOARD_KEY, 91, 1]);
        }
        let main_vk = match event.keystroke.key.as_str() {
            "0" => Some(0x30),
            "1" => Some(0x31),
            "2" => Some(0x32),
            "3" => Some(0x33),
            "4" => Some(0x34),
            "5" => Some(0x35),
            "6" => Some(0x36),
            "7" => Some(0x37),
            "8" => Some(0x38),
            "9" => Some(0x39),
            "numpad0" | "numpad_0" => Some(0x60),
            "numpad1" | "numpad_1" => Some(0x61),
            "numpad2" | "numpad_2" => Some(0x62),
            "numpad3" | "numpad_3" => Some(0x63),
            "numpad4" | "numpad_4" => Some(0x64),
            "numpad5" | "numpad_5" => Some(0x65),
            "numpad6" | "numpad_6" => Some(0x66),
            "numpad7" | "numpad_7" => Some(0x67),
            "numpad8" | "numpad_8" => Some(0x68),
            "numpad9" | "numpad_9" => Some(0x69),
            "f1" => Some(0x70),
            "f2" => Some(0x71),
            "f3" => Some(0x72),
            "f4" => Some(0x73),
            "f5" => Some(0x74),
            "f6" => Some(0x75),
            "f7" => Some(0x76),
            "f8" => Some(0x77),
            "f9" => Some(0x78),
            "f10" => Some(0x79),
            "f11" => Some(0x7A),
            "f12" => Some(0x7B),
            "space" => Some(0x20),
            k if k.len() == 1 => {
                let b = k.as_bytes()[0].to_ascii_uppercase();
                if b.is_ascii_uppercase() || b.is_ascii_digit() {
                    Some(u32::from(b))
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(vk) = main_vk {
            parts.push([dc_hotkey::KEYBOARD_KEY, vk, 1]);
            trimmer.hotkey = Some(hotkeys::normalize_combo(&parts));
            trimmer.recording_hotkey = false;
            cx.notify();
            return true;
        }
        false
    }

    pub(in crate::ui) fn private_sound_escape(&mut self, cx: &mut Context<Self>) -> bool {
        if self
            .soundboard
            .private
            .share_picker_sound_id
            .take()
            .is_some()
        {
            self.soundboard.private.share_picker_status = SharePickerStatus::Idle;
            cx.notify();
            return true;
        }
        if let Some(trimmer) = self.soundboard.private.trimmer.as_mut()
            && trimmer.recording_hotkey
        {
            trimmer.recording_hotkey = false;
            cx.notify();
            return true;
        }
        if self.soundboard.private.trimmer.take().is_some() {
            cx.notify();
            return true;
        }
        false
    }

    pub(in crate::ui) fn private_sound_drop_paths(
        &mut self,
        paths: &[PathBuf],
        cx: &mut Context<Self>,
    ) -> bool {
        if self.panel.popout != Some(crate::ui::voice_panel::Popout::Soundboard)
            || !crate::plugin_on!("ExternalSoundboard")
        {
            return false;
        }
        let audio: Vec<PathBuf> = paths
            .iter()
            .filter(|p| is_supported_audio_path(p))
            .cloned()
            .collect();
        if audio.is_empty() {
            return false;
        }
        self.import_private_files(audio, cx);
        true
    }

    pub(in crate::ui) fn private_soundboard_modal_layer(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut out = Vec::new();
        if let Some(trimmer) = self.soundboard.private.trimmer.as_ref() {
            let snap = self.private_sound_playback_snapshot();
            let conflict = trimmer.hotkey.as_ref().and_then(|combo| {
                hotkeys::find_hotkey_conflict(
                    &self.soundboard.private.library,
                    combo,
                    Some(&trimmer.id),
                )
            });
            let cats = self.soundboard.private.library.categories.clone();
            let modal = trimmer_modal::render_trimmer_modal(
                trimmer,
                &cats,
                &snap,
                conflict.as_ref(),
                self.call.is_some(),
                self.soundboard.private.slider_bounds.clone(),
                |this: &mut Root, action, window, cx| {
                    this.dispatch_soundboard_action(action, window, cx);
                },
                |this: &mut Root, ev, _window, cx| {
                    this.handle_trimmer_local_event(ev, cx);
                },
                cx,
            );
            let drag_capture = self.soundboard.private.active_drag.is_some().then(|| {
                let weak = cx.entity().downgrade();
                gpui::canvas(
                    |_, _, _| {},
                    move |_, (), window, _| {
                        let moved = weak.clone();
                        window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, _, cx| {
                            if phase != gpui::DispatchPhase::Capture {
                                return;
                            }
                            let _ = moved.update(cx, |this, cx| {
                                let _ = this.handle_soundboard_drag_move(event, cx);
                            });
                        });
                    },
                )
                .absolute()
                .size_0()
            });
            let modal = div()
                .absolute()
                .inset_0()
                .when_some(drag_capture, |this, cap| this.child(cap))
                .child(modal);
            out.push(gpui::deferred(modal).with_priority(6).into_any_element());
        }
        if let Some(picker) = self.soundboard.private.friend_sound_picker.clone() {
            out.push(
                gpui::deferred(self.render_friend_sound_picker_modal(picker, cx))
                    .with_priority(7)
                    .into_any_element(),
            );
        }
        if let Some(sound_id) = self.soundboard.private.share_picker_sound_id.clone()
            && let Some(entry) = self.soundboard.private.library.find(&sound_id).cloned()
            && let Some((search_ed, _)) = self.soundboard.private.share_picker_search.as_ref()
        {
            let query = search_ed.read(cx).text().to_owned();
            let current_channel = self.channel.map(|cid| {
                let title = self
                    .stores
                    .guilds
                    .iter()
                    .find_map(|g| g.channels.iter().find(|c| c.id == cid))
                    .map(|c| format!("#{}", c.name))
                    .or_else(|| {
                        self.stores
                            .private_channels
                            .iter()
                            .find(|dm| dm.id == cid)
                            .map(|dm| dm.name.clone().unwrap_or_else(|| "DM".to_owned()))
                    })
                    .unwrap_or_else(|| "Current Chat".to_owned());
                ShareTarget {
                    channel_id: cid,
                    title,
                    subtitle: "Current open chat".to_owned(),
                    is_dm: self.stores.private_channels.iter().any(|dm| dm.id == cid),
                }
            });
            let mut targets = Vec::new();
            for dm in self.stores.private_channels.iter().take(24) {
                let title = dm
                    .name
                    .clone()
                    .or_else(|| {
                        dm.recipients
                            .first()
                            .and_then(|uid| self.stores.users.get(uid))
                            .map(|u| u.display_name().to_owned())
                    })
                    .unwrap_or_else(|| format!("DM {}", dm.id));
                targets.push(ShareTarget {
                    channel_id: dm.id,
                    title,
                    subtitle: "Direct Message".to_owned(),
                    is_dm: true,
                });
            }
            for guild in self.stores.guilds.iter().take(12) {
                for ch in guild
                    .channels
                    .iter()
                    .filter(|c| c.kind == ChannelKind::Text)
                    .take(8)
                {
                    targets.push(ShareTarget {
                        channel_id: ch.id,
                        title: ch.name.clone(),
                        subtitle: guild.name.clone(),
                        is_dm: false,
                    });
                }
            }
            let props = SharePickerProps {
                sound_id: &entry.id,
                sound_name: &entry.name,
                sound_emoji: entry.emoji.as_deref(),
                accent_color: entry.accent_color,
                current_channel,
                targets: &targets,
                search_editor: search_ed.clone(),
                query: &query,
                status: &self.soundboard.private.share_picker_status,
            };
            let picker = share_picker::render_share_picker(
                props,
                |this: &mut Root, action, window, cx| {
                    this.dispatch_soundboard_action(action, window, cx);
                },
                cx,
            );
            out.push(gpui::deferred(picker).with_priority(7).into_any_element());
        }
        out
    }

    pub(super) fn private_server_favorites_strip(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let mut favs = Vec::new();
        for id in &self.soundboard.favorites {
            if let Some(sound) = self
                .soundboard
                .defaults
                .iter()
                .chain(self.soundboard.guilds.values().flatten())
                .find(|s| &s.id == id)
                .cloned()
            {
                favs.push(sound);
            }
        }
        if favs.is_empty() {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(color("--text-muted"))
                        .child("SERVER FAVORITES"),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(6.))
                        .children(favs.into_iter().map(|s| {
                            let sound_clone = s.clone();
                            div()
                                .id(SharedString::from(format!("psb-srv-fav-{}", s.id)))
                                .px(px(10.))
                                .py(px(5.))
                                .rounded(px(8.))
                                .cursor_pointer()
                                .bg(color("--background-mod-subtle"))
                                .hover(|st| st.bg(rgba(0x5865_F233)))
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(color("--text-default"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.soundboard_click_sound(&sound_clone, cx);
                                }))
                                .child(format!(
                                    "{} {}",
                                    s.emoji_name.as_deref().unwrap_or("ðŸ”Š"),
                                    s.name
                                ))
                        })),
                )
                .into_any_element(),
        )
    }

    pub(in crate::ui) fn private_sound_message_accessory(
        &self,
        message: &Message,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !crate::plugin_on!("ExternalSoundboard") {
            return None;
        }
        if message.content.contains(pack::PACK_SHARE_PREFIX)
            && let Some(payload) = pack::parse_pack_token(&message.content)
        {
            let msg_id = message.id;
            let author_name = message.author.display_name().to_owned();
            let status = self
                .soundboard
                .private
                .pack_card_status
                .get(&msg_id)
                .cloned()
                .unwrap_or(PackCardStatus::Idle);
            let attachment_url = pack::resolve_pack_attachment_url(message).map(|(u, _)| u);
            let props = PackCardProps {
                message_id: msg_id,
                author_name: author_name.clone(),
                payload,
                status,
            };
            return Some(pack_card::render_pack_card(
                &props,
                move |this: &mut Root, action, _window, cx| match action {
                    PackCardAction::ImportPack => {
                        if matches!(
                            this.soundboard.private.pack_card_status.get(&msg_id),
                            Some(PackCardStatus::Importing)
                        ) {
                            return;
                        }
                        let Some(url) = attachment_url.clone() else {
                            this.soundboard.private.pack_card_status.insert(
                                msg_id,
                                PackCardStatus::Error("No .gcpack attachment found.".to_owned()),
                            );
                            cx.notify();
                            return;
                        };
                        let Some(dir) = store::private_soundboard_dir() else {
                            this.soundboard.private.pack_card_status.insert(
                                msg_id,
                                PackCardStatus::Error("Soundboard folder unavailable.".to_owned()),
                            );
                            cx.notify();
                            return;
                        };
                        this.soundboard
                            .private
                            .pack_card_status
                            .insert(msg_id, PackCardStatus::Importing);
                        let mut staging = this.soundboard.private.library.clone();
                        let before_len = staging.sounds.len();
                        let author_c = author_name.clone();
                        cx.spawn(async move |root_weak, cx| {
                            let res = cx
                                .background_executor()
                                .spawn(async move {
                                    let _permit = crate::hardware::acquire_bg_worker(2);
                                    crate::hardware::lower_current_thread_priority();
                                    let temp_pack = pack::download_shared_pack_isolated(&url)?;
                                    let import_res = pack::import_gcpack_file(
                                        &mut staging,
                                        &dir,
                                        &temp_pack,
                                        Some(author_c),
                                    );
                                    let _ = std::fs::remove_file(&temp_pack);
                                    let (category, imported, skipped) = import_res?;
                                    let added = staging.sounds.split_off(before_len);
                                    Ok::<_, String>((
                                        category,
                                        imported,
                                        skipped,
                                        added,
                                        staging.categories,
                                    ))
                                })
                                .await;
                            let _ = root_weak.update(cx, |root, cx| {
                                match res {
                                    Ok((category, imported, skipped, added, categories)) => {
                                        for cat in categories {
                                            if !root
                                                .soundboard
                                                .private
                                                .library
                                                .categories
                                                .iter()
                                                .any(|c| c.eq_ignore_ascii_case(&cat))
                                            {
                                                root.soundboard
                                                    .private
                                                    .library
                                                    .categories
                                                    .push(cat);
                                            }
                                        }
                                        if !added.is_empty() {
                                            root.soundboard.private.library.sounds.extend(added);
                                            root.save_private_library();
                                            root.sync_private_hotkeys();
                                        }
                                        root.soundboard.private.pack_card_status.insert(
                                            msg_id,
                                            PackCardStatus::Imported {
                                                count: imported,
                                                skipped,
                                            },
                                        );
                                        root.show_toast(
                                            if skipped > 0 {
                                                format!(
                                                    "Imported {imported} sounds into '{category}' ({skipped} skipped)"
                                                )
                                            } else {
                                                format!(
                                                    "Imported {imported} sounds into '{category}'"
                                                )
                                            },
                                            ToastIcon::Bookmark,
                                            cx,
                                        );
                                    }
                                    Err(err) => {
                                        root.soundboard
                                            .private
                                            .pack_card_status
                                            .insert(msg_id, PackCardStatus::Error(err));
                                    }
                                }
                                cx.notify();
                            });
                        })
                        .detach();
                        cx.notify();
                    }
                },
                cx,
            ));
        }
        if !message
            .content
            .contains(crate::soundboard::contract::SOUND_SHARE_PREFIX)
        {
            return None;
        }
        let payload = share::parse_sound_share(&message.content)?;
        let msg_id = message.id;
        let author_name = message.author.display_name().to_owned();
        let existing_id =
            share::find_duplicate_in_library(&self.soundboard.private.library, &payload)
                .map(|e| e.id.clone());
        let status = self
            .soundboard
            .private
            .share_card_status
            .get(&msg_id)
            .cloned()
            .unwrap_or(ShareCardStatus::Idle);
        let previewing = self.soundboard.private.share_preview_msg_id == Some(msg_id)
            && self
                .soundboard
                .private
                .active_preview
                .as_ref()
                .is_some_and(|p| p.is_active());
        let preview_progress = if previewing {
            self.soundboard
                .private
                .active_preview
                .as_ref()
                .map_or(0.0, |p| p.progress().clamp(0.0, 1.0))
        } else {
            0.0
        };
        let raw_code = share::encode_sound_share_from_payload(&payload).unwrap_or_default();
        let attachment_url = share::resolve_sound_attachment_url(message).map(|(u, _)| u);
        let props = ShareCardProps {
            message_id: msg_id,
            author_name: author_name.clone(),
            payload: payload.clone(),
            status,
            existing_id,
            previewing,
            preview_progress,
            in_call: self.call.is_some(),
            raw_code_expanded: self
                .soundboard
                .private
                .share_card_expanded
                .contains(&msg_id),
            raw_code: raw_code.clone(),
        };
        Some(share_card::render_share_card(
            &props,
            move |this: &mut Root, action, _window, cx| match action {
                ShareCardAction::TogglePreview => {
                    if this.soundboard.private.share_preview_msg_id == Some(msg_id)
                        && this
                            .soundboard
                            .private
                            .active_preview
                            .as_ref()
                            .is_some_and(|p| p.is_active())
                    {
                        if let Some(p) = this.soundboard.private.active_preview.take() {
                            p.stop();
                        }
                        this.soundboard.private.share_preview_msg_id = None;
                        cx.notify();
                        return;
                    }
                    let Some(url) = attachment_url.clone() else {
                        this.soundboard.private.share_card_status.insert(
                            msg_id,
                            ShareCardStatus::Error("No audio attachment found.".to_owned()),
                        );
                        cx.notify();
                        return;
                    };
                    this.soundboard
                        .private
                        .share_card_status
                        .insert(msg_id, ShareCardStatus::Loading);
                    let updates = this.updates.clone();
                    let payload_c = payload.clone();
                    let author_c = author_name.clone();
                    let _ = std::thread::Builder::new()
                        .name("gravecord-sb-dl".into())
                        .spawn(move || {
                            let result = share::download_shared_audio_isolated(&url);
                            let _ = updates.send(Update::PrivateSoundShareFetched {
                                message_id: msg_id,
                                for_save: false,
                                allow_duplicate: false,
                                author_name: author_c,
                                payload: payload_c,
                                result,
                            });
                        });
                    cx.notify();
                }
                ShareCardAction::AddToLibrary { allow_duplicate } => {
                    let Some(url) = attachment_url.clone() else {
                        this.soundboard.private.share_card_status.insert(
                            msg_id,
                            ShareCardStatus::Error("No audio attachment found.".to_owned()),
                        );
                        cx.notify();
                        return;
                    };
                    this.soundboard
                        .private
                        .share_card_status
                        .insert(msg_id, ShareCardStatus::Loading);
                    let updates = this.updates.clone();
                    let payload_c = payload.clone();
                    let author_c = author_name.clone();
                    let _ = std::thread::Builder::new()
                        .name("gravecord-sb-save".into())
                        .spawn(move || {
                            let result = share::download_shared_audio_isolated(&url);
                            let _ = updates.send(Update::PrivateSoundShareFetched {
                                message_id: msg_id,
                                for_save: true,
                                allow_duplicate,
                                author_name: author_c,
                                payload: payload_c,
                                result,
                            });
                        });
                    cx.notify();
                }
                ShareCardAction::PlayInCall(id) => {
                    this.play_private_sound_in_call(&id, cx);
                }
                ShareCardAction::ToggleRawCode => {
                    if !this.soundboard.private.share_card_expanded.remove(&msg_id) {
                        this.soundboard.private.share_card_expanded.insert(msg_id);
                    }
                    cx.notify();
                }
                ShareCardAction::CopyRawCode => {
                    cx.write_to_clipboard(ClipboardItem::new_string(raw_code.clone()));
                    this.show_toast("Share code copied".to_owned(), ToastIcon::Bookmark, cx);
                }
            },
            cx,
        ))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(in crate::ui) fn private_sound_move_categories(&self) -> Vec<String> {
        self.soundboard.private.library.categories.clone()
    }

    fn render_friend_sound_picker_modal(
        &self,
        picker: FriendSoundPickerState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let user_id = picker.user_id;
        let display_name = picker.display_name.clone();
        let active_slot = picker.active_slot;
        let current_slot = self
            .soundboard
            .private
            .library
            .call_event_sounds
            .friend_slot(user_id, active_slot)
            .cloned();
        let sounds: Vec<(String, String, Option<String>)> = self
            .soundboard
            .private
            .library
            .sounds
            .iter()
            .take(64)
            .map(|s| (s.id.clone(), s.name.clone(), s.emoji.clone()))
            .collect();

        let slot_tab = |kind: CallEventSlotKind, cx: &mut Context<Self>| {
            let active = active_slot == kind;
            div()
                .id(SharedString::from(format!("fsp-tab-{}", kind.key())))
                .flex_1()
                .h(px(30.))
                .rounded(px(7.))
                .border_1()
                .border_color(if active {
                    color("--background-brand")
                } else {
                    color("--border-subtle")
                })
                .bg(if active {
                    color("--background-brand")
                } else {
                    color("--background-mod-subtle")
                })
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_size(px(12.))
                .font_weight(FontWeight(600.))
                .text_color(if active {
                    gpui::white()
                } else {
                    color("--text-default").into()
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(st) = this.soundboard.private.friend_sound_picker.as_mut() {
                        st.active_slot = kind;
                    }
                    cx.notify();
                }))
                .child(kind.label())
        };

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight(700.))
                            .text_color(color("--text-strong"))
                            .truncate()
                            .child(format!("Call Sounds for {}", display_name)),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(color("--text-subtle"))
                            .child("Plays on local monitor only — never echoes to mic."),
                    ),
            )
            .child(
                div()
                    .id("fsp-close")
                    .w(px(28.))
                    .h(px(28.))
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_size(px(15.))
                    .text_color(color("--text-subtle"))
                    .hover(|s| {
                        s.bg(color("--interactive-background-hover"))
                            .text_color(color("--text-strong"))
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.soundboard.private.friend_sound_picker = None;
                        cx.notify();
                    }))
                    .child("×"),
            );

        let current_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .px(px(10.))
            .py(px(8.))
            .rounded(px(8.))
            .border_1()
            .border_color(color("--border-subtle"))
            .bg(color("--background-base-low"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(color("--text-default"))
                    .child(match &current_slot {
                        Some(s) => format!("Assigned: {}", s.title),
                        None => "Assigned: None".to_owned(),
                    }),
            )
            .when(current_slot.is_some(), |r| {
                r.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .flex_none()
                        .child(
                            div()
                                .id("fsp-preview")
                                .px(px(8.))
                                .py(px(4.))
                                .rounded(px(6.))
                                .bg(color("--background-mod-subtle"))
                                .border_1()
                                .border_color(color("--border-subtle"))
                                .cursor_pointer()
                                .text_size(px(11.))
                                .text_color(color("--text-default"))
                                .hover(|s| s.bg(color("--interactive-background-hover")))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.preview_friend_call_event(user_id, active_slot, cx);
                                }))
                                .child("Preview"),
                        )
                        .child(
                            div()
                                .id("fsp-clear")
                                .px(px(8.))
                                .py(px(4.))
                                .rounded(px(6.))
                                .bg(color("--background-mod-subtle"))
                                .border_1()
                                .border_color(color("--border-subtle"))
                                .cursor_pointer()
                                .text_size(px(11.))
                                .text_color(color("--control-critical-secondary-text-default"))
                                .hover(|s| s.bg(color("--interactive-background-hover")))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.dispatch_soundboard_action(
                                        SoundboardUiAction::ClearFriendCallEvent {
                                            user_id,
                                            slot: Some(active_slot),
                                        },
                                        window,
                                        cx,
                                    );
                                }))
                                .child("Clear"),
                        ),
                )
            });

        let list = div()
            .id("fsp-list")
            .max_h(px(260.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(if sounds.is_empty() {
                div()
                    .p(px(16.))
                    .text_size(px(12.))
                    .text_color(color("--text-muted"))
                    .child("No private sounds yet. Import or save a sound in Soundboard first.")
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .children(sounds.into_iter().map(|(sid, sname, emoji)| {
                        let dname = display_name.clone();
                        div()
                            .id(SharedString::from(format!("fsp-pick-{sid}")))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .px(px(10.))
                            .py(px(6.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(color("--border-subtle"))
                            .bg(color("--background-mod-subtle"))
                            .cursor_pointer()
                            .hover(|s| s.bg(color("--interactive-background-hover")))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.assign_friend_call_event_from_private(
                                    user_id,
                                    dname.clone(),
                                    active_slot,
                                    sid.clone(),
                                    cx,
                                );
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .min_w_0()
                                    .flex_1()
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_size(px(13.))
                                            .child(emoji.unwrap_or_else(|| "🔊".to_owned())),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(12.5))
                                            .text_color(color("--text-default"))
                                            .child(sname),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight(600.))
                                    .text_color(color("--text-brand"))
                                    .child("Assign"),
                            )
                    }))
                    .into_any_element()
            });

        div()
            .id("fsp-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .bg(gpui::hsla(0., 0., 0., 0.55))
            .flex()
            .items_center()
            .justify_center()
            .on_click(cx.listener(|this, _, _, cx| {
                this.soundboard.private.friend_sound_picker = None;
                cx.notify();
            }))
            .child(
                div()
                    .id("fsp-dialog")
                    .occlude()
                    .w(px(380.))
                    .max_w_full()
                    .p(px(16.))
                    .rounded(px(12.))
                    .border_1()
                    .border_color(color("--border-subtle"))
                    .bg(color("--background-surface-high"))
                    .shadow(vec![gpui::BoxShadow {
                        color: gpui::hsla(0., 0., 0., 0.35),
                        offset: gpui::point(px(0.), px(8.)),
                        blur_radius: px(24.),
                        spread_radius: px(0.),
                        inset: false,
                    }])
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(header)
                    .child(
                        div()
                            .flex()
                            .gap(px(6.))
                            .child(slot_tab(CallEventSlotKind::Join, cx))
                            .child(slot_tab(CallEventSlotKind::Leave, cx)),
                    )
                    .child(current_row)
                    .child(list),
            )
            .into_any_element()
    }
}
