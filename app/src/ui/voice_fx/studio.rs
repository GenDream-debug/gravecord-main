//! Voice FX Studio popout (600×560 px): Voices grid, Online Catalog, VoiceLab DSP rack,
//! live Hear Myself monitoring, real-time VU meter, and smooth 28 px studio sliders.

use super::state::{
    OnlineFilterCategory, VOICELAB_EMOJIS, VoiceFxFilterCategory, VoiceFxSliderTarget,
    VoiceFxStudioTab,
};
use crate::editor::{Editor, EditorEvent};
use crate::ui::soundboard::slider::{
    GenericStudioSliderProps, ratio_from_bounds, render_generic_studio_slider,
};
use crate::ui::{Root, color, saved::ToastIcon};
use crate::voice_fx::catalog::{
    CATALOG_URL, CatalogStatus, fetch_catalog_from_url, write_cached_catalog_atomic,
};
use crate::voice_fx::share::{encode_voice_fx_share, parse_voice_fx_share};
use dc_voice::voice_fx::{VoiceFxCategory, VoiceFxPreset, VoiceFxRecipe};
use gpui::{
    AnyElement, ClipboardItem, Context, FontWeight, IntoElement, MouseButton, SharedString, Window,
    div, prelude::*, px, rgba,
};
use std::time::{SystemTime, UNIX_EPOCH};

const STUDIO_WIDTH: f32 = 608.;
const STUDIO_HEIGHT: f32 = 564.;
const ACCENT_BRAND: u32 = 0x5865_F2;
const ACCENT_GREEN: u32 = 0x23A5_5A;
const ACCENT_AMBER: u32 = 0xF0B2_32;
const ACCENT_CYAN: u32 = 0x38BD_F8;
const ACCENT_PURPLE: u32 = 0xA78B_FA;
const ACCENT_ROSE: u32 = 0xFB71_85;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn parse_accent_rgb(hex: &str) -> u32 {
    hex.strip_prefix('#')
        .and_then(|s| u32::from_str_radix(s, 16).ok())
        .unwrap_or(ACCENT_BRAND)
}

fn lin_ratio(val: f32, min: f32, max: f32) -> f32 {
    if (max - min).abs() <= f32::EPSILON {
        0.0
    } else {
        ((val - min) / (max - min)).clamp(0.0, 1.0)
    }
}

fn lin_val(ratio: f32, min: f32, max: f32) -> f32 {
    min + ratio.clamp(0.0, 1.0) * (max - min)
}

fn summarize_recipe(recipe: &VoiceFxRecipe) -> String {
    let pills = recipe.parameter_pills();
    if pills.is_empty() {
        "Natural unprocessed voice".to_owned()
    } else {
        pills.join(" · ")
    }
}

impl Root {
    fn ensure_vfx_editors(&mut self, cx: &mut Context<Self>) {
        if self.voice_fx_ui.voices_search.is_none() {
            let ed = cx.new(|cx| {
                let mut e = Editor::search(crate::ui::editor_style(), cx);
                e.set_keeps_text(true);
                e.set_placeholder("Search built-in or saved voices…".to_owned());
                e
            });
            let sub = cx.subscribe(&ed, |this, _, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::Cancel) {
                    this.close_panel_popout(cx);
                }
                cx.notify();
            });
            self.voice_fx_ui.voices_search = Some((ed, sub));
        }
        if self.voice_fx_ui.online_search.is_none() {
            let ed = cx.new(|cx| {
                let mut e = Editor::search(crate::ui::editor_style(), cx);
                e.set_keeps_text(true);
                e.set_placeholder("Search online catalog (32+ voices)…".to_owned());
                e
            });
            let sub = cx.subscribe(&ed, |this, _, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::Cancel) {
                    this.close_panel_popout(cx);
                }
                cx.notify();
            });
            self.voice_fx_ui.online_search = Some((ed, sub));
        }
        if self.voice_fx_ui.lab_name_editor.is_none() {
            let initial = self.voice_fx_ui.lab_recipe.meta.name.clone();
            let ed = cx.new(|cx| {
                let mut e = Editor::search(crate::ui::editor_style(), cx);
                e.set_keeps_text(true);
                e.set_placeholder("Voice name…".to_owned());
                e.set_text(&initial);
                e
            });
            let sub = cx.subscribe(&ed, |this, editor, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::Edited) {
                    let text = editor.read(cx).text().trim().to_owned();
                    if !text.is_empty() {
                        this.voice_fx_ui.lab_recipe.meta.name = text;
                    }
                }
                cx.notify();
            });
            self.voice_fx_ui.lab_name_editor = Some((ed, sub));
        }
        if self.voice_fx_ui.import_editor.is_none() {
            let ed = cx.new(|cx| {
                let mut e = Editor::search(crate::ui::editor_style(), cx);
                e.set_keeps_text(true);
                e.set_placeholder("Paste gravecord-vfx:v1: share code…".to_owned());
                e
            });
            let sub = cx.subscribe(&ed, |this, _, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::Submit(_)) {
                    this.import_voice_fx_code(cx);
                }
                cx.notify();
            });
            self.voice_fx_ui.import_editor = Some((ed, sub));
        }
    }

    pub(in crate::ui) fn select_voice_fx_id(&mut self, id: &str, cx: &mut Context<Self>) {
        self.clear_voice_fx_audition_internal();
        self.voice_fx_ui.store.set_active(id);
        let legacy = self
            .voice_fx_ui
            .store
            .active_builtin()
            .unwrap_or(VoiceFxPreset::Off);
        self.set_voice_fx_legacy(legacy);
        self.sync_voice_page(cx);
        cx.notify();
    }

    pub(in crate::ui) fn toggle_voice_fx_master_bypass(&mut self, cx: &mut Context<Self>) {
        let next = !self.voice_fx_ui.store.master_bypass;
        self.voice_fx_ui.store.set_master_bypass(next);
        let legacy = if next {
            VoiceFxPreset::Off
        } else {
            self.voice_fx_ui
                .store
                .active_builtin()
                .unwrap_or(VoiceFxPreset::Off)
        };
        self.set_voice_fx_legacy(legacy);
        cx.notify();
    }

    pub(in crate::ui) fn clear_voice_fx_audition_internal(&mut self) {
        self.voice_fx_ui.audition_id = None;
        self.voice_fx_ui.audition_recipe = None;
        dc_voice::prefs().processing.set_audition_voice_fx(None);
    }

    pub(in crate::ui) fn clear_voice_fx_audition(&mut self, cx: &mut Context<Self>) {
        self.clear_voice_fx_audition_internal();
        cx.notify();
    }

    pub(in crate::ui) fn try_voice_fx_recipe(
        &mut self,
        id: String,
        recipe: VoiceFxRecipe,
        cx: &mut Context<Self>,
    ) {
        if self.voice_fx_ui.audition_id.as_deref() == Some(id.as_str()) {
            self.clear_voice_fx_audition(cx);
            return;
        }
        let compiled = self.voice_fx_ui.store.compiled_with_mix(&recipe);
        self.voice_fx_ui.audition_id = Some(id);
        self.voice_fx_ui.audition_recipe = Some(recipe);
        dc_voice::prefs()
            .processing
            .set_audition_voice_fx(Some(&compiled));
        if !self.self_deaf {
            dc_voice::prefs().processing.set_voice_fx_monitor(true);
        }
        self.sync_voice_page(cx);
        cx.notify();
    }

    pub(in crate::ui) fn toggle_hear_myself(&mut self, cx: &mut Context<Self>) {
        let next = !dc_voice::prefs().processing.voice_fx_monitor();
        dc_voice::prefs().processing.set_voice_fx_monitor(next);
        self.sync_voice_page(cx);
        cx.notify();
    }

    pub(in crate::ui) fn refresh_voice_fx_catalog(&mut self, cx: &mut Context<Self>) {
        if matches!(self.voice_fx_ui.catalog_status, CatalogStatus::Loading) {
            return;
        }
        self.voice_fx_ui.catalog_fetched_once = true;
        self.voice_fx_ui.catalog_status = CatalogStatus::Loading;
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("voice-fx-catalog".into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| format!("runtime init: {e}"))
                    .and_then(|rt| rt.block_on(fetch_catalog_from_url(CATALOG_URL)));
                let _ = tx.send(result);
            })
            .ok();
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |root, cx| {
                match result {
                    Ok((snapshot, bytes)) => {
                        let _ = write_cached_catalog_atomic(&bytes);
                        root.voice_fx_ui.catalog = snapshot;
                        root.voice_fx_ui.catalog_status = CatalogStatus::Live;
                    }
                    Err(err) => {
                        tracing::debug!("voice_fx catalog refresh failed: {err}");
                        if root.voice_fx_ui.catalog.recipes.is_empty() {
                            root.voice_fx_ui.catalog =
                                crate::voice_fx::catalog::load_embedded_catalog();
                        }
                        root.voice_fx_ui.catalog_status = CatalogStatus::OfflineFallback;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn sync_lab_audition(&mut self) {
        if self.voice_fx_ui.tab == VoiceFxStudioTab::VoiceLab && self.voice_fx_ui.lab_live_audition
        {
            let compiled = self
                .voice_fx_ui
                .store
                .compiled_with_mix(&self.voice_fx_ui.lab_recipe);
            self.voice_fx_ui.audition_id = Some("voicelab:live".to_owned());
            self.voice_fx_ui.audition_recipe = Some(self.voice_fx_ui.lab_recipe.clone());
            dc_voice::prefs()
                .processing
                .set_audition_voice_fx(Some(&compiled));
        }
    }

    pub(in crate::ui) fn open_recipe_in_voicelab(
        &mut self,
        mut recipe: VoiceFxRecipe,
        editing_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.ensure_vfx_editors(cx);
        if editing_id.is_none() {
            recipe.meta.id.clear();
            if !recipe.meta.name.ends_with(" (Custom)") {
                recipe.meta.name = format!("{} (Custom)", recipe.meta.name);
            }
        }
        let name = recipe.meta.name.clone();
        self.voice_fx_ui.lab_recipe = recipe;
        self.voice_fx_ui.lab_editing_id = editing_id;
        self.voice_fx_ui.tab = VoiceFxStudioTab::VoiceLab;
        if let Some((ed, _)) = &self.voice_fx_ui.lab_name_editor {
            ed.update(cx, |e, _| e.set_text(&name));
        }
        if self.voice_fx_ui.lab_live_audition {
            self.sync_lab_audition();
            if !self.self_deaf {
                dc_voice::prefs().processing.set_voice_fx_monitor(true);
            }
            self.sync_voice_page(cx);
        }
        cx.notify();
    }

    fn save_voicelab_recipe(&mut self, cx: &mut Context<Self>) {
        let mut recipe = self.voice_fx_ui.lab_recipe.clone();
        if let Some((ed, _)) = &self.voice_fx_ui.lab_name_editor {
            let typed = ed.read(cx).text().trim().to_owned();
            if !typed.is_empty() {
                recipe.meta.name = typed;
            }
        }
        if let Some(editing) = self.voice_fx_ui.lab_editing_id.clone() {
            recipe.meta.id = editing;
        } else {
            recipe.meta.id.clear();
        }
        recipe.meta.category = VoiceFxCategory::Custom.label().to_owned();
        let saved_id = self
            .voice_fx_ui
            .store
            .upsert_saved(recipe.clone(), "voicelab", now_ms());
        self.voice_fx_ui.lab_editing_id = Some(saved_id.clone());
        self.select_voice_fx_id(&saved_id, cx);
        self.show_toast(
            "Saved custom voice and activated it.",
            ToastIcon::Bookmark,
            cx,
        );
    }

    fn share_recipe_to_clipboard(&mut self, recipe: &VoiceFxRecipe, cx: &mut Context<Self>) {
        match encode_voice_fx_share(recipe) {
            Ok(token) => {
                cx.write_to_clipboard(ClipboardItem::new_string(token));
                self.show_toast(
                    "Voice FX share code copied to clipboard.",
                    ToastIcon::Bookmark,
                    cx,
                );
            }
            Err(err) => {
                self.show_toast(err, ToastIcon::Clock, cx);
            }
        }
    }

    fn import_voice_fx_code(&mut self, cx: &mut Context<Self>) {
        let raw = self
            .voice_fx_ui
            .import_editor
            .as_ref()
            .map(|(ed, _)| ed.read(cx).text().to_owned())
            .unwrap_or_default();
        let Some(shared) = parse_voice_fx_share(&raw) else {
            self.show_toast(
                "Invalid gravecord-vfx:v1: share code.",
                ToastIcon::Clock,
                cx,
            );
            return;
        };
        let recipe = shared.to_recipe();
        let id = self
            .voice_fx_ui
            .store
            .upsert_saved(recipe, "import", now_ms());
        if let Some((ed, _)) = &self.voice_fx_ui.import_editor {
            ed.update(cx, |e, _| e.set_text(""));
        }
        self.voice_fx_ui.import_open = false;
        self.voice_fx_ui.tab = VoiceFxStudioTab::Voices;
        self.voice_fx_ui.voices_category = VoiceFxFilterCategory::Saved;
        self.select_voice_fx_id(&id, cx);
        self.show_toast(
            "Imported voice recipe to My Voices.",
            ToastIcon::Bookmark,
            cx,
        );
    }

    pub(in crate::ui) fn apply_voice_fx_slider_ratio(
        &mut self,
        target: VoiceFxSliderTarget,
        ratio: f32,
        persist: bool,
        cx: &mut Context<Self>,
    ) {
        let r = ratio.clamp(0.0, 1.0);
        match target {
            VoiceFxSliderTarget::MasterMix => {
                self.voice_fx_ui.store.set_master_mix(r);
                if let Some(aud) = self.voice_fx_ui.audition_recipe.clone() {
                    let compiled = self.voice_fx_ui.store.compiled_with_mix(&aud);
                    dc_voice::prefs()
                        .processing
                        .set_audition_voice_fx(Some(&compiled));
                }
                if persist {
                    self.voice_fx_ui.store.save();
                }
            }
            VoiceFxSliderTarget::MonitorGain => {
                self.voice_fx_ui.store.set_monitor_gain(r * 2.0);
                if persist {
                    self.voice_fx_ui.store.save();
                }
            }
            VoiceFxSliderTarget::FocusDuckDb => {
                let mut snap = dc_voice::prefs().focus_duck.snapshot();
                snap.duck_db = lin_val(r, -6.0, -36.0).round();
                if persist {
                    crate::soundboard::device_profiles::save_and_apply_focus_voice(snap);
                } else {
                    dc_voice::prefs().focus_duck.apply(snap);
                }
            }
            VoiceFxSliderTarget::FocusClarityDb => {
                let mut snap = dc_voice::prefs().focus_duck.snapshot();
                snap.clarity_boost_db = (lin_val(r, 0.0, 4.0) * 2.0).round() / 2.0;
                if persist {
                    crate::soundboard::device_profiles::save_and_apply_focus_voice(snap);
                } else {
                    dc_voice::prefs().focus_duck.apply(snap);
                }
            }
            lab_target => {
                let p = &mut self.voice_fx_ui.lab_recipe.params;
                match lab_target {
                    VoiceFxSliderTarget::PitchSemitones => {
                        let st = (lin_val(r, -12.0, 12.0) * 2.0).round() / 2.0;
                        p.pitch_semitones = st;
                        p.pitch_enabled = st.abs() > 0.05;
                    }
                    VoiceFxSliderTarget::SpectralTilt => {
                        p.spectral_tilt_db = lin_val(r, -12.0, 12.0);
                        p.tone_enabled = true;
                    }
                    VoiceFxSliderTarget::RobotFreq => {
                        p.robot_freq_hz = lin_val(r, 40.0, 320.0);
                        p.robot_enabled = p.robot_mix > 0.01;
                    }
                    VoiceFxSliderTarget::RobotRes => {
                        p.robot_resonance = lin_val(r, 0.0, 0.92);
                        p.robot_enabled = p.robot_mix > 0.01;
                    }
                    VoiceFxSliderTarget::RobotMix => {
                        p.robot_mix = r;
                        p.robot_enabled = r > 0.01;
                    }
                    VoiceFxSliderTarget::RingFreq => {
                        p.ring_freq_hz = lin_val(r, 20.0, 900.0);
                        p.ring_enabled = p.ring_mix > 0.01;
                    }
                    VoiceFxSliderTarget::RingMix => {
                        p.ring_mix = r;
                        p.ring_enabled = r > 0.01;
                    }
                    VoiceFxSliderTarget::ModRate => {
                        p.mod_rate_hz = lin_val(r, 0.1, 8.0);
                        p.mod_enabled = p.mod_mix > 0.01;
                    }
                    VoiceFxSliderTarget::ModDepth => {
                        p.mod_depth_ms = lin_val(r, 0.2, 12.0);
                        p.mod_enabled = p.mod_mix > 0.01;
                    }
                    VoiceFxSliderTarget::ModMix => {
                        p.mod_mix = r;
                        p.mod_enabled = r > 0.01;
                    }
                    VoiceFxSliderTarget::HpfHz => {
                        let hz = lin_val(r, 0.0, 1000.0);
                        p.hpf_hz = if hz < 45.0 { 0.0 } else { hz };
                        p.tone_enabled = true;
                    }
                    VoiceFxSliderTarget::LpfHz => {
                        let hz = lin_val(r, 1200.0, 16000.0);
                        p.lpf_hz = if hz > 15500.0 { 0.0 } else { hz };
                        p.tone_enabled = true;
                    }
                    VoiceFxSliderTarget::LowShelfDb => {
                        p.low_shelf_db = lin_val(r, -12.0, 12.0);
                        p.tone_enabled = true;
                    }
                    VoiceFxSliderTarget::MidPeakDb => {
                        p.mid_peak_db = lin_val(r, -12.0, 12.0);
                        p.tone_enabled = true;
                    }
                    VoiceFxSliderTarget::HighShelfDb => {
                        p.high_shelf_db = lin_val(r, -12.0, 12.0);
                        p.tone_enabled = true;
                    }
                    VoiceFxSliderTarget::DriveAmount => {
                        p.drive_amount = r;
                        p.drive_enabled = r > 0.01 && p.drive_mix > 0.01;
                    }
                    VoiceFxSliderTarget::DriveMix => {
                        p.drive_mix = r;
                        p.drive_enabled = r > 0.01 && p.drive_amount > 0.01;
                    }
                    VoiceFxSliderTarget::CrushBits => {
                        p.crush_bits = lin_val(r, 3.0, 16.0);
                        p.crush_enabled = p.crush_mix > 0.01;
                    }
                    VoiceFxSliderTarget::CrushMix => {
                        p.crush_mix = r;
                        p.crush_enabled = r > 0.01;
                    }
                    VoiceFxSliderTarget::EchoDelayMs => {
                        p.echo_delay_ms = lin_val(r, 20.0, 450.0);
                        p.echo_enabled = p.echo_mix > 0.01;
                    }
                    VoiceFxSliderTarget::EchoFeedback => {
                        p.echo_feedback = lin_val(r, 0.0, 0.80);
                        p.echo_enabled = p.echo_mix > 0.01;
                    }
                    VoiceFxSliderTarget::EchoMix => {
                        p.echo_mix = r;
                        p.echo_enabled = r > 0.01;
                    }
                    VoiceFxSliderTarget::ReverbSize => {
                        p.reverb_size = lin_val(r, 0.2, 1.0);
                        p.reverb_enabled = p.reverb_mix > 0.01;
                    }
                    VoiceFxSliderTarget::ReverbDecay => {
                        p.reverb_decay = lin_val(r, 0.0, 0.88);
                        p.reverb_enabled = p.reverb_mix > 0.01;
                    }
                    VoiceFxSliderTarget::ReverbMix => {
                        p.reverb_mix = r;
                        p.reverb_enabled = r > 0.01;
                    }
                    VoiceFxSliderTarget::TremoloDepth => {
                        p.tremolo_depth = r;
                        p.rhythm_enabled = r > 0.01 || p.stutter_rate_hz > 0.5;
                    }
                    VoiceFxSliderTarget::StutterRate => {
                        p.stutter_rate_hz = lin_val(r, 0.0, 20.0);
                        p.stutter_depth = if p.stutter_rate_hz > 0.5 { 0.8 } else { 0.0 };
                        p.rhythm_enabled = p.tremolo_depth > 0.01 || p.stutter_rate_hz > 0.5;
                    }
                    VoiceFxSliderTarget::DryWet => {
                        p.dry_wet = r;
                    }
                    VoiceFxSliderTarget::OutputGainDb => {
                        p.output_gain_db = lin_val(r, -12.0, 12.0);
                    }
                    _ => {}
                }
                self.sync_lab_audition();
            }
        }
        cx.notify();
    }

    pub(in crate::ui) fn handle_voice_fx_drag_move(
        &mut self,
        event: &gpui::MouseMoveEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(target) = self.voice_fx_ui.active_drag else {
            return false;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.handle_voice_fx_drag_end(cx);
            return false;
        }
        let Some(bounds) = self
            .voice_fx_ui
            .slider_bounds
            .borrow()
            .get(&target)
            .copied()
        else {
            return false;
        };
        let ratio = ratio_from_bounds(event.position.x, bounds);
        self.apply_voice_fx_slider_ratio(target, ratio, false, cx);
        true
    }

    pub(in crate::ui) fn handle_voice_fx_drag_end(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(target) = self.voice_fx_ui.active_drag.take() else {
            return false;
        };
        match target {
            VoiceFxSliderTarget::MasterMix | VoiceFxSliderTarget::MonitorGain => {
                self.voice_fx_ui.store.save();
            }
            VoiceFxSliderTarget::FocusDuckDb | VoiceFxSliderTarget::FocusClarityDb => {
                let snap = dc_voice::prefs().focus_duck.snapshot();
                crate::soundboard::device_profiles::save_and_apply_focus_voice(snap);
            }
            _ => {}
        }
        cx.notify();
        true
    }

    pub(in crate::ui) fn vfx_slider(
        &self,
        id: &'static str,
        target: VoiceFxSliderTarget,
        label: &'static str,
        readout: String,
        ratio: f32,
        accent_rgb: u32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        render_generic_studio_slider(
            GenericStudioSliderProps {
                id: SharedString::from(id),
                target,
                label,
                readout,
                ratio,
                muted: false,
                accent_rgb,
                bounds_map: self.voice_fx_ui.slider_bounds.clone(),
            },
            move |this: &mut Root, next, _, cx| {
                this.apply_voice_fx_slider_ratio(target, next, true, cx);
            },
            move |this: &mut Root, t, next, _, cx| {
                this.voice_fx_ui.active_drag = Some(t);
                this.apply_voice_fx_slider_ratio(t, next, false, cx);
            },
            cx,
        )
    }

    fn vu_meter(level: f32, speech: bool, bars: usize) -> AnyElement {
        let clamped = level.clamp(0.0, 1.0);
        let active_bars = (clamped * bars as f32).round() as usize;
        div()
            .flex()
            .items_end()
            .gap(px(2.))
            .h(px(16.))
            .children((0..bars).map(|i| {
                let lit = i < active_bars || (speech && i == 0);
                let frac = (i + 1) as f32 / bars as f32;
                let bar_color = if !lit {
                    color("--background-mod-strong")
                } else if frac > 0.82 {
                    rgba(0xED42_45FF)
                } else if frac > 0.62 {
                    rgba(0xF0B2_32FF)
                } else {
                    rgba(0x23A5_5AFF)
                };
                div()
                    .w(px(3.5))
                    .h(px(5. + frac * 11.))
                    .rounded(px(2.))
                    .bg(bar_color)
            }))
            .into_any_element()
    }

    pub(in crate::ui) fn voice_fx_studio_popout(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.ensure_vfx_editors(cx);
        if !self.voice_fx_ui.catalog_fetched_once {
            self.refresh_voice_fx_catalog(cx);
        }

        let pop_w = STUDIO_WIDTH.min((self.viewport.0 - 24.).max(360.));
        let pop_h = STUDIO_HEIGHT.min((self.viewport.1 - 180.).max(380.));
        let cols = if pop_w >= 520. { 3 } else { 2 };

        let monitor_on = dc_voice::prefs().processing.voice_fx_monitor();
        let (vu_level, speech_active) = dc_voice::prefs().processing.voice_fx_meter();
        let in_call = self.call.is_some();
        let self_deaf = self.self_deaf;
        let master_bypass = self.voice_fx_ui.store.master_bypass;
        let effect_active = self.voice_fx_ui.store.is_effect_active();
        let audition_recipe = self.voice_fx_ui.audition_recipe.clone();
        let is_auditioning = audition_recipe.is_some();
        let master_mix = self.voice_fx_ui.store.master_mix;
        let monitor_gain = self.voice_fx_ui.store.monitor_gain;
        let active_tab = self.voice_fx_ui.tab;

        let (hero_emoji, hero_name, hero_tag) = if let Some(ref aud) = audition_recipe {
            (
                aud.meta.emoji.clone(),
                format!("{} (Preview)", aud.meta.name),
                summarize_recipe(aud),
            )
        } else {
            let (em, nm, _) = self.voice_fx_ui.store.active_display();
            let tag = if master_bypass {
                "Bypassed — Natural voice going out".to_owned()
            } else {
                summarize_recipe(&self.voice_fx_ui.store.active_recipe())
            };
            (em, nm, tag)
        };

        // 1. Header
        let header =
            div()
                .flex_none()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .w(px(26.))
                                .h(px(26.))
                                .rounded(px(7.))
                                .bg(rgba(0x5865_F228))
                                .border_1()
                                .border_color(rgba(0x5865_F266))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(14.))
                                .child("🎛️"),
                        )
                        .child(
                            div()
                                .text_size(px(15.))
                                .font_weight(FontWeight(700.))
                                .text_color(color("--text-strong"))
                                .child("Voice FX Studio"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .id("vfx-master-power")
                                .px(px(9.))
                                .h(px(24.))
                                .rounded(px(12.))
                                .border_1()
                                .border_color(if !master_bypass {
                                    rgba(0x23A5_5A88)
                                } else {
                                    color("--border-subtle")
                                })
                                .bg(if !master_bypass {
                                    rgba(0x23A5_5A28)
                                } else {
                                    color("--background-mod-subtle")
                                })
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .cursor_pointer()
                                .text_size(px(11.))
                                .font_weight(FontWeight(700.))
                                .text_color(if !master_bypass {
                                    rgba(0x3BA5_5DFF)
                                } else {
                                    color("--text-muted").into()
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.toggle_voice_fx_master_bypass(cx);
                                }))
                                .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(
                                    if !master_bypass {
                                        rgba(0x23A5_5AFF)
                                    } else {
                                        color("--text-muted")
                                    },
                                ))
                                .child(if !master_bypass { "ON" } else { "OFF" }),
                        )
                        .when(effect_active || is_auditioning || master_bypass, |h| {
                            h.child(
                                div()
                                    .id("vfx-reset-natural")
                                    .px(px(8.))
                                    .h(px(24.))
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(color("--border-subtle"))
                                    .bg(color("--background-mod-subtle"))
                                    .hover(|s| s.bg(color("--interactive-background-hover")))
                                    .flex()
                                    .items_center()
                                    .cursor_pointer()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight(600.))
                                    .text_color(color("--text-default"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.select_voice_fx_id(VoiceFxPreset::Off.id(), cx);
                                    }))
                                    .child("Natural (Off)"),
                            )
                        })
                        .child(
                            div()
                                .id("vfx-close-btn")
                                .w(px(24.))
                                .h(px(24.))
                                .rounded(px(6.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_size(px(14.))
                                .text_color(color("--text-muted"))
                                .hover(|s| {
                                    s.bg(color("--interactive-background-hover"))
                                        .text_color(color("--text-strong"))
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_panel_popout(cx);
                                }))
                                .child("×"),
                        ),
                );

        // 2. Active Voice Hero Card
        let hero_card = div()
            .flex_none()
            .p(px(10.))
            .rounded(px(10.))
            .border_1()
            .border_color(if is_auditioning {
                rgba(0xF0B2_3266)
            } else if effect_active {
                rgba(0x5865_F266)
            } else {
                color("--border-subtle")
            })
            .bg(if is_auditioning {
                rgba(0xF0B2_3214)
            } else if effect_active {
                rgba(0x5865_F214)
            } else {
                color("--background-mod-subtle")
            })
            .flex()
            .items_center()
            .gap(px(10.))
            .child(
                div()
                    .flex_none()
                    .w(px(38.))
                    .h(px(38.))
                    .rounded(px(10.))
                    .bg(color("--background-surface-highest"))
                    .border_1()
                    .border_color(color("--border-subtle"))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(19.))
                    .child(hero_emoji),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight(700.))
                                    .text_color(color("--text-strong"))
                                    .child(hero_name),
                            )
                            .when(is_auditioning, |row| {
                                row.child(
                                    div()
                                        .id("vfx-hero-stop-preview")
                                        .flex_none()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(rgba(0xF0B2_3233))
                                        .text_size(px(10.))
                                        .font_weight(FontWeight(700.))
                                        .text_color(rgba(0xF0B2_32FF))
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.clear_voice_fx_audition(cx);
                                        }))
                                        .child("Stop"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(color("--text-muted"))
                            .child(hero_tag),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(px(2.))
                    .child(Self::vu_meter(vu_level, speech_active, 12))
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(if speech_active {
                                rgba(0x3BA5_5DFF)
                            } else {
                                color("--text-muted").into()
                            })
                            .child(if speech_active { "LIVE" } else { "IDLE" }),
                    ),
            )
            .child(div().flex_none().w(px(132.)).child(self.vfx_slider(
                "vfx-hero-mix",
                VoiceFxSliderTarget::MasterMix,
                "Mix / Intensity",
                format!("{:.0}%", master_mix * 100.0),
                master_mix,
                if is_auditioning {
                    ACCENT_AMBER
                } else {
                    ACCENT_BRAND
                },
                cx,
            )));

        // 3. Deafen Warning Banner (when Hear Myself is requested while deafened)
        let deaf_banner = (self_deaf && monitor_on).then(|| {
            div()
                .flex_none()
                .px(px(10.))
                .py(px(6.))
                .rounded(px(8.))
                .border_1()
                .border_color(rgba(0xF0B2_3288))
                .bg(rgba(0xF0B2_321F))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight(600.))
                        .text_color(rgba(0xF0B2_32FF))
                        .child("Undeafen to hear yourself — playback is muted while deafened."),
                )
                .child(
                    div()
                        .id("vfx-undeafen-btn")
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(5.))
                        .bg(rgba(0xF0B2_32FF))
                        .text_size(px(11.))
                        .font_weight(FontWeight(700.))
                        .text_color(rgba(0x1112_14FF))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_self_deaf(cx);
                        }))
                        .child("Undeafen"),
                )
        });

        // 4. Segmented Tab Bar
        let online_count = self.voice_fx_ui.catalog.recipes.len();
        let saved_count = self.voice_fx_ui.store.saved_recipes.len();
        let tabs = div()
            .flex_none()
            .p(px(3.))
            .rounded(px(9.))
            .bg(color("--background-mod-subtle"))
            .border_1()
            .border_color(color("--border-subtle"))
            .flex()
            .gap(px(4.))
            .child(self.vfx_tab_btn(
                "vfx-tab-voices",
                format!("Voices ({})", VoiceFxPreset::ALL.len() - 1 + saved_count),
                active_tab == VoiceFxStudioTab::Voices,
                VoiceFxStudioTab::Voices,
                cx,
            ))
            .child(self.vfx_tab_btn(
                "vfx-tab-online",
                format!("Online Catalog ({online_count})"),
                active_tab == VoiceFxStudioTab::Online,
                VoiceFxStudioTab::Online,
                cx,
            ))
            .child(self.vfx_tab_btn(
                "vfx-tab-lab",
                "VoiceLab (Custom)".to_owned(),
                active_tab == VoiceFxStudioTab::VoiceLab,
                VoiceFxStudioTab::VoiceLab,
                cx,
            ));

        // 5. Active Tab Body (flex_1 + min_h_0 + overflow_hidden)
        let body = match active_tab {
            VoiceFxStudioTab::Voices => self.render_voices_tab(cols, cx),
            VoiceFxStudioTab::Online => self.render_online_tab(cx),
            VoiceFxStudioTab::VoiceLab => self.render_voicelab_tab(cx),
        };

        // 6. Sticky Bottom Footer Dock
        let engine_status = if self_deaf && monitor_on {
            ("Deafened", color("--text-feedback-warning").into())
        } else if is_auditioning && monitor_on {
            ("Auditioning · 48 kHz", rgba(0xF0B2_32FF))
        } else if in_call && monitor_on {
            ("48 kHz · Live Monitor", rgba(0x3BA5_5DFF))
        } else if in_call {
            ("48 kHz · Live Call", color("--text-muted").into())
        } else if monitor_on {
            ("48 kHz · Local Preview", rgba(0x38BD_F8FF))
        } else {
            ("48 kHz · Standby", color("--text-muted").into())
        };

        let footer = div()
            .flex_none()
            .pt(px(8.))
            .border_t_1()
            .border_color(color("--border-subtle"))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .child(
                div()
                    .id("voice-fx-hear-myself")
                    .flex_none()
                    .h(px(30.))
                    .px(px(11.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(if monitor_on && !self_deaf {
                        rgba(0x5865_F2AA)
                    } else {
                        color("--border-subtle")
                    })
                    .bg(if monitor_on && !self_deaf {
                        rgba(0x5865_F2FF)
                    } else {
                        color("--background-mod-subtle")
                    })
                    .hover(|s| {
                        if monitor_on && !self_deaf {
                            s
                        } else {
                            s.bg(color("--interactive-background-hover"))
                        }
                    })
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .font_weight(FontWeight(600.))
                    .text_color(if monitor_on && !self_deaf {
                        gpui::white()
                    } else {
                        color("--text-default").into()
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_hear_myself(cx);
                    }))
                    .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(
                        if monitor_on && !self_deaf && speech_active {
                            rgba(0x4ADE_80FF)
                        } else if monitor_on && !self_deaf {
                            rgba(0xFFFFFFB0)
                        } else {
                            color("--text-muted")
                        },
                    ))
                    .child(if monitor_on {
                        "Hear Myself: ON"
                    } else {
                        "Hear Myself: OFF"
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .max_w(px(210.))
                    .child(self.vfx_slider(
                        "vfx-monitor-gain",
                        VoiceFxSliderTarget::MonitorGain,
                        "Monitor Vol",
                        format!("{:.0}%", monitor_gain * 100.0),
                        (monitor_gain / 2.0).clamp(0.0, 1.0),
                        ACCENT_GREEN,
                        cx,
                    )),
            )
            .child(
                div()
                    .flex_none()
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .bg(color("--background-mod-subtle"))
                    .border_1()
                    .border_color(color("--border-subtle"))
                    .text_size(px(10.5))
                    .font_weight(FontWeight(600.))
                    .text_color(engine_status.1)
                    .child(engine_status.0),
            );

        div()
            .id("voice-fx-popout")
            .occlude()
            .absolute()
            .left(px(12.))
            .bottom(px(if in_call { 162. } else { 68. }))
            .w(px(pop_w))
            .h(px(pop_h))
            .p(px(12.))
            .rounded(px(12.))
            .border_1()
            .border_color(color("--border-subtle"))
            .bg(color("--background-surface-high"))
            .shadow(vec![gpui::BoxShadow {
                color: gpui::hsla(0., 0., 0., 0.36),
                offset: gpui::point(px(0.), px(8.)),
                blur_radius: px(24.),
                spread_radius: px(0.),
                inset: false,
            }])
            .overflow_hidden()
            .on_mouse_down_out(cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                if this.press_outside(crate::ui::keyboard::Layer::VoicePanelPopout, cx)
                    && event.button != MouseButton::Right
                {
                    cx.stop_propagation();
                }
            }))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(header)
            .child(hero_card)
            .children(deaf_banner)
            .child(tabs)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(body),
            )
            .child(footer)
            .into_any_element()
    }

    fn vfx_tab_btn(
        &self,
        id: &'static str,
        label: String,
        active: bool,
        target: VoiceFxStudioTab,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(SharedString::from(id))
            .flex_1()
            .min_w_0()
            .h(px(28.))
            .rounded(px(7.))
            .cursor_pointer()
            .bg(if active {
                rgba(0x5865_F2FF)
            } else {
                rgba(0x0000_0000)
            })
            .hover(move |s| {
                s.bg(if active {
                    rgba(0x5865_F2FF)
                } else {
                    color("--interactive-background-hover")
                })
            })
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(12.))
            .font_weight(if active {
                FontWeight(700.)
            } else {
                FontWeight(500.)
            })
            .text_color(if active {
                gpui::white()
            } else {
                color("--text-default").into()
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.voice_fx_ui.tab = target;
                if target == VoiceFxStudioTab::VoiceLab && this.voice_fx_ui.lab_live_audition {
                    this.sync_lab_audition();
                    if !this.self_deaf {
                        dc_voice::prefs().processing.set_voice_fx_monitor(true);
                    }
                    this.sync_voice_page(cx);
                } else if target != VoiceFxStudioTab::VoiceLab
                    && this.voice_fx_ui.audition_id.as_deref() == Some("voicelab:live")
                {
                    this.clear_voice_fx_audition_internal();
                }
                cx.notify();
            }))
            .child(label)
            .into_any_element()
    }

    fn render_voices_tab(&self, cols: usize, cx: &mut Context<Self>) -> AnyElement {
        let query = self
            .voice_fx_ui
            .voices_query(cx)
            .trim()
            .to_ascii_lowercase();
        let cat = self.voice_fx_ui.voices_category;
        let active_id = self.voice_fx_ui.store.active_id.clone();
        let audition_id = self.voice_fx_ui.audition_id.clone();
        let search_ed = self
            .voice_fx_ui
            .voices_search
            .as_ref()
            .map(|(e, _)| e.clone());

        struct CardItem {
            id: String,
            emoji: String,
            name: String,
            desc: String,
            accent_rgb: u32,
            is_saved: bool,
            is_favorite: bool,
            recipe: VoiceFxRecipe,
        }

        let mut cards: Vec<CardItem> = Vec::new();
        for saved in &self.voice_fx_ui.store.saved_recipes {
            let fav = self.voice_fx_ui.store.is_favorite(&saved.id);
            let cat_ok = match cat {
                VoiceFxFilterCategory::Favorites => fav,
                other => other.matches_recipe(&saved.recipe),
            };
            if !cat_ok {
                continue;
            }
            if !query.is_empty()
                && !saved.recipe.meta.name.to_ascii_lowercase().contains(&query)
                && !saved
                    .recipe
                    .meta
                    .category
                    .to_ascii_lowercase()
                    .contains(&query)
            {
                continue;
            }
            cards.push(CardItem {
                id: saved.id.clone(),
                emoji: saved.recipe.meta.emoji.clone(),
                name: saved.recipe.meta.name.clone(),
                desc: summarize_recipe(&saved.recipe),
                accent_rgb: parse_accent_rgb(&saved.recipe.meta.accent_color),
                is_saved: true,
                is_favorite: fav,
                recipe: saved.recipe.clone(),
            });
        }

        if cat != VoiceFxFilterCategory::Saved {
            for preset in VoiceFxPreset::ALL {
                if preset == VoiceFxPreset::Off {
                    continue;
                }
                let pid = preset.id();
                let fav = self.voice_fx_ui.store.is_favorite(pid);
                let cat_ok = match cat {
                    VoiceFxFilterCategory::Favorites => fav,
                    other => other.matches_builtin(preset),
                };
                if !cat_ok {
                    continue;
                }
                if !query.is_empty()
                    && !preset.label().to_ascii_lowercase().contains(&query)
                    && !preset.description().to_ascii_lowercase().contains(&query)
                    && !preset
                        .category()
                        .label()
                        .to_ascii_lowercase()
                        .contains(&query)
                {
                    continue;
                }
                cards.push(CardItem {
                    id: pid.to_owned(),
                    emoji: preset.emoji().to_owned(),
                    name: preset.label().to_owned(),
                    desc: preset.description().to_owned(),
                    accent_rgb: parse_accent_rgb(preset.accent_color()),
                    is_saved: false,
                    is_favorite: fav,
                    recipe: preset.recipe(),
                });
            }
        }

        let pills = div().flex_none().flex().flex_wrap().gap(px(4.)).children(
            VoiceFxFilterCategory::ALL.into_iter().map(|c| {
                let selected = cat == c;
                div()
                    .id(SharedString::from(format!("vfx-vcat-{}", c.label())))
                    .px(px(8.))
                    .h(px(22.))
                    .rounded(px(11.))
                    .cursor_pointer()
                    .border_1()
                    .border_color(if selected {
                        rgba(0x5865_F2AA)
                    } else {
                        color("--border-subtle")
                    })
                    .bg(if selected {
                        rgba(0x5865_F228)
                    } else {
                        color("--background-mod-subtle")
                    })
                    .flex()
                    .items_center()
                    .text_size(px(10.5))
                    .font_weight(if selected {
                        FontWeight(700.)
                    } else {
                        FontWeight(500.)
                    })
                    .text_color(if selected {
                        color("--text-strong")
                    } else {
                        color("--text-muted")
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.voice_fx_ui.voices_category = c;
                        cx.notify();
                    }))
                    .child(c.label())
            }),
        );

        let mut rows_ui = Vec::new();
        for chunk in cards.chunks(cols) {
            let mut row = div().flex().gap(px(7.)).w_full();
            for item in chunk {
                let is_active = active_id == item.id && !self.voice_fx_ui.store.master_bypass;
                let is_trying = audition_id.as_deref() == Some(item.id.as_str());
                let id_activate = item.id.clone();
                let id_fav = item.id.clone();
                let id_del = item.id.clone();
                let recipe_edit = item.recipe.clone();
                let editing_id = item.is_saved.then(|| item.id.clone());
                let recipe_share = item.recipe.clone();
                let accent = item.accent_rgb;
                let badge_bg = rgba(((accent & 0x00FF_FFFF) << 8) | 0x26);
                let border_col = if is_active {
                    rgba(0x5865_F2CC)
                } else if is_trying {
                    rgba(0xF0B2_32CC)
                } else {
                    color("--border-subtle")
                };
                let card_bg = if is_active {
                    rgba(0x5865_F21C)
                } else {
                    color("--background-mod-subtle")
                };
                row = row.child(
                    div()
                        .id(SharedString::from(format!("vfx-card-{}", item.id)))
                        .flex_1()
                        .min_w_0()
                        .h(px(92.))
                        .p(px(8.))
                        .rounded(px(9.))
                        .border_1()
                        .border_color(border_col)
                        .bg(card_bg)
                        .hover(|s| s.bg(color("--interactive-background-hover")))
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .justify_between()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_voice_fx_id(&id_activate, cx);
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .min_w_0()
                                .child(
                                    div()
                                        .flex_none()
                                        .w(px(26.))
                                        .h(px(26.))
                                        .rounded(px(7.))
                                        .bg(badge_bg)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(14.))
                                        .child(item.emoji.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight(700.))
                                        .text_color(color("--text-strong"))
                                        .child(item.name.clone()),
                                )
                                .when(item.is_saved, |hdr| {
                                    hdr.child(
                                        div()
                                            .flex_none()
                                            .px(px(4.))
                                            .rounded(px(3.))
                                            .bg(rgba(0x34D3_9928))
                                            .text_size(px(8.5))
                                            .font_weight(FontWeight(700.))
                                            .text_color(rgba(0x34D3_99FF))
                                            .child("SAVED"),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .line_height(px(13.))
                                .text_color(color("--text-muted"))
                                .overflow_hidden()
                                .max_h(px(26.))
                                .child(item.desc.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight(700.))
                                        .text_color(if is_active {
                                            rgba(0x8B98_FFFF)
                                        } else {
                                            color("--text-muted").into()
                                        })
                                        .child(if is_active { "ACTIVE" } else { "" }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(2.))
                                        .child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "vfx-fav-{}",
                                                    item.id
                                                )))
                                                .w(px(20.))
                                                .h(px(18.))
                                                .rounded(px(4.))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(px(11.))
                                                .text_color(if item.is_favorite {
                                                    rgba(0xF0B2_32FF)
                                                } else {
                                                    color("--text-muted").into()
                                                })
                                                .hover(|s| {
                                                    s.bg(color("--background-surface-highest"))
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.voice_fx_ui.store.toggle_favorite(&id_fav);
                                                    cx.notify();
                                                }))
                                                .child(if item.is_favorite {
                                                    "★"
                                                } else {
                                                    "☆"
                                                }),
                                        )
                                        .child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "vfx-edit-{}",
                                                    item.id
                                                )))
                                                .w(px(20.))
                                                .h(px(18.))
                                                .rounded(px(4.))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(px(10.5))
                                                .text_color(color("--text-muted"))
                                                .hover(|s| {
                                                    s.bg(color("--background-surface-highest"))
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.open_recipe_in_voicelab(
                                                        recipe_edit.clone(),
                                                        editing_id.clone(),
                                                        cx,
                                                    );
                                                }))
                                                .child("✎"),
                                        )
                                        .child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "vfx-shr-{}",
                                                    item.id
                                                )))
                                                .w(px(20.))
                                                .h(px(18.))
                                                .rounded(px(4.))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(px(10.5))
                                                .text_color(color("--text-muted"))
                                                .hover(|s| {
                                                    s.bg(color("--background-surface-highest"))
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.share_recipe_to_clipboard(
                                                        &recipe_share,
                                                        cx,
                                                    );
                                                }))
                                                .child("↗"),
                                        )
                                        .when(item.is_saved, |actions| {
                                            actions.child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "vfx-del-{}",
                                                        item.id
                                                    )))
                                                    .w(px(20.))
                                                    .h(px(18.))
                                                    .rounded(px(4.))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_size(px(10.5))
                                                    .text_color(rgba(0xED42_45CC))
                                                    .hover(|s| s.bg(rgba(0xED42_4522)))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.voice_fx_ui
                                                            .store
                                                            .remove_saved(&id_del);
                                                        cx.notify();
                                                    }))
                                                    .child("🗑"),
                                            )
                                        }),
                                ),
                        ),
                );
            }
            for _ in chunk.len()..cols {
                row = row.child(div().flex_1().min_w_0());
            }
            rows_ui.push(row);
        }

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(6.))
            .when_some(search_ed, |d, ed| {
                d.child(
                    div()
                        .flex_none()
                        .px(px(8.))
                        .h(px(30.))
                        .rounded(px(7.))
                        .bg(color("--background-mod-subtle"))
                        .border_1()
                        .border_color(color("--border-subtle"))
                        .flex()
                        .items_center()
                        .child(ed),
                )
            })
            .child(pills)
            .child(
                div()
                    .id("vfx-voices-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(7.))
                    .pr(px(2.))
                    .when(rows_ui.is_empty(), |d| {
                        d.child(
                            div()
                                .py(px(28.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(12.5))
                                .text_color(color("--text-muted"))
                                .child("No matching voices. Try Online Catalog or VoiceLab!"),
                        )
                    })
                    .children(rows_ui),
            )
            .into_any_element()
    }

    fn render_online_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let query = self
            .voice_fx_ui
            .online_query(cx)
            .trim()
            .to_ascii_lowercase();
        let cat = self.voice_fx_ui.online_category;
        let audition_id = self.voice_fx_ui.audition_id.clone();
        let status_label = self.voice_fx_ui.catalog_status.label();
        let search_ed = self
            .voice_fx_ui
            .online_search
            .as_ref()
            .map(|(e, _)| e.clone());
        let import_ed = self
            .voice_fx_ui
            .import_editor
            .as_ref()
            .map(|(e, _)| e.clone());

        let filtered: Vec<VoiceFxRecipe> = self
            .voice_fx_ui
            .catalog
            .recipes
            .iter()
            .filter(|r| cat.matches(r))
            .filter(|r| {
                if query.is_empty() {
                    return true;
                }
                r.meta.name.to_ascii_lowercase().contains(&query)
                    || r.meta.category.to_ascii_lowercase().contains(&query)
                    || r.meta
                        .tags
                        .iter()
                        .any(|t| t.to_ascii_lowercase().contains(&query))
            })
            .cloned()
            .collect();

        let top_bar = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(6.))
            .when_some(search_ed, |row, ed| {
                row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .px(px(8.))
                        .h(px(30.))
                        .rounded(px(7.))
                        .bg(color("--background-mod-subtle"))
                        .border_1()
                        .border_color(color("--border-subtle"))
                        .flex()
                        .items_center()
                        .child(ed),
                )
            })
            .child(
                div()
                    .id("vfx-online-refresh")
                    .flex_none()
                    .px(px(9.))
                    .h(px(30.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(color("--border-subtle"))
                    .bg(color("--background-mod-subtle"))
                    .hover(|s| s.bg(color("--interactive-background-hover")))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .font_weight(FontWeight(600.))
                    .text_color(color("--text-default"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.refresh_voice_fx_catalog(cx);
                    }))
                    .child("↻ Refresh"),
            )
            .child(
                div()
                    .id("vfx-online-import-toggle")
                    .flex_none()
                    .px(px(9.))
                    .h(px(30.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(color("--border-subtle"))
                    .bg(if self.voice_fx_ui.import_open {
                        rgba(0x5865_F228)
                    } else {
                        color("--background-mod-subtle")
                    })
                    .hover(|s| s.bg(color("--interactive-background-hover")))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .font_weight(FontWeight(600.))
                    .text_color(color("--text-default"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.voice_fx_ui.import_open = !this.voice_fx_ui.import_open;
                        cx.notify();
                    }))
                    .child("Import Code"),
            );

        let import_bar = self.voice_fx_ui.import_open.then(|| {
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.))
                .when_some(import_ed, |row, ed| {
                    row.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px(px(8.))
                            .h(px(28.))
                            .rounded(px(6.))
                            .bg(color("--background-mod-subtle"))
                            .border_1()
                            .border_color(rgba(0x5865_F288))
                            .flex()
                            .items_center()
                            .child(ed),
                    )
                })
                .child(
                    div()
                        .id("vfx-online-import-apply")
                        .px(px(10.))
                        .h(px(28.))
                        .rounded(px(6.))
                        .bg(rgba(0x5865_F2FF))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .font_weight(FontWeight(700.))
                        .text_color(gpui::white())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.import_voice_fx_code(cx);
                        }))
                        .child("Import"),
                )
        });

        let pills = div()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.))
            .child(div().flex().flex_wrap().gap(px(4.)).children(
                OnlineFilterCategory::ALL.into_iter().map(|c| {
                    let selected = cat == c;
                    div()
                        .id(SharedString::from(format!("vfx-ocat-{}", c.label())))
                        .px(px(8.))
                        .h(px(22.))
                        .rounded(px(11.))
                        .cursor_pointer()
                        .border_1()
                        .border_color(if selected {
                            rgba(0x5865_F2AA)
                        } else {
                            color("--border-subtle")
                        })
                        .bg(if selected {
                            rgba(0x5865_F228)
                        } else {
                            color("--background-mod-subtle")
                        })
                        .flex()
                        .items_center()
                        .text_size(px(10.5))
                        .font_weight(if selected {
                            FontWeight(700.)
                        } else {
                            FontWeight(500.)
                        })
                        .text_color(if selected {
                            color("--text-strong")
                        } else {
                            color("--text-muted")
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.voice_fx_ui.online_category = c;
                            cx.notify();
                        }))
                        .child(c.label())
                }),
            ))
            .child(
                div()
                    .flex_none()
                    .text_size(px(10.))
                    .text_color(color("--text-muted"))
                    .child(status_label),
            );

        let mut rows_ui = Vec::new();
        for chunk in filtered.chunks(2) {
            let mut row = div().flex().gap(px(7.)).w_full();
            for recipe in chunk {
                let origin_id = recipe.meta.id.clone();
                let try_key = format!("online:{origin_id}");
                let is_trying = audition_id.as_deref() == Some(try_key.as_str());
                let saved_entry = self.voice_fx_ui.store.find_saved_by_origin(&origin_id);
                let is_saved = saved_entry.is_some();
                let accent = parse_accent_rgb(&recipe.meta.accent_color);
                let badge_bg = rgba(((accent & 0x00FF_FFFF) << 8) | 0x26);
                let recipe_try = recipe.clone();
                let recipe_save = recipe.clone();
                let try_key_click = try_key.clone();
                let origin_save = origin_id.clone();
                let saved_activate_id = saved_entry.map(|s| s.id.clone());

                row =
                    row.child(
                        div()
                            .id(SharedString::from(format!("vfx-online-card-{origin_id}")))
                            .flex_1()
                            .min_w_0()
                            .p(px(9.))
                            .rounded(px(9.))
                            .border_1()
                            .border_color(if is_trying {
                                rgba(0xF0B2_32CC)
                            } else {
                                color("--border-subtle")
                            })
                            .bg(if is_trying {
                                rgba(0xF0B2_3218)
                            } else {
                                color("--background-mod-subtle")
                            })
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .flex_none()
                                            .w(px(30.))
                                            .h(px(30.))
                                            .rounded(px(8.))
                                            .bg(badge_bg)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(16.))
                                            .child(recipe.meta.emoji.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight(700.))
                                                    .text_color(color("--text-strong"))
                                                    .child(recipe.meta.name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(10.5))
                                                    .text_color(color("--text-muted"))
                                                    .child(summarize_recipe(recipe)),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("vfx-ot-{origin_id}")))
                                            .flex_1()
                                            .h(px(26.))
                                            .rounded(px(6.))
                                            .border_1()
                                            .border_color(if is_trying {
                                                rgba(0xF0B2_32CC)
                                            } else {
                                                color("--border-subtle")
                                            })
                                            .bg(if is_trying {
                                                rgba(0xF0B2_32FF)
                                            } else {
                                                color("--background-surface-highest")
                                            })
                                            .hover(|s| {
                                                if is_trying {
                                                    s
                                                } else {
                                                    s.bg(color("--interactive-background-hover"))
                                                }
                                            })
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight(700.))
                                            .text_color(if is_trying {
                                                rgba(0x1112_14FF)
                                            } else {
                                                color("--text-strong").into()
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.try_voice_fx_recipe(
                                                    try_key_click.clone(),
                                                    recipe_try.clone(),
                                                    cx,
                                                );
                                            }))
                                            .child(if is_trying {
                                                "■ Stop Try"
                                            } else {
                                                "▶ Try Live"
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("vfx-os-{origin_id}")))
                                            .flex_1()
                                            .h(px(26.))
                                            .rounded(px(6.))
                                            .bg(if is_saved {
                                                rgba(0x23A5_5A28)
                                            } else {
                                                rgba(0x5865_F2FF)
                                            })
                                            .border_1()
                                            .border_color(if is_saved {
                                                rgba(0x23A5_5A88)
                                            } else {
                                                rgba(0x5865_F2FF)
                                            })
                                            .hover(|s| {
                                                if is_saved { s.bg(rgba(0x23A5_5A40)) } else { s }
                                            })
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight(700.))
                                            .text_color(if is_saved {
                                                rgba(0x3BA5_5DFF)
                                            } else {
                                                rgba(0xFFFF_FFFF)
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(ref existing_id) = saved_activate_id {
                                                    this.select_voice_fx_id(existing_id, cx);
                                                    this.show_toast(
                                                        "Activated saved online voice.",
                                                        ToastIcon::Bookmark,
                                                        cx,
                                                    );
                                                } else {
                                                    let saved_id = this
                                                        .voice_fx_ui
                                                        .store
                                                        .upsert_saved_with_origin(
                                                            recipe_save.clone(),
                                                            "online",
                                                            Some(origin_save.clone()),
                                                            now_ms(),
                                                        );
                                                    this.select_voice_fx_id(&saved_id, cx);
                                                    this.show_toast(
                                                        "Saved & activated online voice!",
                                                        ToastIcon::Bookmark,
                                                        cx,
                                                    );
                                                }
                                            }))
                                            .child(if is_saved {
                                                "Saved ✓ · Use"
                                            } else {
                                                "+ Save"
                                            }),
                                    ),
                            ),
                    );
            }
            if chunk.len() == 1 {
                row = row.child(div().flex_1().min_w_0());
            }
            rows_ui.push(row);
        }

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(top_bar)
            .children(import_bar)
            .child(pills)
            .child(
                div()
                    .id("vfx-online-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(7.))
                    .pr(px(2.))
                    .when(rows_ui.is_empty(), |d| {
                        d.child(
                            div()
                                .py(px(28.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(12.5))
                                .text_color(color("--text-muted"))
                                .child("No catalog voices match this filter."),
                        )
                    })
                    .children(rows_ui),
            )
            .into_any_element()
    }

    fn render_voicelab_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let recipe = self.voice_fx_ui.lab_recipe.clone();
        let p = recipe.params;
        let name_ed = self
            .voice_fx_ui
            .lab_name_editor
            .as_ref()
            .map(|(e, _)| e.clone());
        let live_on = self.voice_fx_ui.lab_live_audition;

        let meta_bar = div()
            .flex_none()
            .p(px(8.))
            .rounded(px(9.))
            .border_1()
            .border_color(color("--border-subtle"))
            .bg(color("--background-mod-subtle"))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .when_some(name_ed, |row, ed| {
                        row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .px(px(8.))
                                .h(px(28.))
                                .rounded(px(6.))
                                .bg(color("--background-surface-highest"))
                                .border_1()
                                .border_color(color("--border-subtle"))
                                .flex()
                                .items_center()
                                .child(ed),
                        )
                    })
                    .child(
                        div()
                            .id("vfx-lab-live-toggle")
                            .px(px(8.))
                            .h(px(28.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(if live_on {
                                rgba(0xF0B2_32AA)
                            } else {
                                color("--border-subtle")
                            })
                            .bg(if live_on {
                                rgba(0xF0B2_3228)
                            } else {
                                color("--background-surface-highest")
                            })
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .text_size(px(11.))
                            .font_weight(FontWeight(700.))
                            .text_color(if live_on {
                                rgba(0xF0B2_32FF)
                            } else {
                                color("--text-muted").into()
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.voice_fx_ui.lab_live_audition =
                                    !this.voice_fx_ui.lab_live_audition;
                                if this.voice_fx_ui.lab_live_audition {
                                    this.sync_lab_audition();
                                    if !this.self_deaf {
                                        dc_voice::prefs().processing.set_voice_fx_monitor(true);
                                    }
                                    this.sync_voice_page(cx);
                                } else {
                                    this.clear_voice_fx_audition_internal();
                                }
                                cx.notify();
                            }))
                            .child(if live_on { "● Live Try" } else { "Live Try" }),
                    )
                    .child(
                        div()
                            .id("vfx-lab-save")
                            .px(px(10.))
                            .h(px(28.))
                            .rounded(px(6.))
                            .bg(rgba(0x5865_F2FF))
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .font_weight(FontWeight(700.))
                            .text_color(gpui::white())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.save_voicelab_recipe(cx);
                            }))
                            .child("Save"),
                    )
                    .child(
                        div()
                            .id("vfx-lab-share")
                            .px(px(8.))
                            .h(px(28.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(color("--border-subtle"))
                            .bg(color("--background-surface-highest"))
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .text_size(px(11.))
                            .font_weight(FontWeight(600.))
                            .text_color(color("--text-default"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let r = this.voice_fx_ui.lab_recipe.clone();
                                this.share_recipe_to_clipboard(&r, cx);
                            }))
                            .child("Share"),
                    )
                    .child(
                        div()
                            .id("vfx-lab-reset")
                            .px(px(8.))
                            .h(px(28.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(color("--border-subtle"))
                            .bg(color("--background-surface-highest"))
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .text_size(px(11.))
                            .font_weight(FontWeight(600.))
                            .text_color(color("--text-muted"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.voice_fx_ui.lab_recipe.params =
                                    dc_voice::voice_fx::VoiceFxParams::default();
                                this.voice_fx_ui.lab_editing_id = None;
                                this.sync_lab_audition();
                                cx.notify();
                            }))
                            .child("Reset"),
                    ),
            )
            .child(div().flex().items_center().gap(px(4.)).children(
                VOICELAB_EMOJIS.into_iter().map(|em| {
                    let selected = recipe.meta.emoji == em;
                    div()
                        .id(SharedString::from(format!("vfx-lab-em-{em}")))
                        .w(px(26.))
                        .h(px(24.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .bg(if selected {
                            rgba(0x5865_F233)
                        } else {
                            rgba(0x0000_0000)
                        })
                        .border_1()
                        .border_color(if selected {
                            rgba(0x5865_F2AA)
                        } else {
                            rgba(0x0000_0000)
                        })
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(13.))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.voice_fx_ui.lab_recipe.meta.emoji = em.to_owned();
                            cx.notify();
                        }))
                        .child(em)
                }),
            ));

        let rack_card = |title: &'static str, accent: u32, rows: Vec<AnyElement>| {
            div()
                .p(px(9.))
                .rounded(px(9.))
                .border_1()
                .border_color(color("--border-subtle"))
                .bg(color("--background-mod-subtle"))
                .flex()
                .flex_col()
                .gap(px(5.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .w(px(6.))
                                .h(px(6.))
                                .rounded_full()
                                .bg(rgba(((accent & 0x00FF_FFFF) << 8) | 0xFF)),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight(700.))
                                .text_color(color("--text-strong"))
                                .child(title),
                        ),
                )
                .children(rows)
        };

        let row_pair = |a: AnyElement, b: AnyElement| {
            div()
                .flex()
                .gap(px(10.))
                .w_full()
                .child(div().flex_1().min_w_0().child(a))
                .child(div().flex_1().min_w_0().child(b))
                .into_any_element()
        };

        let row_triple = |a: AnyElement, b: AnyElement, c: AnyElement| {
            div()
                .flex()
                .gap(px(8.))
                .w_full()
                .child(div().flex_1().min_w_0().child(a))
                .child(div().flex_1().min_w_0().child(b))
                .child(div().flex_1().min_w_0().child(c))
                .into_any_element()
        };

        let pitch_card = rack_card(
            "Pitch & Formant",
            ACCENT_AMBER,
            vec![row_pair(
                self.vfx_slider(
                    "lab-pitch",
                    VoiceFxSliderTarget::PitchSemitones,
                    "Pitch Shift",
                    format!("{:+.1} st", p.pitch_semitones),
                    lin_ratio(p.pitch_semitones, -12.0, 12.0),
                    ACCENT_AMBER,
                    cx,
                ),
                self.vfx_slider(
                    "lab-tilt",
                    VoiceFxSliderTarget::SpectralTilt,
                    "Brightness / Tilt",
                    format!("{:+.1} dB", p.spectral_tilt_db),
                    lin_ratio(p.spectral_tilt_db, -12.0, 12.0),
                    ACCENT_AMBER,
                    cx,
                ),
            )],
        );

        let mod_card = rack_card(
            "Modulation & Robot",
            ACCENT_CYAN,
            vec![
                row_triple(
                    self.vfx_slider(
                        "lab-robot-freq",
                        VoiceFxSliderTarget::RobotFreq,
                        "Robot Freq",
                        format!("{:.0} Hz", p.robot_freq_hz),
                        lin_ratio(p.robot_freq_hz, 40.0, 320.0),
                        ACCENT_CYAN,
                        cx,
                    ),
                    self.vfx_slider(
                        "lab-robot-res",
                        VoiceFxSliderTarget::RobotRes,
                        "Robot Res",
                        format!("{:.0}%", p.robot_resonance * 100.0),
                        lin_ratio(p.robot_resonance, 0.0, 0.92),
                        ACCENT_CYAN,
                        cx,
                    ),
                    self.vfx_slider(
                        "lab-robot-mix",
                        VoiceFxSliderTarget::RobotMix,
                        "Robot Mix",
                        format!("{:.0}%", p.robot_mix * 100.0),
                        p.robot_mix,
                        ACCENT_CYAN,
                        cx,
                    ),
                ),
                row_pair(
                    self.vfx_slider(
                        "lab-ring-freq",
                        VoiceFxSliderTarget::RingFreq,
                        "Ring Mod Freq",
                        format!("{:.0} Hz", p.ring_freq_hz),
                        lin_ratio(p.ring_freq_hz, 20.0, 900.0),
                        ACCENT_CYAN,
                        cx,
                    ),
                    self.vfx_slider(
                        "lab-ring-mix",
                        VoiceFxSliderTarget::RingMix,
                        "Ring Mod Mix",
                        format!("{:.0}%", p.ring_mix * 100.0),
                        p.ring_mix,
                        ACCENT_CYAN,
                        cx,
                    ),
                ),
                row_triple(
                    self.vfx_slider(
                        "lab-mod-rate",
                        VoiceFxSliderTarget::ModRate,
                        "Chorus Rate",
                        format!("{:.1} Hz", p.mod_rate_hz),
                        lin_ratio(p.mod_rate_hz, 0.1, 8.0),
                        ACCENT_CYAN,
                        cx,
                    ),
                    self.vfx_slider(
                        "lab-mod-depth",
                        VoiceFxSliderTarget::ModDepth,
                        "Chorus Depth",
                        format!("{:.1} ms", p.mod_depth_ms),
                        lin_ratio(p.mod_depth_ms, 0.2, 12.0),
                        ACCENT_CYAN,
                        cx,
                    ),
                    self.vfx_slider(
                        "lab-mod-mix",
                        VoiceFxSliderTarget::ModMix,
                        "Chorus Mix",
                        format!("{:.0}%", p.mod_mix * 100.0),
                        p.mod_mix,
                        ACCENT_CYAN,
                        cx,
                    ),
                ),
            ],
        );

        let eq_card = rack_card(
            "Tone, Radio EQ & Grit",
            ACCENT_ROSE,
            vec![
                row_pair(
                    self.vfx_slider(
                        "lab-hpf",
                        VoiceFxSliderTarget::HpfHz,
                        "High-Pass",
                        if p.hpf_hz <= 1.0 {
                            "Off".to_owned()
                        } else {
                            format!("{:.0} Hz", p.hpf_hz)
                        },
                        lin_ratio(p.hpf_hz, 0.0, 1000.0),
                        ACCENT_ROSE,
                        cx,
                    ),
                    self.vfx_slider(
                        "lab-lpf",
                        VoiceFxSliderTarget::LpfHz,
                        "Low-Pass",
                        if p.lpf_hz <= 1.0 {
                            "Off".to_owned()
                        } else {
                            format!("{:.0} Hz", p.lpf_hz)
                        },
                        if p.lpf_hz <= 1.0 {
                            1.0
                        } else {
                            lin_ratio(p.lpf_hz, 1200.0, 16000.0)
                        },
                        ACCENT_ROSE,
                        cx,
                    ),
                ),
                row_triple(
                    self.vfx_slider(
                        "lab-low",
                        VoiceFxSliderTarget::LowShelfDb,
                        "Bass",
                        format!("{:+.1} dB", p.low_shelf_db),
                        lin_ratio(p.low_shelf_db, -12.0, 12.0),
                        ACCENT_ROSE,
                        cx,
                    ),
                    self.vfx_slider(
                        "lab-mid",
                        VoiceFxSliderTarget::MidPeakDb,
                        "Mid Peak",
                        format!("{:+.1} dB", p.mid_peak_db),
                        lin_ratio(p.mid_peak_db, -12.0, 12.0),
                        ACCENT_ROSE,
                        cx,
                    ),
                    self.vfx_slider(
                        "lab-high",
                        VoiceFxSliderTarget::HighShelfDb,
                        "Treble",
                        format!("{:+.1} dB", p.high_shelf_db),
                        lin_ratio(p.high_shelf_db, -12.0, 12.0),
                        ACCENT_ROSE,
                        cx,
                    ),
                ),
                row_pair(
                    self.vfx_slider(
                        "lab-drive-amt",
                        VoiceFxSliderTarget::DriveAmount,
                        "Drive Amt",
                        format!("{:.0}%", p.drive_amount * 100.0),
                        p.drive_amount,
                        ACCENT_ROSE,
                        cx,
                    ),
                    self.vfx_slider(
                        "lab-drive-mix",
                        VoiceFxSliderTarget::DriveMix,
                        "Drive Mix",
                        format!("{:.0}%", p.drive_mix * 100.0),
                        p.drive_mix,
                        ACCENT_ROSE,
                        cx,
                    ),
                ),
                row_pair(
                    self.vfx_slider(
                        "lab-crush-bits",
                        VoiceFxSliderTarget::CrushBits,
                        "Bitcrush Bits",
                        format!("{:.0}-bit", p.crush_bits),
                        lin_ratio(p.crush_bits, 3.0, 16.0),
                        ACCENT_ROSE,
                        cx,
                    ),
                    self.vfx_slider(
                        "lab-crush-mix",
                        VoiceFxSliderTarget::CrushMix,
                        "Bitcrush Mix",
                        format!("{:.0}%", p.crush_mix * 100.0),
                        p.crush_mix,
                        ACCENT_ROSE,
                        cx,
                    ),
                ),
            ],
        );

        let space_card = rack_card(
            "Space & Echo",
            ACCENT_PURPLE,
            vec![
                row_triple(
                    self.vfx_slider(
                        "lab-echo-ms",
                        VoiceFxSliderTarget::EchoDelayMs,
                        "Echo Delay",
                        format!("{:.0} ms", p.echo_delay_ms),
                        lin_ratio(p.echo_delay_ms, 20.0, 450.0),
                        ACCENT_PURPLE,
                        cx,
                    ),
                    self.vfx_slider(
                        "lab-echo-fb",
                        VoiceFxSliderTarget::EchoFeedback,
                        "Echo Feedback",
                        format!("{:.0}%", p.echo_feedback * 100.0),
                        lin_ratio(p.echo_feedback, 0.0, 0.80),
                        ACCENT_PURPLE,
                        cx,
                    ),
                    self.vfx_slider(
                        "lab-echo-mix",
                        VoiceFxSliderTarget::EchoMix,
                        "Echo Mix",
                        format!("{:.0}%", p.echo_mix * 100.0),
                        p.echo_mix,
                        ACCENT_PURPLE,
                        cx,
                    ),
                ),
                row_triple(
                    self.vfx_slider(
                        "lab-rev-size",
                        VoiceFxSliderTarget::ReverbSize,
                        "Reverb Size",
                        format!("{:.0}%", p.reverb_size * 100.0),
                        lin_ratio(p.reverb_size, 0.2, 1.0),
                        ACCENT_PURPLE,
                        cx,
                    ),
                    self.vfx_slider(
                        "lab-rev-decay",
                        VoiceFxSliderTarget::ReverbDecay,
                        "Reverb Decay",
                        format!("{:.0}%", p.reverb_decay * 100.0),
                        lin_ratio(p.reverb_decay, 0.0, 0.88),
                        ACCENT_PURPLE,
                        cx,
                    ),
                    self.vfx_slider(
                        "lab-rev-mix",
                        VoiceFxSliderTarget::ReverbMix,
                        "Reverb Mix",
                        format!("{:.0}%", p.reverb_mix * 100.0),
                        p.reverb_mix,
                        ACCENT_PURPLE,
                        cx,
                    ),
                ),
            ],
        );

        let out_card = rack_card(
            "Rhythm & Output Mix",
            ACCENT_GREEN,
            vec![
                row_pair(
                    self.vfx_slider(
                        "lab-trem",
                        VoiceFxSliderTarget::TremoloDepth,
                        "Tremolo",
                        format!("{:.0}%", p.tremolo_depth * 100.0),
                        p.tremolo_depth,
                        ACCENT_GREEN,
                        cx,
                    ),
                    self.vfx_slider(
                        "lab-stutter",
                        VoiceFxSliderTarget::StutterRate,
                        "Stutter Rate",
                        if p.stutter_rate_hz <= 0.5 {
                            "Off".to_owned()
                        } else {
                            format!("{:.0} Hz", p.stutter_rate_hz)
                        },
                        lin_ratio(p.stutter_rate_hz, 0.0, 20.0),
                        ACCENT_GREEN,
                        cx,
                    ),
                ),
                row_pair(
                    self.vfx_slider(
                        "lab-drywet",
                        VoiceFxSliderTarget::DryWet,
                        "Dry / Wet",
                        format!("{:.0}%", p.dry_wet * 100.0),
                        p.dry_wet,
                        ACCENT_GREEN,
                        cx,
                    ),
                    self.vfx_slider(
                        "lab-gain",
                        VoiceFxSliderTarget::OutputGainDb,
                        "Output Gain",
                        format!("{:+.1} dB", p.output_gain_db),
                        lin_ratio(p.output_gain_db, -12.0, 12.0),
                        ACCENT_GREEN,
                        cx,
                    ),
                ),
            ],
        );

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(meta_bar)
            .child(
                div()
                    .id("vfx-lab-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(7.))
                    .pr(px(2.))
                    .child(pitch_card)
                    .child(mod_card)
                    .child(eq_card)
                    .child(space_card)
                    .child(out_card),
            )
            .into_any_element()
    }
}
