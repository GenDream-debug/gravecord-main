//! UI state for the Voice FX Studio popout (Voices, Online Catalog, VoiceLab) and Focus Voice popover.

use crate::editor::Editor;
use crate::ui::soundboard::slider::GenericSliderBoundsMap;
use crate::voice_fx::VoiceFxStore;
use crate::voice_fx::catalog::{CatalogSnapshot, CatalogStatus};
use dc_voice::voice_fx::{VoiceFxCategory, VoiceFxPreset, VoiceFxRecipe};
use gpui::{Entity, Subscription};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum VoiceFxStudioTab {
    #[default]
    Voices,
    Online,
    VoiceLab,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum VoiceFxFilterCategory {
    #[default]
    All,
    Favorites,
    Saved,
    Pitch,
    SciFi,
    Radio,
    Studio,
    Character,
    Reverb,
}

impl VoiceFxFilterCategory {
    pub const ALL: [Self; 9] = [
        Self::All,
        Self::Favorites,
        Self::Saved,
        Self::Pitch,
        Self::SciFi,
        Self::Radio,
        Self::Studio,
        Self::Character,
        Self::Reverb,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Favorites => "Favorites",
            Self::Saved => "Saved",
            Self::Pitch => "Pitch",
            Self::SciFi => "Sci-Fi",
            Self::Radio => "Radio",
            Self::Studio => "Studio",
            Self::Character => "Character",
            Self::Reverb => "Reverb",
        }
    }

    pub fn matches_builtin(self, p: VoiceFxPreset) -> bool {
        if p == VoiceFxPreset::Off {
            return matches!(self, Self::All);
        }
        match self {
            Self::All => true,
            Self::Favorites | Self::Saved => false,
            Self::Pitch => p.params().pitch_enabled && p.params().pitch_semitones.abs() > 0.05,
            Self::SciFi => p.category() == VoiceFxCategory::SciFiRobot,
            Self::Radio => p.category() == VoiceFxCategory::BroadcastRetro,
            Self::Studio => matches!(
                p,
                VoiceFxPreset::StudioWarmth
                    | VoiceFxPreset::BroadcastBass
                    | VoiceFxPreset::Broadcast1940s
            ),
            Self::Character => p.category() == VoiceFxCategory::CharacterFun,
            Self::Reverb => {
                let pr = p.params();
                (pr.reverb_enabled && pr.reverb_mix > 0.05)
                    || (pr.echo_enabled && pr.echo_mix > 0.05)
            }
        }
    }

    pub fn matches_recipe(self, r: &VoiceFxRecipe) -> bool {
        let p = &r.params;
        let cat = VoiceFxCategory::from_str_lossy(&r.meta.category);
        match self {
            Self::All | Self::Saved => true,
            Self::Favorites => false,
            Self::Pitch => p.pitch_enabled && p.pitch_semitones.abs() > 0.05,
            Self::SciFi => cat == VoiceFxCategory::SciFiRobot,
            Self::Radio => cat == VoiceFxCategory::BroadcastRetro,
            Self::Studio => cat == VoiceFxCategory::SpaceStudio,
            Self::Character => cat == VoiceFxCategory::CharacterFun,
            Self::Reverb => {
                (p.reverb_enabled && p.reverb_mix > 0.05) || (p.echo_enabled && p.echo_mix > 0.05)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum OnlineFilterCategory {
    #[default]
    All,
    CharacterFun,
    SciFiRobot,
    BroadcastRetro,
    SpaceStudio,
}

impl OnlineFilterCategory {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::CharacterFun,
        Self::SciFiRobot,
        Self::BroadcastRetro,
        Self::SpaceStudio,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::CharacterFun => "Character",
            Self::SciFiRobot => "Sci-Fi",
            Self::BroadcastRetro => "Radio",
            Self::SpaceStudio => "Studio & Space",
        }
    }

    pub fn matches(self, r: &VoiceFxRecipe) -> bool {
        let cat = VoiceFxCategory::from_str_lossy(&r.meta.category);
        match self {
            Self::All => true,
            Self::CharacterFun => cat == VoiceFxCategory::CharacterFun,
            Self::SciFiRobot => cat == VoiceFxCategory::SciFiRobot,
            Self::BroadcastRetro => cat == VoiceFxCategory::BroadcastRetro,
            Self::SpaceStudio => cat == VoiceFxCategory::SpaceStudio,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum VoiceFxSliderTarget {
    MasterMix,
    MonitorGain,
    FocusDuckDb,
    FocusClarityDb,
    // VoiceLab DSP rack
    PitchSemitones,
    SpectralTilt,
    RobotFreq,
    RobotRes,
    RobotMix,
    RingFreq,
    RingMix,
    ModRate,
    ModDepth,
    ModMix,
    HpfHz,
    LpfHz,
    LowShelfDb,
    MidPeakDb,
    HighShelfDb,
    DriveAmount,
    DriveMix,
    CrushBits,
    CrushMix,
    EchoDelayMs,
    EchoFeedback,
    EchoMix,
    ReverbSize,
    ReverbDecay,
    ReverbMix,
    TremoloDepth,
    StutterRate,
    DryWet,
    OutputGainDb,
}

pub(crate) const VOICELAB_EMOJIS: [&str; 12] = [
    "🎛️", "🤖", "😈", "👽", "📻", "🎤", "✨", "🔥", "🌊", "👻", "🦾", "🎧",
];

pub(crate) struct VoiceFxUiState {
    pub store: VoiceFxStore,
    pub catalog: CatalogSnapshot,
    pub catalog_status: CatalogStatus,
    pub catalog_fetched_once: bool,
    pub tab: VoiceFxStudioTab,
    pub voices_category: VoiceFxFilterCategory,
    pub online_category: OnlineFilterCategory,
    pub audition_id: Option<String>,
    pub audition_recipe: Option<VoiceFxRecipe>,
    pub lab_recipe: VoiceFxRecipe,
    pub lab_editing_id: Option<String>,
    pub lab_live_audition: bool,
    pub import_open: bool,
    pub voices_search: Option<(Entity<Editor>, Subscription)>,
    pub online_search: Option<(Entity<Editor>, Subscription)>,
    pub lab_name_editor: Option<(Entity<Editor>, Subscription)>,
    pub import_editor: Option<(Entity<Editor>, Subscription)>,
    pub active_drag: Option<VoiceFxSliderTarget>,
    pub slider_bounds: GenericSliderBoundsMap<VoiceFxSliderTarget>,
    pub last_focus_ducking: bool,
}

impl VoiceFxUiState {
    pub fn new() -> Self {
        let store = VoiceFxStore::load();
        store.sync_to_audio();
        let (catalog, catalog_status) = match crate::voice_fx::catalog::load_cached_catalog() {
            Some(cached) => (cached, CatalogStatus::Cached),
            None => (
                crate::voice_fx::catalog::load_embedded_catalog(),
                CatalogStatus::OfflineFallback,
            ),
        };
        let mut lab_recipe = VoiceFxPreset::Robot.recipe();
        lab_recipe.meta.id.clear();
        lab_recipe.meta.name = "My Custom Voice".to_owned();
        lab_recipe.meta.emoji = "🎛️".to_owned();
        lab_recipe.meta.category = VoiceFxCategory::Custom.label().to_owned();
        Self {
            store,
            catalog,
            catalog_status,
            catalog_fetched_once: false,
            tab: VoiceFxStudioTab::Voices,
            voices_category: VoiceFxFilterCategory::All,
            online_category: OnlineFilterCategory::All,
            audition_id: None,
            audition_recipe: None,
            lab_recipe,
            lab_editing_id: None,
            lab_live_audition: true,
            import_open: false,
            voices_search: None,
            online_search: None,
            lab_name_editor: None,
            import_editor: None,
            active_drag: None,
            slider_bounds: Rc::new(RefCell::new(HashMap::new())),
            last_focus_ducking: false,
        }
    }

    pub fn voices_query(&self, cx: &gpui::App) -> String {
        self.voices_search
            .as_ref()
            .map(|(ed, _)| ed.read(cx).text().to_owned())
            .unwrap_or_default()
    }

    pub fn online_query(&self, cx: &gpui::App) -> String {
        self.online_search
            .as_ref()
            .map(|(ed, _)| ed.read(cx).text().to_owned())
            .unwrap_or_default()
    }
}
