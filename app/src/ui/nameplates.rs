//! Member nameplate artwork, timed playback and masks: modules 214881/351952 and AFi54G styles.
use super::{
    Root,
    nameplate_animation::{self, Playback, StoredFrame},
    theme,
};
use crate::parity::Parity;
use dc_state::{Id, User};
use gpui::{
    AnyElement, Context, Corners, EntityId, IntoElement, RenderImage, Window, canvas, div,
    prelude::*, px,
};
use image::{Rgba, RgbaImage};
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

type Clip = nameplate_animation::Clip<StoredFrame>;

pub(super) const ANIMATION_PREFIX: &str = "nameplate-animation:";

/// The decoded clips kept at once (baseline; runtime uses `crate::hardware::budgets().nameplate_clip_bytes`).
#[cfg_attr(not(test), allow(dead_code))]
const CLIP_BUDGET: usize = 24 * 1024 * 1024;
/// Maximum total bytes of composed animated `RenderImage` frames (baseline; runtime uses `crate::hardware::budgets().nameplate_composed_bytes`).
#[cfg_attr(not(test), allow(dead_code))]
const COMPOSED_BUDGET: usize = 24 * 1024 * 1024;

/// The user slot ID reserved for the bottom-left account panel nameplate in legacy test shims.
const ACCOUNT_PANEL_SLOT: Id = u64::MAX;

/// Which UI surface owns a painted nameplate slot so concurrent views for the same user
/// (e.g. Member List + Sidebar Voice Row + Bottom-Left Account Panel at 1920x1080) never overwrite
/// each other's composed textures, specs, or heights.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Surface {
    MemberList,
    VoiceRow,
    VoicePopout,
    Channel,
    Account,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) struct Slot {
    pub(super) user: Id,
    pub(super) surface: Surface,
}

impl Slot {
    pub(super) const fn new(user: Id, surface: Surface) -> Self {
        Self { user, surface }
    }

    pub(super) const fn account(user: Id) -> Self {
        Self::new(user, Surface::Account)
    }

    pub(super) const fn member(user: Id) -> Self {
        Self::new(user, Surface::MemberList)
    }

    #[cfg(test)]
    pub(super) const fn from_legacy_id(id: Id) -> Self {
        if id == ACCOUNT_PANEL_SLOT {
            Self::account(ACCOUNT_PANEL_SLOT)
        } else {
            Self::member(id)
        }
    }
}

/// Where the nameplate is placed (module 88686 / 351952).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Placement {
    MemberList,
    VoiceRow,
    VoicePopout,
    Channel,
    Account { light: bool },
}

impl Placement {
    const fn surface(self) -> Surface {
        match self {
            Self::MemberList => Surface::MemberList,
            Self::VoiceRow => Surface::VoiceRow,
            Self::VoicePopout => Surface::VoicePopout,
            Self::Channel => Surface::Channel,
            Self::Account { .. } => Surface::Account,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Spec {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) mask_start: u32,
    pub(super) scale: u32,
    pub(super) tint: Option<u32>,
    pub(super) hovered: bool,
    pub(super) selected: bool,
    pub(super) placement: Placement,
}

/// Composed animated `RenderImage` frames for one playing user nameplate at a fixed `Spec`.
struct ComposedPlate {
    sku: Id,
    clip_gen: u64,
    spec: Spec,
    painted: Option<usize>,
    frames: HashMap<usize, Arc<RenderImage>>,
    bytes: usize,
}

pub(super) struct Cache {
    epoch: Instant,
    decoded: HashMap<Id, Option<Arc<RgbaImage>>>,
    frames: HashMap<Slot, CachedFrame>,
    /// Composed animated frames cached per `(user, surface)` slot so looping avoids per-tick pixel composition and atlas churn.
    composed: HashMap<Slot, ComposedPlate>,
    /// Last rendered physical height per `(user, surface)` slot so multi-surface plates never overwrite each other's height.
    slot_heights: HashMap<Slot, (Id, u32)>,
    /// Height requested for each decoded/in-flight SKU so a background upgrade runs at most once per height change.
    clip_requested_heights: HashMap<Id, u32>,
    /// Incremented whenever `animations[sku]` changes so `composed` frames re-compose from the upgraded clip.
    clip_gen: HashMap<Id, u64>,
    /// When each cached frame was last painted.
    touched: HashMap<Slot, Instant>,
    encoded: HashMap<Id, Arc<Vec<u8>>>,
    animations: HashMap<Id, Option<Arc<Clip>>>,
    decoding: HashSet<Id>,
    clocks: HashMap<Slot, (Id, Playback)>,
    frozen: HashMap<Slot, (Id, usize, Arc<StoredFrame>)>,
    deadline: Option<Instant>,
    generation: u64,
    retired_frames: u64,
    #[cfg(feature = "capture")]
    refilled: u64,
    #[cfg(feature = "capture")]
    unrecovered: u64,
    /// The slots whose plate was painted on screen since the last `prepare`.
    seen: HashSet<Slot>,
    /// Those of the frame before: the plates on screen, which alone may play.
    visible: HashSet<Slot>,
    /// Clips left still for want of room in `CLIP_BUDGET`, until the set of playing plates changes.
    over_budget: HashSet<Id>,
    active_skus: Vec<Id>,
    /// The view each slot was last painted in, so a tick redraws only those views (`None`: not known).
    drawn_in: HashMap<Slot, Option<EntityId>>,
    /// The plates playing after the last `prepare`.
    playing: Vec<Slot>,
    /// The plates that may play after the last `prepare` (on screen, hovered or selected, their clip in budget):
    /// the only ones whose frames `prepare` keeps in `composed`.
    active: HashSet<Slot>,
    /// Frames of the playing clips already scaled to a plate's height, by sku, frame index and height: a clip
    /// loops, and scaling a frame of the file's size down is most of what painting a plate costs.
    scaled: HashMap<(Id, usize, u32), RgbaImage>,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            epoch: super::gif_tiles::shared_epoch(),
            decoded: HashMap::new(),
            frames: HashMap::new(),
            composed: HashMap::new(),
            slot_heights: HashMap::new(),
            clip_requested_heights: HashMap::new(),
            clip_gen: HashMap::new(),
            touched: HashMap::new(),
            encoded: HashMap::new(),
            animations: HashMap::new(),
            decoding: HashSet::new(),
            clocks: HashMap::new(),
            frozen: HashMap::new(),
            deadline: None,
            generation: 0,
            retired_frames: 0,
            #[cfg(feature = "capture")]
            refilled: 0,
            #[cfg(feature = "capture")]
            unrecovered: 0,
            seen: HashSet::new(),
            visible: HashSet::new(),
            over_budget: HashSet::new(),
            active_skus: Vec::new(),
            drawn_in: HashMap::new(),
            playing: Vec::new(),
            active: HashSet::new(),
            scaled: HashMap::new(),
        }
    }
}

struct CachedFrame {
    sku: Id,
    spec: Spec,
    index: Option<usize>,
    image: Arc<RenderImage>,
}
struct Frame {
    image: Arc<RenderImage>,
    retired: Option<Arc<RenderImage>>,
    retired_extra: Vec<Arc<RenderImage>>,
    /// The plate was not on screen in the frame before: the main view prepares again, so it may start playing.
    newly_seen: bool,
}
#[derive(Default)]
pub(super) struct Preparation {
    pub(super) decode: Vec<(Id, Arc<Vec<u8>>, u32)>,
    pub(super) fetch: Vec<Id>,
    pub(super) retired: Vec<Arc<RenderImage>>,
    pub(super) forgotten: Vec<Id>,
    pub(super) deadline: Option<Instant>,
}

impl Cache {
    pub(super) fn next_deadline(&self) -> Option<Instant> {
        self.deadline
    }

    pub(super) fn active_skus(&self) -> impl Iterator<Item = Id> + '_ {
        self.frames
            .values()
            .map(|frame| frame.sku)
            .chain(self.composed.values().map(|plate| plate.sku))
    }

    fn composed_bytes(&self) -> usize {
        self.composed.values().map(|plate| plate.bytes).sum()
    }

    fn wanted_height_for_sku(&self, sku: Id) -> Option<u32> {
        self.slot_heights
            .iter()
            .filter(|&(slot, &(slot_sku, height))| {
                slot_sku == sku && height > 0 && self.visible.contains(&slot)
            })
            .map(|(_, &(_, height))| height)
            .max()
            .or_else(|| {
                self.slot_heights
                    .values()
                    .filter(|&&(slot_sku, height)| slot_sku == sku && height > 0)
                    .map(|&(_, height)| height)
                    .max()
            })
    }

    fn views_for_sku(&self, sku: Id) -> Vec<EntityId> {
        let mut views = Vec::new();
        for (slot, (slot_sku, _)) in &self.slot_heights {
            if *slot_sku == sku
                && let Some(Some(view)) = self.drawn_in.get(slot)
                && !views.contains(view)
            {
                views.push(*view);
            }
        }
        views
    }

    /// Suspends playing nameplates when the window has been covered/hidden for `HIDDEN_DETACH_AFTER`.
    /// Preserves each `(user, surface)` slot's last painted frame in `frames` so resuming never blinks.
    fn suspend_if_idle(&mut self, now: Instant) -> Vec<Arc<RenderImage>> {
        if self.touched.values().any(|at| {
            now.saturating_duration_since(*at) < super::memory_release::HIDDEN_DETACH_AFTER
        }) {
            return Vec::new();
        }
        self.generation = self.generation.wrapping_add(1);
        self.deadline = None;
        for (_, clock) in self.clocks.values_mut() {
            clock.suspend();
        }
        self.active.clear();
        self.playing.clear();
        self.animations.retain(|_, clip| clip.is_none());
        self.decoded.clear();
        self.scaled.clear();
        let mut retired = Vec::new();
        for (slot, mut plate) in self.composed.drain() {
            if let Some(index) = plate.painted
                && let Some(image) = plate.frames.remove(&index)
            {
                let still = CachedFrame {
                    sku: plate.sku,
                    spec: plate.spec,
                    index: Some(index),
                    image,
                };
                if let Some(old) = self.frames.insert(slot, still) {
                    retired.push(old.image);
                }
            }
            retired.extend(plate.frames.into_values());
        }
        self.retired_frames += retired.len() as u64;
        retired
    }

    /// `reused`: the region views that were not built in the frame before. A plate in one was not painted, but its
    /// last picture is still on screen (gpui reused the view's frame): it stays visible and in use.
    fn prepare_slots(
        &mut self,
        active: &[(Slot, Id, bool)],
        members: &[(Slot, Id)],
        reused: &HashSet<EntityId>,
    ) -> Preparation {
        self.prepare_slots_at(active, members, reused, Instant::now())
    }

    pub(super) fn prepare_slots_at(
        &mut self,
        active: &[(Slot, Id, bool)],
        members: &[(Slot, Id)],
        reused: &HashSet<EntityId>,
        now_instant: Instant,
    ) -> Preparation {
        let mut visible = std::mem::take(&mut self.seen);
        for slot in &self.visible {
            if let Some(Some(view)) = self.drawn_in.get(slot)
                && reused.contains(view)
                && !visible.contains(slot)
            {
                visible.insert(*slot);
                if let Some(at) = self.touched.get_mut(slot) {
                    *at = now_instant;
                }
            }
        }
        self.visible = visible;
        let active: Vec<(Slot, Id, bool)> = active
            .iter()
            .filter(|(slot, _, _)| self.visible.contains(slot))
            .copied()
            .collect();
        let mut active_skus: Vec<Id> = active.iter().map(|(_, sku, _)| *sku).collect();
        active_skus.sort_unstable();
        active_skus.dedup();
        if active_skus != self.active_skus {
            self.over_budget.clear();
            self.active_skus.clone_from(&active_skus);
        }
        // Re-decode in the background if the tallest visible surface needs a taller clip (or is less than half the decoded
        // height), keeping the existing clip alive until the new decode completes so visible plates never flicker.
        let mut upgrade_decode = HashSet::new();
        for sku in &active_skus {
            if let Some(wanted_height) = self.wanted_height_for_sku(*sku)
                && wanted_height > 0
                && self
                    .animations
                    .get(sku)
                    .and_then(|c| c.as_ref())
                    .is_some_and(|clip| {
                        clip.scaled_height.is_some_and(|height| {
                            wanted_height > height || height > wanted_height.saturating_mul(2)
                        })
                    })
                && self.clip_requested_heights.get(sku) != Some(&wanted_height)
            {
                self.over_budget.remove(sku);
                upgrade_decode.insert(*sku);
            }
        }
        // In sku order, so the budget's choice holds from frame to frame. Always allow at least one active clip
        // (`used > 0`) so a single high-DPI nameplate can never evict itself into `over_budget`.
        let clip_budget = crate::hardware::budgets().nameplate_clip_bytes;
        let mut used = 0;
        for sku in &active_skus {
            if let Some(Some(clip)) = self.animations.get(sku) {
                let bytes = clip_bytes(clip);
                if used > 0 && used + bytes > clip_budget {
                    self.animations.remove(sku);
                    self.over_budget.insert(*sku);
                } else {
                    used += bytes;
                }
            }
        }
        let active_skus: HashSet<Id> = active_skus
            .into_iter()
            .filter(|sku| !self.over_budget.contains(sku))
            .collect();
        let active: Vec<(Slot, Id, bool)> = active
            .iter()
            .filter(|(_, sku, _)| active_skus.contains(sku))
            .copied()
            .collect();
        let active = active.as_slice();
        let active_slots: HashSet<_> = active.iter().map(|(slot, _, _)| *slot).collect();
        self.active.clone_from(&active_slots);
        let member_slots: HashSet<_> = members.iter().map(|(slot, _)| *slot).collect();
        let member_skus: HashSet<_> = members.iter().map(|(_, sku)| *sku).collect();
        let now = now_instant.saturating_duration_since(self.epoch);
        for (slot, (sku, clock)) in &mut self.clocks {
            if !active_slots.contains(slot)
                && let Some(Some(clip)) = self.animations.get(sku)
            {
                clock.tick(now, false, false, clip.duration);
                if clock.started {
                    let index = clip.frame_at(clock.elapsed);
                    self.frozen
                        .insert(*slot, (*sku, index, clip.frames[index].clone()));
                }
            }
        }
        self.animations.retain(|sku, _| active_skus.contains(sku));
        self.scaled
            .retain(|(sku, _, _), _| self.animations.contains_key(sku));
        self.clocks.retain(|slot, _| member_slots.contains(slot));
        self.frozen.retain(|slot, _| member_slots.contains(slot));
        self.decoded.retain(|sku, _| {
            member_skus.contains(sku) && !self.animations.get(sku).is_some_and(Option::is_some)
        });
        self.slot_heights
            .retain(|slot, _| member_slots.contains(slot));
        self.clip_requested_heights
            .retain(|sku, _| member_skus.contains(sku));
        self.clip_gen.retain(|sku, _| member_skus.contains(sku));
        let mut preparation = Preparation::default();
        self.playing.clear();
        let mut shortest: Option<std::time::Duration> = None;
        for (slot, sku, hovered) in active {
            if let Some(Some(clip)) = self.animations.get(sku) {
                let (known, clock) = self
                    .clocks
                    .entry(*slot)
                    .or_insert_with(|| (*sku, Playback::default()));
                if *known != *sku {
                    *known = *sku;
                    *clock = Playback::default();
                }
                clock.tick(now, true, *hovered, clip.duration);
                let index = clip.frame_at(clock.elapsed);
                self.frozen
                    .insert(*slot, (*sku, index, clip.frames[index].clone()));
                if clock.playing {
                    self.playing.push(*slot);
                    let delay = clip.shortest_delay();
                    shortest = Some(shortest.map_or(delay, |known| known.min(delay)));
                    let deadline = self.epoch + now + clip.next_delay(clock.elapsed);
                    preparation.deadline = Some(
                        preparation
                            .deadline
                            .map_or(deadline, |old| old.min(deadline)),
                    );
                }
            }
        }
        // Every plate's next frame waits for the next tick of one grid counted from the shared epoch, as long as the
        // shortest frame of the playing clips (60 Hz at the finest): plates out of step share their wakes, and no
        // frame is skipped.
        let grid = shortest.map_or(GRID, |shortest| shortest.max(GRID));
        preparation.deadline = preparation
            .deadline
            .map(|wake| shared_tick(wake, self.epoch, grid, now_instant));
        let idle: HashSet<_> = super::member_avatars::idle_keys(&self.touched, now_instant)
            .into_iter()
            .collect();
        self.frames.retain(|slot, frame| {
            if member_slots.contains(slot) && !idle.contains(slot) {
                true
            } else {
                preparation.retired.push(frame.image.clone());
                false
            }
        });
        let animations = &self.animations;
        self.composed.retain(|slot, plate| {
            if member_slots.contains(slot)
                && active_slots.contains(slot)
                && !idle.contains(slot)
                && animations.contains_key(&plate.sku)
            {
                true
            } else {
                preparation.retired.extend(plate.frames.values().cloned());
                false
            }
        });
        self.touched
            .retain(|slot, _| self.frames.contains_key(slot) || self.composed.contains_key(slot));
        self.drawn_in.retain(|slot, _| member_slots.contains(slot));
        self.retired_frames += preparation.retired.len() as u64;
        self.encoded.retain(|sku, _| {
            if (member_skus.contains(sku) && *sku != 0) || self.decoding.contains(sku) {
                true
            } else {
                preparation.forgotten.push(*sku);
                false
            }
        });
        for sku in active_skus {
            let needs_decode = !self.animations.contains_key(&sku) || upgrade_decode.contains(&sku);
            if !needs_decode
                || self.decoding.contains(&sku)
                || (!upgrade_decode.contains(&sku) && used >= clip_budget)
            {
                continue;
            }
            if let Some(bytes) = self.encoded.get(&sku) {
                self.decoding.insert(sku);
                let target_height = self.wanted_height_for_sku(sku).unwrap_or(0);
                if target_height > 0 {
                    self.clip_requested_heights.insert(sku, target_height);
                }
                preparation.decode.push((sku, bytes.clone(), target_height));
            } else {
                preparation.fetch.push(sku);
            }
        }
        preparation
    }

    /// The views the playing plates are painted in, or `None` when that is not known for one of them, where only a
    /// redraw of the main view reaches it.
    fn playing_views(&self) -> Option<Vec<EntityId>> {
        let mut views = Vec::new();
        for slot in &self.playing {
            let view = (*self.drawn_in.get(slot)?)?;
            if !views.contains(&view) {
                views.push(view);
            }
        }
        (!views.is_empty()).then_some(views)
    }

    /// A plate is composed at its physical size. Keep the tile id and the
    /// source frame that produced it, without pinning a second copy of the
    /// whole tinted row in system memory for each position in the loop.
    fn paint_frame(
        &mut self,
        user: Slot,
        image: Arc<RenderImage>,
        mut paint: impl FnMut(Arc<RenderImage>) -> bool,
    ) {
        if !image.is_transient() {
            paint(image);
            return;
        }
        if image.has_pixels() {
            if paint(image.clone())
                && let Some(plate) = self.composed.get_mut(&user)
                && let Some(index) = plate.painted
                && let Some(cached) = plate.frames.get_mut(&index)
                && Arc::ptr_eq(cached, &image)
            {
                *cached = Arc::new(image.without_pixels());
            }
        } else if !paint(image.clone()) {
            // The atlas was reset or another window is drawing this frame.
            // Complete the upload in this paint so the row never goes blank.
            let restored = self
                .refill_frame(user, &image)
                .is_some_and(|full| paint(Arc::new(full)));
            #[cfg(feature = "capture")]
            if restored {
                self.refilled += 1;
            } else {
                self.unrecovered += 1;
            }
            #[cfg(not(feature = "capture"))]
            let _ = restored;
        }
    }

    fn refill_frame(&self, user: Slot, image: &RenderImage) -> Option<RenderImage> {
        let (sku, index, source) = self.frozen.get(&user)?;
        let spec = if let Some(plate) = self.composed.get(&user)
            && plate.sku == *sku
            && plate.painted == Some(*index)
            && plate
                .frames
                .get(index)
                .is_some_and(|held| held.id == image.id)
        {
            plate.spec
        } else {
            // Suspending a covered window moves its last painted tile here.
            let last = self.frames.get(&user)?;
            if last.sku != *sku || last.index != Some(*index) || last.image.id != image.id {
                return None;
            }
            last.spec
        };
        let pixels = source.pixels()?;
        let scaled;
        let picture = if source.height() == spec.height {
            pixels.as_ref()
        } else {
            scaled = scale_to_height(&pixels, spec.height);
            &scaled
        };
        image.with_pixels_from(plate_image(picture, spec))
    }

    fn frame_slot(&mut self, slot: Slot, sku: Id, encoded: &[u8], spec: Spec) -> Option<Frame> {
        self.frame_slot_at(slot, sku, encoded, spec, Instant::now())
    }

    fn frame_slot_at(
        &mut self,
        slot: Slot,
        sku: Id,
        encoded: &[u8],
        spec: Spec,
        now_instant: Instant,
    ) -> Option<Frame> {
        self.touched.insert(slot, now_instant);
        self.seen.insert(slot);
        self.slot_heights.insert(slot, (sku, spec.height));
        let newly_seen = !self.visible.contains(&slot);
        let frozen = self.frozen.get(&slot).filter(|(known, _, _)| *known == sku);
        let index = frozen.map(|(_, index, _)| *index);
        let current_clip_gen = self.clip_gen.get(&sku).copied().unwrap_or(0);
        // A frame of a plate that may play goes with its clip's other frames in `composed`. A plate stopped on a frame
        // (the clip played once on hover, then the pointer left) is a still: it is kept in `frames`, since `prepare`
        // lets go of `composed` for every plate that may not play, and a still painted from there was dropped from the
        // atlas while a reused view still drew it, so the plate blinked off until that view was built again.
        let composed_index =
            index.filter(|_| self.active.contains(&slot) && self.animations.contains_key(&sku));
        let mut retired_extra = Vec::new();
        if let Some(idx) = composed_index {
            if let Some(plate) = self.composed.get_mut(&slot)
                && plate.sku == sku
                && plate.clip_gen == current_clip_gen
                && plate.spec == spec
                && let Some(cached) = plate.frames.get(&idx)
            {
                plate.painted = Some(idx);
                return Some(Frame {
                    image: cached.clone(),
                    retired: None,
                    retired_extra,
                    newly_seen,
                });
            }
            if self.composed.get(&slot).is_some_and(|plate| {
                plate.sku != sku || plate.clip_gen != current_clip_gen || plate.spec != spec
            }) && let Some(old) = self.composed.remove(&slot)
            {
                self.retired_frames += old.frames.len() as u64;
                retired_extra.extend(old.frames.into_values());
            }
        } else if let Some(old) = self.composed.remove(&slot) {
            self.retired_frames += old.frames.len() as u64;
            retired_extra.extend(old.frames.into_values());
        }
        // A plate past the atlas budget keeps just one image. A repaint
        // between animation ticks still has the same picture. Keep its ID
        // until the source index, size, hover state or colours change.
        if let Some(known) = self.frames.get(&slot)
            && known.sku == sku
            && known.spec == spec
            && known.index == index
        {
            if let Some(plate) = self.composed.get_mut(&slot) {
                // A previous tick may have used one of the cached tiles.
                // Suspending must preserve the picture actually on screen.
                plate.painted = None;
            }
            return Some(Frame {
                image: known.image.clone(),
                retired: None,
                retired_extra,
                newly_seen,
            });
        }
        use std::borrow::Cow;
        let picture = if let Some((_, index, source)) = frozen {
            if source.height() == spec.height {
                source.pixels()?
            } else {
                let entry = self.scaled.entry((sku, *index, spec.height));
                let scaled = match entry {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(scale_to_height(source.pixels()?.as_ref(), spec.height))
                    }
                };
                Cow::Borrowed(&*scaled)
            }
        } else {
            self.decoded
                .entry(sku)
                .or_insert_with(|| {
                    crate::pictures::load(encoded).map(|image| Arc::new(image.into_rgba8()))
                })
                .as_ref()
                .map(|source| Cow::Owned(scale_to_height(source, spec.height)))?
        };
        let rendered = plate_image(&picture, spec);
        let frame_bytes = crate::mem_size::render_bytes(&rendered);
        if let Some(idx) = composed_index
            && self.composed_bytes() + frame_bytes
                <= crate::hardware::budgets().nameplate_composed_bytes
        {
            let frame = Arc::new(rendered.transient());
            let retired = self.frames.remove(&slot).map(|old| old.image);
            self.retired_frames += u64::from(retired.is_some());
            let plate = self.composed.entry(slot).or_insert_with(|| ComposedPlate {
                sku,
                clip_gen: current_clip_gen,
                spec,
                frames: HashMap::new(),
                painted: None,
                bytes: 0,
            });
            plate.painted = Some(idx);
            plate.frames.insert(idx, frame.clone());
            plate.bytes += frame_bytes;
            return Some(Frame {
                image: frame,
                retired,
                retired_extra,
                newly_seen,
            });
        }
        let frame = Arc::new(rendered);
        // Replace the previous geometry/state for this slot instead of accumulating every hover frame.
        if let Some(plate) = self.composed.get_mut(&slot) {
            plate.painted = None;
        }
        let retired = self
            .frames
            .insert(
                slot,
                CachedFrame {
                    sku,
                    spec,
                    index,
                    image: frame.clone(),
                },
            )
            .map(|old| old.image);
        self.retired_frames += u64::from(retired.is_some());
        Some(Frame {
            image: frame,
            retired,
            retired_extra,
            newly_seen,
        })
    }
}

/// The finest wake grid: one display frame at 60 Hz.
const GRID: std::time::Duration = std::time::Duration::from_nanos(16_666_667);

/// The first tick of the grid of `grid` counted from `epoch` at or after `wake`, and after `now`.
pub(super) fn shared_tick(
    wake: Instant,
    epoch: Instant,
    grid: std::time::Duration,
    now: Instant,
) -> Instant {
    let step = grid.as_nanos().max(1);
    let nanos_to_duration = |nanos: u128| {
        std::time::Duration::new(
            u64::try_from(nanos / 1_000_000_000).unwrap_or(u64::MAX),
            (nanos % 1_000_000_000) as u32,
        )
    };
    if now < epoch {
        // Clock rewound before `epoch`: snap relative to `now` instead of sleeping until `epoch`.
        let ahead = wake.saturating_duration_since(now).as_nanos();
        let slots = ahead.div_ceil(step).max(1);
        return now + nanos_to_duration(slots.saturating_mul(step));
    }
    let tick = |nanos: u128| epoch + nanos_to_duration(nanos);
    let at = tick(
        wake.saturating_duration_since(epoch)
            .as_nanos()
            .div_ceil(step)
            .saturating_mul(step),
    );
    if at > now {
        return at;
    }
    tick(
        (now.saturating_duration_since(epoch).as_nanos() / step)
            .saturating_add(1)
            .saturating_mul(step),
    )
}

fn paced_deadline(wake: Option<Instant>, pace: Option<Duration>, now: Instant) -> Option<Instant> {
    Some(wake?.max(now + pace?))
}

#[test]
fn nameplate_wakes_obey_pause_and_unfocused_cap() {
    let now = Instant::now();
    let wake = Some(now + Duration::from_millis(16));
    let slow = Duration::from_millis(67);
    assert_eq!(paced_deadline(wake, None, now), None);
    assert_eq!(paced_deadline(wake, Some(slow), now), Some(now + slow));
    assert_eq!(paced_deadline(wake, Some(Duration::ZERO), now), wake);
}

/// The memory a decoded clip holds: every frame's pixels.
fn clip_bytes(clip: &Clip) -> usize {
    clip.frames.iter().map(|frame| frame.resident_bytes()).sum()
}

/// The opacity of the plate's colour at `position` (0 to 1) of the row.
///
/// `351952.js` gives rows `14` at 20% and 50%, then `80` selected, `4D` hovered in the member list or `33` at 100%.
/// A member row that is not selected is drawn stronger than that by the original: measured there, its stops are `14`,
/// `26`, and `4D`, or `66` hovered.
fn gradient_alpha(position: f32, hovered: bool, selected: bool, placement: Placement) -> f32 {
    if let Placement::Account { light } = placement {
        // `351952.js` (`ACCOUNT` placement): `linear-gradient(90deg, ${o}1A 0%, ${o}${light ? "4D" : "66"} 100%)`.
        let start = 26. / 255.;
        let end = if light { 77. / 255. } else { 102. / 255. };
        return start + (end - start) * position;
    }
    let start = 20. / 255.;
    let (middle, end) = if selected {
        (start, 128. / 255.)
    } else if placement == Placement::MemberList {
        (38. / 255., if hovered { 102. / 255. } else { 77. / 255. })
    } else if hovered && matches!(placement, Placement::VoiceRow | Placement::VoicePopout) {
        (start, 77. / 255.)
    } else {
        (start, 51. / 255.)
    };
    if position < 0.2 {
        start * position / 0.2
    } else if position < 0.5 {
        start + (middle - start) * (position - 0.2) / 0.3
    } else {
        middle + (end - middle) * (position - 0.5) / 0.5
    }
}

/// The opacity of the plate's picture (`.img_AFi54G` and its states).
fn picture_opacity(spec: Spec) -> f32 {
    match spec.placement {
        Placement::Account { .. } => 0.4,
        _ if spec.selected => 0.9,
        Placement::Channel if spec.hovered => 0.4,
        _ => 0.6,
    }
}

/// The picture at `height`, its width in proportion.
fn scale_to_height(source: &RgbaImage, height: u32) -> RgbaImage {
    nameplate_animation::scale_to_height(source, height)
}

#[cfg(test)]
fn compose(source: &RgbaImage, spec: Spec) -> RgbaImage {
    compose_scaled(&scale_to_height(source, spec.height), spec)
}

fn plate_image(picture: &RgbaImage, spec: Spec) -> RenderImage {
    RenderImage::new(vec![image::Frame::new(plate_bgra(picture, spec))])
}

/// The mask and the tint vary only horizontally. Compute them once per
/// column and write the final BGRA pixels straight into the atlas buffer.
fn plate_bgra(picture: &RgbaImage, spec: Spec) -> RgbaImage {
    let mut output = RgbaImage::new(spec.width, spec.height);
    if spec.width == 0 || spec.height == 0 {
        return output;
    }
    // Still and animated frames share this compositor. Only voice rows can be narrower
    // than the whole motif. Fit both axes and keep the unused area tinted.
    let voice = matches!(spec.placement, Placement::VoiceRow);
    let fitted;
    let picture = if voice && picture.width() > spec.width && spec.width > 0 {
        let h = (picture.height() as f32 * spec.width as f32 / picture.width() as f32)
            .round()
            .max(1.) as u32;
        fitted = image::imageops::resize(
            picture,
            spec.width,
            h,
            image::imageops::FilterType::Triangle,
        );
        &fitted
    } else {
        picture
    };
    let top = spec.height.saturating_sub(picture.height()) / 2;
    let w = spec.width as usize;
    let src_w = picture.width() as usize;
    let count = w.min(src_w);
    let start = f32::from_bits(spec.mask_start);
    let transition = 50. * f32::from_bits(spec.scale);
    let (start, transition) = if voice {
        let fade = transition.min(spec.width as f32 * 0.3);
        (start.min(spec.width as f32 - fade), fade.max(1.))
    } else {
        (start, transition)
    };
    let tint = spec.tint.unwrap_or(if voice { 0x666879 } else { 0 });

    let rgb = [
        ((tint >> 16) & 255) as f32,
        ((tint >> 8) & 255) as f32,
        (tint & 255) as f32,
    ];
    let mask =
        (voice || spec.tint.is_some()) && !matches!(spec.placement, Placement::Account { .. });
    let opacity = picture_opacity(spec);
    let mut columns = Vec::with_capacity(count);
    let mut blank = Vec::with_capacity(w);
    for x in 0..w {
        let center = x as f32 + 0.5;
        let backdrop = if (voice || spec.tint.is_some()) {
            gradient_alpha(
                center / w as f32,
                spec.hovered,
                spec.selected,
                spec.placement,
            )
        } else {
            0.
        };
        blank.push(if backdrop > 0. {
            [
                rgb[2] as u8,
                rgb[1] as u8,
                rgb[0] as u8,
                (backdrop * 255.).round() as u8,
            ]
        } else {
            [0; 4]
        });
        if x >= w - count {
            let coverage = if mask {
                0.3 + 0.7 * ((center - start) / transition).clamp(0., 1.)
            } else {
                1.
            };
            columns.push((coverage, backdrop, rgb.map(|v| v * backdrop)));
        }
    }
    let top = top as usize;
    let dst = output.as_chunks_mut::<4>().0;
    let src = picture.as_raw().as_chunks::<4>().0;
    let split = w - count;
    for (y, row) in dst.chunks_exact_mut(w).enumerate() {
        if y < top || y - top >= picture.height() as usize {
            row.copy_from_slice(&blank);
            continue;
        }
        let end = (y - top + 1) * src_w;
        row[..split].copy_from_slice(&blank[..split]);
        for (x, (out, &[r, g, b, a])) in row[split..]
            .iter_mut()
            .zip(&src[end - count..end])
            .enumerate()
        {
            if a == 0 {
                *out = blank[split + x];
                continue;
            }
            let (mask, backdrop, [tr, tg, tb]) = columns[x];
            let image_alpha = a as f32 / 255. * mask * opacity;
            let exposed = 1. - image_alpha;
            let alpha = image_alpha + backdrop * exposed;
            let channel = |pixel: u8, tint: f32| {
                ((pixel as f32 * image_alpha + tint * exposed) / alpha).round() as u8
            };
            *out = [
                channel(b, tb),
                channel(g, tg),
                channel(r, tr),
                (alpha * 255.).round() as u8,
            ];
        }
    }
    output
}

#[cfg(test)]
/// The plate from a picture already at the plate's height: placed at the right, masked and over its tint.
fn compose_scaled(picture: &RgbaImage, spec: Spec) -> RgbaImage {
    // Still and animated frames share this compositor. Only voice rows can be narrower
    // than the whole motif. Fit both axes and keep the unused area tinted.
    let voice = matches!(spec.placement, Placement::VoiceRow);
    let fitted;
    let picture = if voice && picture.width() > spec.width && spec.width > 0 {
        let h = (picture.height() as f32 * spec.width as f32 / picture.width() as f32)
            .round()
            .max(1.) as u32;
        fitted = image::imageops::resize(
            picture,
            spec.width,
            h,
            image::imageops::FilterType::Triangle,
        );
        &fitted
    } else {
        picture
    };
    let top = spec.height.saturating_sub(picture.height()) / 2;
    let picture_width = picture.width();
    let left = spec.width as i64 - picture_width as i64;
    let start = f32::from_bits(spec.mask_start);
    let transition = 50. * f32::from_bits(spec.scale);
    let (start, transition) = if voice {
        let fade = transition.min(spec.width as f32 * 0.3);
        (start.min(spec.width as f32 - fade), fade.max(1.))
    } else {
        (start, transition)
    };
    let tint = spec.tint.unwrap_or(if voice { 0x666879 } else { 0 });
    let tint_rgb = [(tint >> 16) & 255, (tint >> 8) & 255, tint & 255];
    let has_tint = voice || spec.tint.is_some();
    let apply_mask = has_tint && !matches!(spec.placement, Placement::Account { .. });
    let opacity = picture_opacity(spec);
    let width = spec.width as usize;
    let col_lut: Vec<(f32, f32)> = (0..width)
        .map(|x| {
            let mask = if apply_mask {
                0.3 + 0.7 * ((x as f32 + 0.5 - start) / transition).clamp(0., 1.)
            } else {
                1.
            };
            let backdrop = if has_tint {
                gradient_alpha(
                    (x as f32 + 0.5) / spec.width as f32,
                    spec.hovered,
                    spec.selected,
                    spec.placement,
                )
            } else {
                0.
            };
            (mask * opacity, backdrop)
        })
        .collect();
    RgbaImage::from_fn(spec.width, spec.height, |x, y| {
        let source_x = x as i64 - left;
        let pixel = if source_x >= 0
            && source_x < picture_width as i64
            && y >= top
            && y - top < picture.height()
        {
            *picture.get_pixel(source_x as u32, y - top)
        } else {
            Rgba([0; 4])
        };
        let (mask_opacity, backdrop) = col_lut[x as usize];
        let image_alpha = pixel[3] as f32 / 255. * mask_opacity;
        let alpha = image_alpha + backdrop * (1. - image_alpha);
        if alpha == 0. {
            return Rgba([0; 4]);
        }
        let mut output = [0; 4];
        for channel in 0..3 {
            output[channel] = ((pixel[channel] as f32 * image_alpha
                + tint_rgb[channel] as f32 * backdrop * (1. - image_alpha))
                / alpha)
                .round() as u8;
        }
        output[3] = (alpha * 255.).round() as u8;
        Rgba(output)
    })
}

/// Matches `avatar_play::should_animate_guild_icon` and `member_avatars::should_animate_decoration`:
/// without `AlwaysAnimate::Nameplates`, focus is required alongside hover/selection and no reduced motion;
/// with `AlwaysAnimate::Nameplates`, plates keep animating whenever the window is visible (pausing only when hidden).
pub(super) fn should_animate_nameplate(
    window_active: bool,
    window_visible: bool,
    reduced_motion: bool,
    hovered: bool,
    selected: bool,
    always_animate: bool,
) -> bool {
    super::motion::effective_focus(window_active, window_visible, always_animate)
        && (always_animate || (!reduced_motion && (hovered || selected)))
}

/// The download key of `sku`'s animation.
pub(super) fn animation_key(sku: Id) -> String {
    format!("{ANIMATION_PREFIX}{sku}")
}

/// Lets go of every clip, painted frame and downloaded animation `cache` holds. The animations it forgets are asked for
/// again when their plates play next, so their keys leave `requested`: a key left there would make that download look
/// already asked for, and the plate would keep its still picture for good.
pub(super) fn release_all(
    cache: &mut Cache,
    requested: &mut HashSet<String>,
) -> Vec<Arc<RenderImage>> {
    let preparation = cache.prepare_slots(&[], &[], &HashSet::new());
    tracing::debug!(
        animations = preparation.forgotten.len(),
        frames = preparation.retired.len(),
        "nameplates released"
    );
    for sku in preparation.forgotten {
        requested.remove(&animation_key(sku));
    }
    preparation.retired
}

/// An animation arrived: it is kept for decoding, and its download is no longer tracked as in flight, so asking for it
/// again after it is let go sends a new request.
pub(super) fn animation_arrived(
    cache: &mut Cache,
    retries: &mut super::image_retry::Retries,
    key: &str,
    bytes: Vec<u8>,
) -> bool {
    let Some(sku) = key
        .strip_prefix(ANIMATION_PREFIX)
        .and_then(|id| id.parse().ok())
    else {
        return false;
    };
    // As `Root::image_arrived`: an arrival after failures says the network works again.
    if retries.arrived(key) {
        retries.online(super::image_retry::now_ms());
    }
    cache.encoded.insert(sku, Arc::new(bytes));
    true
}

fn defer_drop_images(images: Vec<Arc<RenderImage>>, window: &mut Window) {
    if images.is_empty() {
        return;
    }
    window.on_next_frame(move |window, cx| {
        for image in images {
            cx.drop_image(image, Some(window));
        }
    });
}

impl Root {
    pub(super) fn suspend_hidden_nameplates(&self, now: Instant, cx: &mut gpui::App) {
        let images = self.nameplates.borrow_mut().suspend_if_idle(now);
        Self::retire_nameplate_images(images, cx);
    }

    pub(super) fn release_nameplates(&mut self, cx: &mut gpui::App) {
        let images = release_all(&mut self.nameplates.borrow_mut(), &mut self.requested);
        Self::retire_nameplate_images(images, cx);
    }

    fn retire_nameplate_images(images: Vec<Arc<RenderImage>>, cx: &mut gpui::App) {
        if images.is_empty() {
            return;
        }
        // The active window is back in App's window map when deferred effects run.
        cx.defer(move |cx| {
            for image in images {
                cx.drop_image(image, None);
            }
        });
    }

    pub(super) fn nameplate_hover(&mut self, user: Id, inside: bool, cx: &mut Context<Self>) {
        let old = self.hovered_nameplate;
        if inside {
            self.hovered_nameplate = Some(user);
        } else if old == Some(user) {
            self.hovered_nameplate = None;
        }
        if old != self.hovered_nameplate {
            cx.notify();
        }
    }

    pub(super) fn account_panel_hover(&mut self, inside: bool, cx: &mut Context<Self>) {
        if self.account_panel_hovered != inside {
            self.account_panel_hovered = inside;
            cx.notify();
        }
    }

    pub(super) fn nameplate_animation_fetched(
        &mut self,
        key: &str,
        bytes: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        let kept = animation_arrived(
            &mut self.nameplates.borrow_mut(),
            &mut self.images.retries,
            key,
            bytes,
        );
        if kept {
            cx.notify();
        }
    }

    pub(super) fn align_nameplate_deadline(&mut self, deadline: Instant, cx: &mut Context<Self>) {
        let now = Instant::now();
        let scheduled = {
            let mut cache = self.nameplates.borrow_mut();
            if cache
                .deadline
                .is_some_and(|old| old > now && deadline > old)
            {
                cache.generation += 1;
                cache.deadline = Some(deadline);
                Some((cache.generation, deadline))
            } else {
                None
            }
        };
        if let Some((generation, deadline)) = scheduled {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(deadline.saturating_duration_since(Instant::now()))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    let mut cache = this.nameplates.borrow_mut();
                    if cache.generation == generation {
                        cache.deadline = None;
                        let views = cache.playing_views();
                        drop(cache);
                        match views {
                            Some(views) => super::regions::wake_views(cx, &views),
                            None => cx.notify(),
                        }
                    }
                });
            })
            .detach();
        }
    }

    pub(super) fn prepare_nameplate_animations(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut members: Vec<(Slot, Id)> = self
            .guild
            .and_then(|guild| self.stores.member_lists.get(&guild))
            .into_iter()
            .flat_map(|list| list.rows.populated_values())
            .filter_map(|row| match row {
                dc_state::member_list::Row::Member { user, .. } => self
                    .local_plate(user)
                    .map(|plate| (Slot::new(user.id, Surface::MemberList), plate.sku_id)),
                _ => None,
            })
            .collect();
        let selected_profile = self.profile.as_ref().map(|profile| profile.user);
        let dm_view_open = self.guild.is_none()
            && !self.nitro_open
            && !self.shop_active()
            && !self.quests_active()
            && !self.message_requests_active()
            && !self.library_active();
        let selected_dm_channel = dm_view_open.then_some(self.channel).flatten();
        let menu_dm_channel = self
            .context
            .open
            .as_ref()
            .and_then(|open| match open.target {
                super::context_menu::Target::Dm(id) => Some(id),
                _ => None,
            });
        let mut dm_hovered_user = None;
        let mut dm_selected_user = None;
        if self.guild.is_none() {
            for channel in &self.stores.private_channels {
                if channel.kind == 3 {
                    // Group DM member list when that group DM is open.
                    if selected_dm_channel == Some(channel.id) {
                        for uid in &channel.recipients {
                            if let Some(user) = self.stores.users.get(uid)
                                && let Some(plate) = self.local_plate(user)
                            {
                                members
                                    .push((Slot::new(user.id, Surface::MemberList), plate.sku_id));
                            }
                        }
                    }
                    continue;
                }
                if let Some(recipient) = self.stores.dm_recipient(channel)
                    && let Some(plate) = self.local_plate(recipient)
                {
                    members.push((Slot::new(recipient.id, Surface::Channel), plate.sku_id));
                    if self.hovered_dm == Some(channel.id) {
                        dm_hovered_user = Some(recipient.id);
                    }
                    if selected_dm_channel == Some(channel.id)
                        || menu_dm_channel == Some(channel.id)
                    {
                        dm_selected_user = Some(recipient.id);
                    }
                }
            }
        }
        if let Some(me) = &self.stores.current_user
            && let Some(plate) = self.local_plate(me)
        {
            members.push((Slot::account(me.id), plate.sku_id));
        }
        if let Some(guild) = self.guild
            && let Some(states) = self.stores.voice_states.get(&guild)
        {
            for state in states {
                if let Some(user) = self.stores.users.get(&state.user_id)
                    && let Some(plate) = self.local_plate(user)
                {
                    members.push((Slot::new(user.id, Surface::VoiceRow), plate.sku_id));
                    members.push((Slot::new(user.id, Surface::VoicePopout), plate.sku_id));
                }
            }
        }
        if let Some(call) = self.call.as_ref()
            && let Some(states) = self.stores.voice_states.get(&call.guild)
        {
            for state in states
                .iter()
                .filter(|state| state.channel_id == call.channel)
            {
                if let Some(user) = self.stores.users.get(&state.user_id)
                    && let Some(plate) = self.local_plate(user)
                {
                    members.push((Slot::new(user.id, Surface::VoiceRow), plate.sku_id));
                    members.push((Slot::new(user.id, Surface::VoicePopout), plate.sku_id));
                }
            }
        }
        let window_active = super::memory_release::animation_focused(window);
        let window_visible = super::memory_release::window_effectively_visible(window)
            && !super::voice_video::is_fake_unfocused();
        let pace = super::perf::min_frame_interval(window_active, window_visible);
        let reduced = crate::ui::motion::reduced();
        // Keep nameplates active everywhere when `AlwaysAnimate::Nameplates` or `LocalCosmetics` is enabled,
        // while honoring the Performance & GPU pause/unfocused policy.
        let always =
            (super::plugin_hooks::always_animate(super::plugin_hooks::AnimatePart::Nameplates)
                || crate::plugin_on!("LocalCosmetics"))
                && pace.is_some();
        let active: Vec<_> = members
            .iter()
            .filter(|(_, sku)| *sku != 0)
            .filter_map(|(slot, sku)| {
                let hovered = if slot.surface == Surface::Account {
                    self.account_panel_hovered
                } else {
                    self.hovered_nameplate == Some(slot.user)
                        || (slot.surface == Surface::Channel && dm_hovered_user == Some(slot.user))
                };
                let selected = slot.surface != Surface::Account
                    && (selected_profile == Some(slot.user)
                        || (slot.surface == Surface::Channel
                            && dm_selected_user == Some(slot.user)));
                should_animate_nameplate(
                    pace.is_some() && window_active && window_visible,
                    pace.is_some() && window_visible,
                    reduced,
                    hovered,
                    selected,
                    always,
                )
                .then_some((*slot, *sku, hovered || always))
            })
            .collect();
        let reused = super::regions::reused();
        let preparation = self
            .nameplates
            .borrow_mut()
            .prepare_slots(&active, &members, &reused);
        defer_drop_images(preparation.retired, window);
        for sku in preparation.forgotten {
            self.requested.remove(&animation_key(sku));
        }
        for sku in preparation.fetch {
            self.request_image(
                animation_key(sku),
                format!("https://cdn.discordapp.com/media/v1/collectibles-shop/{sku}/animated"),
            );
        }
        for (sku, bytes, target_height) in preparation.decode {
            cx.spawn(async move |this, cx| {
                let clip =
                    cx.background_executor()
                        .spawn(async move {
                            nameplate_animation::decode_for_height(&bytes, target_height)
                        })
                        .await;
                let _ = this.update(cx, |this, cx| {
                    let mut cache = this.nameplates.borrow_mut();
                    cache.decoding.remove(&sku);
                    let next_gen = cache
                        .clip_gen
                        .get(&sku)
                        .copied()
                        .unwrap_or(0)
                        .wrapping_add(1);
                    cache.clip_gen.insert(sku, next_gen);
                    cache.animations.insert(sku, clip);
                    let views = cache.views_for_sku(sku);
                    drop(cache);
                    if !views.is_empty() {
                        super::regions::wake_views(cx, &views);
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        let now = Instant::now();
        if super::perf::hud_enabled() {
            let cache = self.nameplates.borrow();
            let bytes = cache
                .animations
                .values()
                .flatten()
                .map(|clip| clip_bytes(clip))
                .sum::<usize>()
                + cache.composed_bytes();
            super::perf::set_nameplates_stats(cache.playing.len() as u32, bytes as u64);
        }
        let coalesced_deadline = super::gif_tiles::coalesce_deadline(
            paced_deadline(preparation.deadline, pace, now),
            self.gif_tiles.borrow().next_deadline(),
            now,
        );
        let scheduled = {
            let mut cache = self.nameplates.borrow_mut();
            match coalesced_deadline {
                Some(deadline)
                    if super::gif_tiles::should_reschedule_deadline(
                        cache.deadline,
                        deadline,
                        now,
                    ) =>
                {
                    cache.generation += 1;
                    cache.deadline = Some(deadline);
                    Some((cache.generation, deadline))
                }
                None if cache.deadline.is_some() => {
                    cache.generation += 1;
                    cache.deadline = None;
                    None
                }
                _ => None,
            }
        };
        if let Some((generation, deadline)) = scheduled {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(deadline.saturating_duration_since(Instant::now()))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    let mut cache = this.nameplates.borrow_mut();
                    if cache.generation == generation {
                        cache.deadline = None;
                        // The next frame of each playing plate: only the views they are drawn in are built again
                        // (the main view's own render advances the clocks either way, see `regions::wake_views`).
                        let views = cache.playing_views();
                        drop(cache);
                        match views {
                            Some(views) => super::regions::wake_views(cx, &views),
                            None => cx.notify(),
                        }
                    }
                });
            })
            .detach();
        }
    }

    /// Rehearse atlas loss on an inert capture window without restarting
    /// the graphics device or touching the source animation.
    #[cfg(feature = "capture")]
    pub(crate) fn script_nameplate_atlas(&self, evict: bool, cx: &mut Context<Self>) -> String {
        let cache = self.nameplates.borrow();
        let mut uploaded = 0;
        for image in cache
            .composed
            .values()
            .flat_map(|p| p.frames.values())
            .chain(cache.frames.values().map(|f| &f.image))
            .filter(|image| !image.has_pixels())
        {
            if evict {
                cx.drop_image(image.clone(), None);
            }
            uploaded += 1;
        }
        if evict {
            cx.notify();
        }
        format!(
            "uploaded={uploaded} budget={} refilled={} missed={}",
            cache.composed_bytes(),
            cache.refilled,
            cache.unrecovered
        )
    }

    #[cfg(feature = "capture")]
    pub(super) fn nameplate_status(&self) -> String {
        let cache = self.nameplates.borrow();
        let indices: Vec<_> = cache.frozen.values().map(|(_, index, _)| *index).collect();
        format!(
            "decoded={} playing={} frames={indices:?} retired_textures={}",
            cache
                .animations
                .values()
                .filter(|clip| clip.is_some())
                .count(),
            cache
                .clocks
                .values()
                .filter(|(_, clock)| clock.playing)
                .count(),
            cache.retired_frames
        )
    }

    pub(super) fn member_nameplate(
        &self,
        user: &User,
        text_width: Rc<Cell<f32>>,
        probe: bool,
    ) -> Option<AnyElement> {
        let selected = self
            .profile
            .as_ref()
            .is_some_and(|profile| profile.user == user.id);
        let hovered = self.hovered_nameplate == Some(user.id);
        self.render_nameplate(
            user,
            hovered,
            selected,
            Placement::MemberList,
            text_width,
            Corners::all(px(8.)),
            probe,
        )
    }

    /// Voice channel participant row / popout nameplate (`VoiceRow` / `VoicePopout`).
    pub(super) fn voice_nameplate(
        &self,
        user: &User,
        popout: bool,
        selected: bool,
        text_width: Rc<Cell<f32>>,
        probe: bool,
    ) -> Option<AnyElement> {
        let hovered = self.hovered_nameplate == Some(user.id);
        self.render_nameplate(
            user,
            hovered,
            selected,
            if popout {
                Placement::VoicePopout
            } else {
                Placement::VoiceRow
            },
            text_width,
            Corners::all(px(8.)),
            probe,
        )
    }

    /// Direct Messages row nameplate (modules 181254 `eY`, 214881, 351952 `CHANNEL` placement).
    pub(super) fn dm_nameplate(
        &self,
        user: &User,
        hovered: bool,
        selected: bool,
        text_width: Rc<Cell<f32>>,
        probe: bool,
    ) -> Option<AnyElement> {
        self.render_nameplate(
            user,
            hovered,
            selected,
            Placement::Channel,
            text_width,
            Corners::all(px(8.)),
            probe,
        )
    }

    /// Bottom-left account panel nameplate (modules 993382, 351952 `ACCOUNT` placement).
    pub(super) fn account_nameplate(
        &self,
        user: &User,
        hovered: bool,
        top_rounded: bool,
        probe: bool,
    ) -> Option<AnyElement> {
        let light = theme() == dc_tokens::Theme::Light;
        self.render_nameplate(
            user,
            hovered,
            false,
            Placement::Account { light },
            Rc::new(Cell::new(0.)),
            Corners {
                top_left: px(if top_rounded { 7. } else { 0. }),
                top_right: px(if top_rounded { 7. } else { 0. }),
                bottom_right: px(7.),
                bottom_left: px(7.),
            },
            probe,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Placement-specific rounding and mask width stay explicit per nameplate surface"
    )]
    fn render_nameplate(
        &self,
        user: &User,
        hovered: bool,
        selected: bool,
        placement: Placement,
        text_width: Rc<Cell<f32>>,
        corners: Corners<gpui::Pixels>,
        probe: bool,
    ) -> Option<AnyElement> {
        if super::plugin_hooks::declutter::hides_nameplate() {
            return None;
        }
        let plate = self.local_plate(user)?;
        let key = format!("nameplate:{}", plate.sku_id);
        let image = if plate.sku_id == 0 {
            self.local_media(user.id, "plate")?.1
        } else {
            match self.images.get(&key) {
                Some(image) => image.clone(),
                None => {
                    self.images.want(key, plate.static_url());
                    return None;
                }
            }
        };
        let sku = plate.sku_id;
        let cache_id = Slot::new(user.id, placement.surface());
        let tint = plate.background(theme() == dc_tokens::Theme::Light);
        let cache = self.nameplates.clone();
        let mask_adjust = match placement {
            Placement::MemberList => 10.,
            Placement::VoiceRow => -4.,
            Placement::VoicePopout => -12.,
            Placement::Channel | Placement::Account { .. } => -5.,
        };
        Some(
            div()
                .when(probe, |this| {
                    this.parity(match placement {
                        Placement::Account { .. } => "account-nameplate",
                        Placement::MemberList
                        | Placement::VoiceRow
                        | Placement::VoicePopout
                        | Placement::Channel => "member-nameplate",
                    })
                })
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .child(
                    canvas(
                        |bounds, _, _| bounds,
                        move |bounds, _, window, _cx| {
                            let visible = bounds.intersect(&window.content_mask().bounds);
                            if visible.size.width <= px(0.) || visible.size.height <= px(0.) {
                                return;
                            }
                            let scale = window.scale_factor();
                            let width = (f32::from(bounds.size.width) * scale).round() as u32;
                            let height = (f32::from(bounds.size.height) * scale).round() as u32;
                            if width == 0 || height == 0 {
                                return;
                            }
                            let mask_start = if matches!(placement, Placement::Account { .. }) {
                                0
                            } else {
                                ((text_width.get() + 32. + 12. + mask_adjust) * scale)
                                    .max(0.)
                                    .to_bits()
                            };
                            let spec = Spec {
                                width,
                                height,
                                // Content includes 8px left padding + 32px avatar + 12px gap + measured text + placement offset (351952).
                                mask_start,
                                scale: scale.to_bits(),
                                tint,
                                hovered,
                                selected,
                                placement,
                            };
                            let frame = {
                                let mut cache = cache.borrow_mut();
                                // The view painting it now: a tick redraws this view alone.
                                cache.drawn_in.insert(cache_id, Some(window.current_view()));
                                cache.frame_slot(cache_id, sku, image.bytes(), spec)
                            };
                            if let Some(frame) = frame {
                                let mut to_drop = frame.retired_extra;
                                if let Some(retired) = frame.retired {
                                    to_drop.push(retired);
                                }
                                defer_drop_images(to_drop, window);
                                if frame.newly_seen {
                                    super::regions::notify_root_next_frame(window);
                                }
                                cache
                                    .borrow_mut()
                                    .paint_frame(cache_id, frame.image, |image| {
                                        // A transient image has only its native-size tile. GPUI
                                        // records a stand-in synchronously when that tile is
                                        // missing, even if there is no substitute to draw.
                                        let before = gpui::image_stand_ins();
                                        window
                                            .paint_image(bounds, bounds, corners, image, 0, false)
                                            .is_ok()
                                            && gpui::image_stand_ins() == before
                                    });
                            }
                        },
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                )
                .into_any_element(),
        )
    }
}

/// The pictures, clips and painted frames this cache holds, for the memory report and the perf harness.
impl Cache {
    pub(super) fn perf_size(&self) -> crate::mem_size::Size {
        let mut size = crate::mem_size::Size::default();
        for image in self.decoded.values().flatten() {
            size.add(1, image.as_raw().len());
        }
        for frame in self.frames.values() {
            size.add(1, frame.image.as_bytes(0).map_or(0, <[u8]>::len));
        }
        for plate in self.composed.values() {
            for image in plate.frames.values() {
                size.add(1, image.as_bytes(0).map_or(0, <[u8]>::len));
            }
        }
        for bytes in self.encoded.values() {
            size.add(1, bytes.len());
        }
        for clip in self.animations.values().flatten() {
            for frame in &clip.frames {
                size.add(1, frame.resident_bytes());
            }
        }
        // Once paused, the last source frame can outlive its clip. Multiple users
        // may still reference the very same frame of a single sku.
        let mut counted = HashSet::new();
        for (sku, index, frame) in self.frozen.values() {
            let in_clip = self
                .animations
                .get(sku)
                .and_then(Option::as_ref)
                .and_then(|clip| clip.frames.get(*index))
                .is_some_and(|live| Arc::ptr_eq(live, frame));
            if !in_clip && counted.insert(Arc::as_ptr(frame)) {
                size.add(1, frame.resident_bytes());
            }
        }
        for frame in self.scaled.values() {
            size.add(1, frame.as_raw().len());
        }
        size
    }
}

#[cfg(test)]
impl Cache {
    pub(super) fn with_epoch(epoch: Instant) -> Self {
        Self {
            epoch,
            ..Self::default()
        }
    }

    pub(super) fn prepare(
        &mut self,
        active: &[(Id, Id, bool)],
        members: &[(Id, Id)],
        reused: &HashSet<EntityId>,
    ) -> Preparation {
        self.prepare_at(active, members, reused, Instant::now())
    }

    pub(super) fn prepare_at(
        &mut self,
        active: &[(Id, Id, bool)],
        members: &[(Id, Id)],
        reused: &HashSet<EntityId>,
        now_instant: Instant,
    ) -> Preparation {
        let active_slots: Vec<_> = active
            .iter()
            .map(|(user, sku, hovered)| (Slot::from_legacy_id(*user), *sku, *hovered))
            .collect();
        let member_slots: Vec<_> = members
            .iter()
            .map(|(user, sku)| (Slot::from_legacy_id(*user), *sku))
            .collect();
        self.prepare_slots_at(&active_slots, &member_slots, reused, now_instant)
    }

    pub(super) fn mark_seen(&mut self, user: Id, view: Option<EntityId>) {
        let slot = Slot::from_legacy_id(user);
        self.seen.insert(slot);
        if view.is_some() {
            self.drawn_in.insert(slot, view);
        }
    }

    fn frame(&mut self, user: Id, sku: Id, encoded: &[u8], spec: Spec) -> Option<Frame> {
        self.frame_slot(Slot::from_legacy_id(user), sku, encoded, spec)
    }

    pub(super) fn paint_at(
        &mut self,
        user: Id,
        sku: Id,
        encoded: &[u8],
        spec: Spec,
        now: Instant,
    ) -> Option<bool> {
        self.frame_slot_at(Slot::from_legacy_id(user), sku, encoded, spec, now)
            .map(|frame| frame.newly_seen)
    }

    pub(super) fn finish_decode(&mut self, sku: Id, bytes: &[u8], height: u32) {
        self.decoding.remove(&sku);
        let next_gen = self
            .clip_gen
            .get(&sku)
            .copied()
            .unwrap_or(0)
            .wrapping_add(1);
        self.clip_gen.insert(sku, next_gen);
        self.animations
            .insert(sku, nameplate_animation::decode_for_height(bytes, height));
    }

    pub(super) fn playing_users(&self) -> Vec<Id> {
        self.playing.iter().map(|slot| slot.user).collect()
    }

    pub(super) fn frozen_index(&self, user: Id) -> Option<usize> {
        self.frozen
            .get(&Slot::from_legacy_id(user))
            .map(|(_, idx, _)| *idx)
    }

    pub(super) fn composed_count(&self) -> usize {
        self.composed.len()
    }

    pub(super) fn static_frame_count(&self) -> usize {
        self.frames.len()
    }

    pub(super) fn is_empty_after_release(&self) -> bool {
        self.encoded.is_empty()
            && self.animations.is_empty()
            && self.frames.is_empty()
            && self.composed.is_empty()
            && self.playing.is_empty()
            && self.scaled.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compositing_matches_the_reference_on_every_channel_and_alpha() {
        let mut cases = 0;
        let mut reference = std::time::Duration::ZERO;
        let mut current = std::time::Duration::ZERO;
        for (width, height, art_width) in [(273, 44, 278), (171, 39, 81), (21, 12, 21), (13, 7, 0)]
        {
            let art = RgbaImage::from_fn(art_width, height, |x, y| {
                let i = (x + y * art_width) as u8;
                Rgba([i.wrapping_mul(71), 255 - i, i.wrapping_mul(33), i])
            });
            for placement in [
                Placement::MemberList,
                Placement::VoiceRow,
                Placement::VoicePopout,
                Placement::Channel,
                Placement::Account { light: true },
                Placement::Account { light: false },
            ] {
                for tint in [Some(0xf0074a), None, Some(0x11fdf0)] {
                    for (selected, hovered) in [(false, true), (true, false), (false, false)] {
                        let spec = Spec {
                            width,
                            height,
                            mask_start: 21.25f32.to_bits(),
                            scale: 1.25f32.to_bits(),
                            tint,
                            hovered,
                            selected,
                            placement,
                        };
                        let start = Instant::now();
                        let mut expected = compose_scaled(&art, spec);
                        for pixel in expected.pixels_mut() {
                            pixel.0.swap(0, 2);
                        }
                        reference += start.elapsed();
                        let start = Instant::now();
                        let actual = plate_bgra(&art, spec);
                        current += start.elapsed();
                        assert!(actual == expected, "case {cases}");
                        cases += 1;
                    }
                }
            }
        }
        println!("nameplate compositor cases={cases} reference={reference:?} current={current:?}");
    }

    fn channel_spec() -> Spec {
        Spec {
            width: 32,
            height: 16,
            mask_start: 0f32.to_bits(),
            scale: 1f32.to_bits(),
            tint: None,
            hovered: false,
            selected: true,
            placement: Placement::Channel,
        }
    }

    #[test]
    fn an_uploaded_loop_keeps_its_atlas_budget_and_refills_the_exact_tile_on_loss() {
        let spec = channel_spec();
        check_tile_recovery(spec, spec.height);
        // An unscaled clip can serve several heights. A clip pre-scaled
        // for another height would be invalidated by the next prepare.
        check_tile_recovery(
            Spec {
                width: 48,
                height: 24,
                ..spec
            },
            0,
        );
    }

    fn check_tile_recovery(spec: Spec, decoded_height: u32) {
        use std::time::Duration;
        let start = Instant::now();
        let mut cache = Cache::with_epoch(start);
        let bytes = Arc::new(animated_gif());
        cache.encoded.insert(10, bytes.clone());
        cache.finish_decode(10, &bytes, decoded_height);
        let active = [(1, 10, true)];
        let mut originals = Vec::new();
        let frame_size = spec.width as usize * spec.height as usize * 4;
        for ms in [0, 80, 160] {
            let at = start + Duration::from_millis(ms);
            cache.seen.insert(Slot::member(1));
            let work = cache.prepare_at(&active, &[(1, 10)], &HashSet::new(), at);
            cache.deadline = work.deadline;
            let frame = cache
                .frame_slot_at(Slot::member(1), 10, &[], spec, at)
                .unwrap()
                .image;
            let before = cache.perf_size().bytes;
            assert!(frame.has_pixels() && frame.is_transient());
            cache.paint_frame(Slot::member(1), frame.clone(), |_| false);
            assert_eq!(
                cache.perf_size().bytes,
                before,
                "a failed upload keeps its pixels"
            );
            cache.paint_frame(Slot::member(1), frame.clone(), |_| true);
            assert_eq!(cache.perf_size().bytes + frame_size, before);
            originals.push(frame);
            assert_eq!(cache.composed_bytes(), frame_size * originals.len());
        }
        for (index, ms) in [240, 320, 400].into_iter().enumerate() {
            let at = start + Duration::from_millis(ms);
            cache.seen.insert(Slot::member(1));
            let work = cache.prepare_at(&active, &[(1, 10)], &HashSet::new(), at);
            cache.deadline = work.deadline;
            let frame = cache
                .frame_slot_at(Slot::member(1), 10, &[], spec, at)
                .unwrap()
                .image;
            assert!(!frame.has_pixels());
            assert_eq!(frame.id, originals[index].id);
            let mut calls = 0;
            cache.paint_frame(Slot::member(1), frame.clone(), |tile| {
                calls += 1;
                assert!(!tile.has_pixels());
                true
            });
            assert_eq!(calls, 1);
            let mut restored = false;
            cache.paint_frame(Slot::member(1), frame, |tile| {
                assert_eq!(tile.id, originals[index].id);
                if !tile.has_pixels() {
                    return false;
                }
                assert_eq!(tile.as_bytes(0), originals[index].as_bytes(0));
                restored = true;
                true
            });
            assert!(restored);
        }
        let late = start + Duration::from_secs(36);
        let retired = cache.suspend_if_idle(late);
        assert_eq!(retired.len(), 2);
        assert_eq!(cache.composed_bytes(), 0);
        assert!(cache.refill_frame(Slot::member(1), &retired[0]).is_none());
        let last = &cache.frames[&Slot::member(1)].image;
        assert!(!last.has_pixels());
        let restored = cache.refill_frame(Slot::member(1), last).unwrap();
        assert_eq!(restored.id, originals[2].id);
        assert_eq!(restored.as_bytes(0), originals[2].as_bytes(0));
        assert!(cache.refill_frame(Slot::member(2), last).is_none());
    }

    #[test]
    fn a_covered_plate_keeps_its_painted_tile_and_resumes_without_downloading() {
        use std::time::Duration;
        let start = Instant::now();
        let mut cache = Cache::with_epoch(start);
        let spec = channel_spec();
        let bytes = Arc::new(animated_gif());
        cache.encoded.insert(10, bytes.clone());
        cache.finish_decode(10, &bytes, spec.height);
        let active = [(1, 10, true)];
        let members = [(1, 10)];
        let mut drawn = Vec::new();
        for ms in [0, 80, 160, 240, 320] {
            let at = start + Duration::from_millis(ms);
            cache.seen.insert(Slot::member(1));
            let work = cache.prepare_at(&active, &members, &HashSet::new(), at);
            assert!(work.deadline.is_some());
            cache.deadline = work.deadline;
            drawn.push(
                cache
                    .frame_slot_at(Slot::member(1), 10, &[], spec, at)
                    .unwrap()
                    .image,
            );
        }
        assert!(Arc::ptr_eq(&drawn[1], &drawn[4]));
        assert!(
            cache
                .suspend_if_idle(start + Duration::from_secs(2))
                .is_empty()
        );
        assert_eq!(cache.composed[&Slot::member(1)].frames.len(), 3);
        let before = cache.perf_size();
        let late = start + Duration::from_secs(35);
        let discarded = cache.suspend_if_idle(late);
        assert_eq!(discarded.len(), 2);
        assert!(!discarded.iter().any(|old| Arc::ptr_eq(old, &drawn[4])));
        assert!(cache.next_deadline().is_none());
        assert!(cache.playing_users().is_empty() && cache.animations.is_empty());
        assert!(cache.suspend_if_idle(late).is_empty());
        assert!(cache.perf_size().bytes < before.bytes / 2);
        assert_eq!(cache.perf_size().bytes, bytes.len() + 2 * 32 * 16 * 4);
        let wake = cache.prepare_at(&active, &members, &HashSet::new(), late);
        assert!(wake.fetch.is_empty());
        assert_eq!(wake.decode.len(), 1);
        let still = cache
            .frame_slot_at(Slot::member(1), 10, &[], spec, late)
            .unwrap();
        assert!(Arc::ptr_eq(&still.image, &drawn[4]));
        assert!(still.retired.is_none());
        cache.finish_decode(10, &bytes, spec.height);
        let again = cache.prepare_at(&active, &members, &HashSet::new(), late);
        assert!(again.deadline.is_some());
        assert_eq!(cache.frozen_index(1), Some(1));
        let next = late + Duration::from_millis(80);
        cache.seen.insert(Slot::member(1));
        cache.prepare_at(&active, &members, &HashSet::new(), next);
        assert_eq!(cache.frozen_index(1), Some(2));
    }

    #[test]
    fn a_frozen_source_frame_shared_across_users_is_counted_once() {
        let mut cache = Cache::default();
        let frame = Arc::new(StoredFrame::Plain(RgbaImage::new(16, 8)));
        cache.frozen.insert(Slot::member(1), (20, 0, frame.clone()));
        cache.frozen.insert(Slot::member(2), (20, 0, frame));
        assert_eq!(cache.perf_size().bytes, 16 * 8 * 4);
    }

    #[test]
    fn a_plate_past_the_budget_reuses_its_only_image_between_ticks() {
        let spec = Spec {
            width: 16,
            height: 8,
            mask_start: 0,
            scale: 1f32.to_bits(),
            tint: Some(0x845612),
            hovered: false,
            selected: false,
            placement: Placement::Channel,
        };
        let mut cache = Cache::default();
        let source = Clip::from_frames_scaled(
            [
                (
                    std::time::Duration::from_millis(100),
                    RgbaImage::from_pixel(16, 8, Rgba([23, 44, 55, 255])),
                ),
                (
                    std::time::Duration::from_millis(100),
                    RgbaImage::from_pixel(16, 8, Rgba([99, 77, 55, 255])),
                ),
            ],
            Some(8),
        )
        .unwrap();
        cache.animations.insert(10, Some(source.clone()));
        cache.active.insert(Slot::member(1));
        cache
            .frozen
            .insert(Slot::member(1), (10, 0, source.frames[0].clone()));
        let first = cache.frame(1, 10, &[], spec).unwrap();
        assert!(first.image.is_transient());
        // Simulate the other visible plates filling the atlas.
        cache.composed.insert(
            Slot::member(99),
            ComposedPlate {
                sku: 20,
                clip_gen: 0,
                spec,
                frames: HashMap::new(),
                painted: None,
                bytes: crate::hardware::budgets().nameplate_composed_bytes - cache.composed_bytes(),
            },
        );
        cache
            .frozen
            .insert(Slot::member(1), (10, 1, source.frames[1].clone()));
        let fallback = cache.frame(1, 10, &[], spec).unwrap();
        assert!(!fallback.image.is_transient());
        for _ in 0..4 {
            let again = cache.frame(1, 10, &[], spec).unwrap();
            assert!(Arc::ptr_eq(&again.image, &fallback.image));
            assert!(again.retired.is_none() && again.retired_extra.is_empty());
        }
        cache
            .frozen
            .insert(Slot::member(1), (10, 0, source.frames[0].clone()));
        assert!(Arc::ptr_eq(
            &cache.frame(1, 10, &[], spec).unwrap().image,
            &first.image
        ));
        assert_eq!(cache.composed[&Slot::member(1)].painted, Some(0));
        cache
            .frozen
            .insert(Slot::member(1), (10, 1, source.frames[1].clone()));
        assert!(Arc::ptr_eq(
            &cache.frame(1, 10, &[], spec).unwrap().image,
            &fallback.image
        ));
        assert_eq!(cache.composed[&Slot::member(1)].painted, None);
        let changed = cache
            .frame(
                1,
                10,
                &[],
                Spec {
                    hovered: true,
                    ..spec
                },
            )
            .unwrap();
        assert!(Arc::ptr_eq(
            changed.retired.as_ref().unwrap(),
            &fallback.image
        ));
        assert_eq!(changed.retired_extra.len(), 1);
        assert!(Arc::ptr_eq(&changed.retired_extra[0], &first.image));
    }

    #[test]
    fn inactive_clips_are_discarded_and_departed_members_release_cached_assets() {
        let mut cache = Cache::default();
        for sku in [10, 20, 30] {
            cache.animations.insert(sku, None);
            cache.encoded.insert(sku, Arc::new(vec![0]));
        }
        let pixel = Arc::new(StoredFrame::Plain(RgbaImage::new(1, 1)));
        let u1 = Slot::member(1);
        let u2 = Slot::member(2);
        let u3 = Slot::member(3);
        cache.frozen.insert(u2, (20, 3, pixel.clone()));
        cache.frozen.insert(u3, (30, 4, pixel));
        cache.seen.insert(u1);
        let cleanup = cache.prepare(&[(1, 10, true)], &[(1, 10), (2, 20)], &HashSet::new());
        assert_eq!(cache.animations.len(), 1);
        assert!(cache.animations.contains_key(&10));
        assert!(cache.frozen.contains_key(&u2));
        assert!(!cache.frozen.contains_key(&u3));
        assert_eq!(cleanup.forgotten, [30]);
        assert_eq!(cache.encoded.len(), 2);
    }

    /// A clip of `frames` frames of `side` x `side` pixels, 100 ms each.
    fn clip(frames: usize, side: u32) -> Arc<Clip> {
        nameplate_animation::Clip::from_frames((0..frames).map(|_| {
            (
                std::time::Duration::from_millis(100),
                StoredFrame::Plain(RgbaImage::new(side, side)),
            )
        }))
        .unwrap()
    }

    #[test]
    fn only_a_plate_painted_on_screen_plays_and_keeps_its_clip() {
        let mut cache = Cache::default();
        cache.animations.insert(10, Some(clip(3, 4)));
        cache.animations.insert(20, Some(clip(3, 4)));
        cache.seen.insert(Slot::member(1));
        let members = [(1, 10), (2, 20)];
        let work = cache.prepare(&[(1, 10, false), (2, 20, false)], &members, &HashSet::new());
        assert!(cache.animations.contains_key(&10));
        assert!(
            !cache.animations.contains_key(&20),
            "user 2 was not painted"
        );
        assert!(
            cache
                .clocks
                .get(&Slot::member(1))
                .is_some_and(|(_, clock)| clock.playing)
        );
        assert!(!cache.clocks.contains_key(&Slot::member(2)));
        assert!(work.deadline.is_some());
        // Nothing painted since: the plate left the screen, so it stops and nothing wakes.
        let work = cache.prepare(&[(1, 10, false), (2, 20, false)], &members, &HashSet::new());
        assert!(cache.animations.is_empty());
        assert!(work.deadline.is_none());
        assert!(work.decode.is_empty() && work.fetch.is_empty());
    }

    /// A looping GIF of three 80 ms frames.
    fn animated_gif() -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            encoder
                .set_repeat(image::codecs::gif::Repeat::Infinite)
                .unwrap();
            let frames = (0..3).map(|i| {
                image::Frame::from_parts(
                    RgbaImage::from_pixel(32, 16, Rgba([i * 40, 120, 200, 255])),
                    0,
                    0,
                    image::Delay::from_numer_denom_ms(80, 1),
                )
            });
            encoder.encode_frames(frames).unwrap();
        }
        bytes
    }

    /// One render of a plate on screen that always plays: the downloads it asks for go through `request_image_in`, the
    /// decodes it starts finish at once. Returns how many downloads went out.
    fn render_playing(
        cache: &mut Cache,
        images: &mut super::super::image_retry::Images,
        requested: &mut HashSet<String>,
    ) -> usize {
        cache.seen.insert(Slot::member(1));
        let work = cache.prepare(&[(1, 10, true)], &[(1, 10)], &HashSet::new());
        let mut sent = 0;
        for sku in work.fetch {
            super::super::request_image_in(
                images,
                requested,
                |_| sent += 1,
                animation_key(sku),
                format!("https://cdn.discordapp.com/media/v1/collectibles-shop/{sku}/animated"),
            );
        }
        for (sku, bytes, height) in work.decode {
            cache.decoding.remove(&sku);
            cache
                .animations
                .insert(sku, nameplate_animation::decode_for_height(&bytes, height));
        }
        sent
    }

    #[test]
    fn a_plate_plays_again_after_a_critical_release_let_go_of_its_animation() {
        let mut images = super::super::image_retry::Images::default();
        let mut requested = HashSet::new();
        let mut cache = Cache::default();
        assert_eq!(render_playing(&mut cache, &mut images, &mut requested), 1);
        assert!(animation_arrived(
            &mut cache,
            &mut images.retries,
            &animation_key(10),
            animated_gif()
        ));
        render_playing(&mut cache, &mut images, &mut requested);
        render_playing(&mut cache, &mut images, &mut requested);
        assert_eq!(cache.playing, [Slot::member(1)]);
        // `memory_release`'s critical release takes the clip and the downloaded file.
        let retired = release_all(&mut cache, &mut requested);
        assert!(cache.encoded.is_empty() && cache.animations.is_empty());
        assert!(cache.playing.is_empty());
        drop(retired);
        // Drawn again, the plate asks for its animation once more, and plays when it is back.
        assert_eq!(
            render_playing(&mut cache, &mut images, &mut requested),
            1,
            "the released animation is downloaded again"
        );
        assert!(animation_arrived(
            &mut cache,
            &mut images.retries,
            &animation_key(10),
            animated_gif()
        ));
        render_playing(&mut cache, &mut images, &mut requested);
        render_playing(&mut cache, &mut images, &mut requested);
        assert_eq!(cache.playing, [Slot::member(1)]);
        let clip = cache.animations[&10].clone().unwrap();
        assert_eq!(clip.frames.len(), 3);
        let (_, clock) = &cache.clocks[&Slot::member(1)];
        assert!(clock.playing);
        // Its clock runs from the start again and a wake is set for the next frame.
        let ms = std::time::Duration::from_millis;
        assert!(clock.elapsed < ms(80));
        assert_ne!(
            clip.frame_at(clock.elapsed),
            clip.frame_at(clock.elapsed + ms(80))
        );
        cache.seen.insert(Slot::member(1));
        let work = cache.prepare(&[(1, 10, true)], &[(1, 10)], &HashSet::new());
        assert!(work.deadline.is_some());
        // 100 ms on, the plate shows its next frame.
        let shown = cache.frozen[&Slot::member(1)].1;
        cache.epoch -= ms(100);
        render_playing(&mut cache, &mut images, &mut requested);
        assert_ne!(cache.frozen[&Slot::member(1)].1, shown);
    }

    #[test]
    fn an_arrived_animation_is_no_longer_in_flight() {
        let mut images = super::super::image_retry::Images::default();
        let key = animation_key(10);
        images.retries.sent(&key, "https://cdn.discordapp.com/x");
        let mut cache = Cache::default();
        assert!(animation_arrived(
            &mut cache,
            &mut images.retries,
            &key,
            vec![1]
        ));
        assert!(!images.retries.is_tracked(&key));
        assert!(!animation_arrived(
            &mut cache,
            &mut images.retries,
            "nameplate-animation:x",
            vec![1]
        ));
    }

    #[test]
    fn a_plate_coming_into_view_asks_for_another_prepare_once() {
        let source = RgbaImage::from_pixel(4, 4, Rgba([255, 0, 0, 255]));
        let mut encoded = std::io::Cursor::new(Vec::new());
        source
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        let spec = Spec {
            width: 8,
            height: 4,
            mask_start: 0f32.to_bits(),
            scale: 1f32.to_bits(),
            tint: None,
            hovered: false,
            selected: false,
            placement: Placement::MemberList,
        };
        let mut cache = Cache::default();
        assert!(
            cache
                .frame(1, 2, encoded.get_ref(), spec)
                .unwrap()
                .newly_seen
        );
        cache.prepare(&[], &[(1, 2)], &HashSet::new());
        assert!(
            !cache
                .frame(1, 2, encoded.get_ref(), spec)
                .unwrap()
                .newly_seen
        );
    }

    #[test]
    fn clips_past_the_budget_stay_still_until_the_playing_set_changes() {
        // Fill the full clip budget with one clip so the second active clip overflows into `over_budget`.
        let frames_for_budget = CLIP_BUDGET / (512 * 512 * 4);
        let big = clip(frames_for_budget, 512);
        assert_eq!(clip_bytes(&big), CLIP_BUDGET);
        let mut cache = Cache::default();
        cache.animations.insert(10, Some(big.clone()));
        cache.animations.insert(20, Some(big));
        cache.encoded.insert(20, Arc::new(vec![0]));
        let members = [(1, 10), (2, 20)];
        let active = [(1, 10, false), (2, 20, false)];
        cache.seen.extend([Slot::member(1), Slot::member(2)]);
        let work = cache.prepare(&active, &members, &HashSet::new());
        assert!(cache.animations.contains_key(&10));
        assert!(!cache.animations.contains_key(&20));
        assert!(work.decode.is_empty(), "no room: not decoded again");
        cache.seen.extend([Slot::member(1), Slot::member(2)]);
        let work = cache.prepare(&active, &members, &HashSet::new());
        assert!(work.decode.is_empty());
        // The first plate left the screen: the second may play now.
        cache.seen.insert(Slot::member(2));
        let work = cache.prepare(&active, &members, &HashSet::new());
        assert_eq!(work.decode.len(), 1);
        assert_eq!(work.decode[0].0, 20);
        // Even a single clip larger than `CLIP_BUDGET` stays playing instead of self-evicting.
        let oversized = clip(frames_for_budget + 1, 512);
        assert!(clip_bytes(&oversized) > CLIP_BUDGET);
        let mut solo = Cache::default();
        solo.animations.insert(30, Some(oversized));
        solo.seen.insert(Slot::member(3));
        let _ = solo.prepare(&[(3, 30, true)], &[(3, 30)], &HashSet::new());
        assert!(solo.animations.contains_key(&30));
        assert!(!solo.over_budget.contains(&30));
    }

    #[test]
    fn a_tick_redraws_only_the_views_the_playing_plates_are_drawn_in() {
        let members_view = EntityId::from(7u64);
        let mut cache = Cache::default();
        cache.animations.insert(10, Some(clip(3, 4)));
        cache.drawn_in.insert(Slot::member(1), Some(members_view));
        cache
            .drawn_in
            .insert(Slot::member(2), Some(EntityId::from(8u64)));
        cache.seen.extend([Slot::member(1), Slot::member(2)]);
        cache.prepare(&[(1, 10, false)], &[(1, 10), (2, 20)], &HashSet::new());
        assert_eq!(cache.playing_views(), Some(vec![members_view]));
        // Drawn where no region view was being built: only the main view's redraw reaches it.
        cache.drawn_in.insert(Slot::member(1), None);
        assert_eq!(cache.playing_views(), None);
    }

    #[test]
    fn a_looping_frame_is_scaled_once_and_let_go_with_its_clip() {
        let spec = Spec {
            width: 8,
            height: 4,
            mask_start: 0f32.to_bits(),
            scale: 1f32.to_bits(),
            tint: None,
            hovered: false,
            selected: false,
            placement: Placement::MemberList,
        };
        let mut cache = Cache::default();
        cache.animations.insert(10, Some(clip(3, 16)));
        cache.seen.insert(Slot::member(1));
        cache.prepare(&[(1, 10, false)], &[(1, 10)], &HashSet::new());
        cache.frame(1, 10, &[], spec).unwrap();
        // The same frame painted again, now hovered: the scaled picture is reused.
        cache
            .frame(
                1,
                10,
                &[],
                Spec {
                    hovered: true,
                    ..spec
                },
            )
            .unwrap();
        assert_eq!(cache.scaled.len(), 1);
        assert_eq!(cache.scaled.values().next().unwrap().height(), 4);
        // The plate stops playing and its clip goes: so do its scaled frames.
        cache.prepare(&[], &[(1, 10)], &HashSet::new());
        assert!(cache.scaled.is_empty());
    }

    #[test]
    fn a_plate_in_a_view_that_was_not_built_again_stays_on_screen() {
        let shown = EntityId::from(7u64);
        let ticking = EntityId::from(8u64);
        let mut cache = Cache::default();
        cache.drawn_in.insert(Slot::member(1), Some(shown));
        cache.drawn_in.insert(Slot::member(2), Some(ticking));
        cache.seen.extend([Slot::member(1), Slot::member(2)]);
        cache.prepare(&[], &[(1, 10), (2, 20)], &HashSet::new());
        // Only the ticking view was built and painted its plate; the other view's last frame was reused.
        cache.seen.insert(Slot::member(2));
        cache.prepare(&[], &[(1, 10), (2, 20)], &HashSet::from([shown]));
        assert!(cache.visible.contains(&Slot::member(1)));
        assert!(cache.visible.contains(&Slot::member(2)));
        // Built again without the plate: it left the screen.
        cache.prepare(&[], &[(1, 10), (2, 20)], &HashSet::new());
        assert!(!cache.visible.contains(&Slot::member(1)));
    }

    #[test]
    fn plates_out_of_step_share_the_ticks_of_their_shortest_frame() {
        let epoch = Instant::now();
        let ms = std::time::Duration::from_millis;
        let grid = ms(40);
        // Two plates whose frames change 5 ms apart wake on the same tick.
        assert_eq!(
            shared_tick(epoch + ms(85), epoch, grid, epoch + ms(50)),
            epoch + ms(120)
        );
        assert_eq!(
            shared_tick(epoch + ms(90), epoch, grid, epoch + ms(50)),
            epoch + ms(120)
        );
        // A wake already due goes to the next tick after now.
        assert_eq!(
            shared_tick(epoch + ms(10), epoch, grid, epoch + ms(80)),
            epoch + ms(120)
        );
        // Clips of 100 ms frames tick at most ten times a second.
        let mut cache = Cache::default();
        cache.animations.insert(10, Some(clip(3, 4)));
        cache.seen.insert(Slot::member(1));
        let work = cache.prepare(&[(1, 10, false)], &[(1, 10)], &HashSet::new());
        let since = work.deadline.unwrap().duration_since(cache.epoch);
        assert_eq!(since.as_nanos() % ms(100).as_nanos(), 0);
    }

    #[test]
    fn plates_out_of_step_wake_at_most_once_per_sixtieth_of_a_second() {
        let mut cache = Cache::default();
        cache.animations.insert(10, Some(clip(3, 4)));
        cache.seen.insert(Slot::member(1));
        let asked = Instant::now();
        let work = cache.prepare(&[(1, 10, false)], &[(1, 10)], &HashSet::new());
        let wake = work.deadline.unwrap();
        assert!(wake.duration_since(asked) >= std::time::Duration::from_nanos(16_666_667));
    }

    #[test]
    fn replaced_and_removed_posters_return_their_gpu_images_for_release() {
        let source = RgbaImage::from_pixel(20, 20, Rgba([255, 0, 0, 255]));
        let mut encoded = std::io::Cursor::new(Vec::new());
        source
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        let spec = Spec {
            width: 40,
            height: 20,
            mask_start: 0f32.to_bits(),
            scale: 1f32.to_bits(),
            tint: None,
            hovered: false,
            selected: false,
            placement: Placement::MemberList,
        };
        let mut cache = Cache::default();
        let first = cache.frame(1, 2, encoded.get_ref(), spec).unwrap();
        assert!(first.retired.is_none());
        let same = cache.frame(1, 2, encoded.get_ref(), spec).unwrap();
        assert!(same.retired.is_none());
        assert!(Arc::ptr_eq(&first.image, &same.image));
        let changed = cache
            .frame(
                1,
                2,
                encoded.get_ref(),
                Spec {
                    selected: true,
                    ..spec
                },
            )
            .unwrap();
        assert!(Arc::ptr_eq(&first.image, changed.retired.as_ref().unwrap()));
        let cleanup = cache.prepare(&[], &[], &HashSet::new());
        assert_eq!(cleanup.retired.len(), 1);
        assert!(Arc::ptr_eq(&changed.image, &cleanup.retired[0]));
        assert_eq!(cache.retired_frames, 2);
        assert!(cache.frames.is_empty());
        assert!(cache.decoded.is_empty());
    }

    #[test]
    fn member_mask_and_state_opacities_follow_source() {
        assert_eq!(
            gradient_alpha(0.2, false, false, Placement::MemberList),
            20. / 255.
        );
        assert_eq!(
            gradient_alpha(1., false, false, Placement::MemberList),
            77. / 255.
        );
        assert_eq!(
            (gradient_alpha(1., true, false, Placement::MemberList) * 255.).round(),
            102.
        );
        assert_eq!(
            gradient_alpha(1., true, true, Placement::MemberList),
            128. / 255.
        );
        assert_eq!(
            gradient_alpha(1., true, false, Placement::Channel),
            51. / 255.
        );
        assert_eq!(
            gradient_alpha(1., false, true, Placement::Channel),
            128. / 255.
        );
        let source = RgbaImage::from_pixel(200, 20, Rgba([255, 255, 255, 255]));
        let spec = Spec {
            width: 200,
            height: 20,
            mask_start: 50f32.to_bits(),
            scale: 1f32.to_bits(),
            tint: Some(0),
            hovered: false,
            selected: false,
            placement: Placement::MemberList,
        };
        let image = compose(&source, spec);
        assert!(image.get_pixel(20, 10)[3] < image.get_pixel(120, 10)[3]);
        let selected = compose(
            &source,
            Spec {
                selected: true,
                ..spec
            },
        );
        assert!(selected.get_pixel(120, 10)[3] > image.get_pixel(120, 10)[3]);
    }

    /// The opacities read off the original's member rows, hovered and not, at the places without its picture.
    #[test]
    fn a_member_rows_tint_matches_the_original() {
        let measured = [
            (
                false,
                [(0.3, 0.106), (0.4, 0.129), (0.5, 0.148), (0.6, 0.184)],
            ),
            (
                true,
                [(0.3, 0.101), (0.4, 0.124), (0.5, 0.147), (0.6, 0.204)],
            ),
        ];
        for (hovered, points) in measured {
            for (position, alpha) in points {
                let drawn = gradient_alpha(position, hovered, false, Placement::MemberList);
                assert!(
                    (drawn - alpha).abs() < 0.01,
                    "hovered {hovered} at {position}: {drawn}"
                );
            }
        }
    }

    /// `.img_AFi54G.channel_AFi54G.hover_AFi54G{opacity:.4}`, and `.9` for a selected row, hovered or not.
    #[test]
    fn a_hovered_direct_message_dims_its_picture() {
        let source = RgbaImage::from_pixel(8, 4, Rgba([255, 255, 255, 255]));
        let alpha = |hovered, selected, placement| {
            let spec = Spec {
                width: 8,
                height: 4,
                mask_start: 0f32.to_bits(),
                scale: 1f32.to_bits(),
                tint: None,
                hovered,
                selected,
                placement,
            };
            plate_bgra(&source, spec).get_pixel(4, 2)[3]
        };
        assert_eq!(alpha(true, false, Placement::Channel), 102);
        assert_eq!(alpha(true, true, Placement::Channel), 230);
        assert_eq!(alpha(true, false, Placement::MemberList), 153);
    }

    #[test]
    fn voice_regression_motif_fits_and_mask_reaches_the_right_edge() {
        let art = RgbaImage::from_pixel(160, 32, Rgba([255, 0, 0, 255]));
        for width in [80, 320] {
            let spec = Spec {
                width,
                height: 32,
                mask_start: 150f32.to_bits(),
                scale: 1f32.to_bits(),
                tint: Some(0x0000ff),
                hovered: false,
                selected: false,
                placement: Placement::VoiceRow,
            };
            let out = compose_scaled(&art, spec);
            assert_eq!(out, compose(&art, spec));
            assert!(out.get_pixel(width - 1, 16)[0] > 200);
            assert!(out.get_pixel(10, 16)[3] > 0);
            if width == 80 {
                assert_eq!(out.get_pixel(79, 7)[0], 0);
                assert!(out.get_pixel(0, 8)[0] > 0);
                assert_eq!(out.get_pixel(79, 24)[0], 0);
            } else {
                assert_eq!(out.get_pixel(159, 16)[0], 0);
                assert!(out.get_pixel(160, 16)[0] > 0);
            }
        }
    }

    #[test]
    fn posters_fit_the_height_and_align_to_the_right() {
        let source = RgbaImage::from_pixel(20, 20, Rgba([255, 0, 0, 255]));
        let spec = Spec {
            width: 40,
            height: 20,
            mask_start: 0f32.to_bits(),
            scale: 1f32.to_bits(),
            tint: None,
            hovered: false,
            selected: false,
            placement: Placement::MemberList,
        };
        let image = compose(&source, spec);
        assert_eq!(image.get_pixel(19, 10).0, [0; 4]);
        assert_eq!(image.get_pixel(20, 10).0, [255, 0, 0, 153]);
        assert_eq!(image.get_pixel(39, 10).0, [255, 0, 0, 153]);
    }

    #[test]
    fn composed_animated_frames_reuse_render_images_and_retire_on_spec_or_stop() {
        let spec = Spec {
            width: 16,
            height: 8,
            mask_start: 0f32.to_bits(),
            scale: 1f32.to_bits(),
            tint: None,
            hovered: false,
            selected: false,
            placement: Placement::Channel,
        };
        let mut cache = Cache::default();
        // Pre-scaled clip matching spec.height: no duplicate entries added to `scaled`.
        let pre_scaled = Clip::from_frames_scaled(
            [
                (
                    std::time::Duration::from_millis(100),
                    StoredFrame::Plain(RgbaImage::from_pixel(16, 8, Rgba([10, 20, 30, 255]))),
                ),
                (
                    std::time::Duration::from_millis(100),
                    StoredFrame::Plain(RgbaImage::new(16, 8)),
                ),
            ],
            Some(8),
        )
        .unwrap();
        cache.animations.insert(10, Some(pre_scaled));
        cache.seen.insert(Slot::member(1));
        cache.prepare(&[(1, 10, true)], &[(1, 10)], &HashSet::new());

        let f1 = cache.frame(1, 10, &[], spec).unwrap();
        assert!(cache.scaled.is_empty());
        assert!(f1.retired.is_none() && f1.retired_extra.is_empty());

        // Painting the same animated frame again returns the exact cached RenderImage.
        let f2 = cache.frame(1, 10, &[], spec).unwrap();
        assert!(Arc::ptr_eq(&f1.image, &f2.image));
        assert!(f2.retired.is_none() && f2.retired_extra.is_empty());

        // Changing hover retires the old composed frames cleanly.
        let f3 = cache
            .frame(
                1,
                10,
                &[],
                Spec {
                    hovered: true,
                    ..spec
                },
            )
            .unwrap();
        assert_eq!(f3.retired_extra.len(), 1);
        assert!(Arc::ptr_eq(&f1.image, &f3.retired_extra[0]));

        // Stopping playback retires all remaining composed frames.
        let cleanup = cache.prepare(&[], &[(1, 10)], &HashSet::new());
        assert_eq!(cleanup.retired.len(), 1);
        assert!(Arc::ptr_eq(&f3.image, &cleanup.retired[0]));
        assert!(cache.composed.is_empty());
    }

    /// The account panel blinked: once its plate had played on hover, its still was kept with the playing frames, which
    /// every `prepare` let go of, so a reused panel drew a frame dropped from the atlas. A stopped plate's still stays.
    #[test]
    fn a_plate_stopped_on_a_frame_keeps_its_still_through_prepares() {
        let spec = Spec {
            width: 16,
            height: 8,
            mask_start: 0f32.to_bits(),
            scale: 1f32.to_bits(),
            tint: None,
            hovered: false,
            selected: false,
            placement: Placement::Account { light: false },
        };
        let mut cache = Cache::default();
        let clip = Clip::from_frames_scaled(
            [
                (
                    std::time::Duration::from_millis(100),
                    StoredFrame::Plain(RgbaImage::from_pixel(16, 8, Rgba([10, 20, 30, 255]))),
                ),
                (
                    std::time::Duration::from_millis(100),
                    StoredFrame::Plain(RgbaImage::new(16, 8)),
                ),
            ],
            Some(8),
        )
        .unwrap();
        let panel = ACCOUNT_PANEL_SLOT;
        let panel_slot = Slot::from_legacy_id(panel);
        cache.animations.insert(10, Some(clip));
        cache.seen.insert(panel_slot);
        // Hovered: the plate plays, its frame goes with the clip's.
        cache.prepare(&[(panel, 10, true)], &[(panel, 10)], &HashSet::new());
        cache.frame(panel, 10, &[], spec).unwrap();
        assert!(cache.composed.contains_key(&panel_slot));

        // The pointer leaves: the playing frames go, the plate stops on a frame.
        cache.prepare(&[], &[(panel, 10)], &HashSet::new());
        assert!(cache.frozen.contains_key(&panel_slot));
        let still = cache.frame(panel, 10, &[], spec).unwrap();
        assert!(cache.composed.is_empty());

        // The window is drawn again and again (a stream playing elsewhere): each prepare keeps the still, and the
        // panel paints that same picture.
        for _ in 0..3 {
            cache.seen.insert(panel_slot);
            let preparation = cache.prepare(&[], &[(panel, 10)], &HashSet::new());
            assert!(preparation.retired.is_empty());
            let again = cache.frame(panel, 10, &[], spec).unwrap();
            assert!(Arc::ptr_eq(&still.image, &again.image));
            assert!(again.retired.is_none() && again.retired_extra.is_empty());
        }
    }

    #[test]
    fn same_user_keeps_independent_composed_plates_across_surfaces() {
        let mut cache = Cache::default();
        let clip = clip(3, 16);
        cache.animations.insert(10, Some(clip));
        let member_slot = Slot::new(42, Surface::MemberList);
        let voice_slot = Slot::new(42, Surface::VoiceRow);
        let account_slot = Slot::new(42, Surface::Account);
        let members = [(member_slot, 10), (voice_slot, 10), (account_slot, 10)];
        let active = [
            (member_slot, 10, true),
            (voice_slot, 10, true),
            (account_slot, 10, true),
        ];
        cache.seen.extend([member_slot, voice_slot, account_slot]);
        let prep = cache.prepare_slots(&active, &members, &HashSet::new());
        assert!(prep.retired.is_empty());

        let base_spec = Spec {
            width: 224,
            height: 42,
            mask_start: 100f32.to_bits(),
            scale: 1f32.to_bits(),
            tint: None,
            hovered: false,
            selected: false,
            placement: Placement::MemberList,
        };
        let voice_spec = Spec {
            width: 190,
            height: 32,
            placement: Placement::VoiceRow,
            ..base_spec
        };
        let account_spec = Spec {
            width: 240,
            height: 56,
            mask_start: 0,
            placement: Placement::Account { light: false },
            ..base_spec
        };

        let f_m = cache.frame_slot(member_slot, 10, &[], base_spec).unwrap();
        let f_v = cache.frame_slot(voice_slot, 10, &[], voice_spec).unwrap();
        let f_a = cache
            .frame_slot(account_slot, 10, &[], account_spec)
            .unwrap();
        assert!(f_m.retired.is_none() && f_m.retired_extra.is_empty());
        assert!(f_v.retired.is_none() && f_v.retired_extra.is_empty());
        assert!(f_a.retired.is_none() && f_a.retired_extra.is_empty());
        assert_eq!(cache.composed.len(), 3);

        // Next paint across all three surfaces hits the exact cached GPU textures without eviction.
        let f_m2 = cache.frame_slot(member_slot, 10, &[], base_spec).unwrap();
        let f_v2 = cache.frame_slot(voice_slot, 10, &[], voice_spec).unwrap();
        let f_a2 = cache
            .frame_slot(account_slot, 10, &[], account_spec)
            .unwrap();
        assert!(Arc::ptr_eq(&f_m.image, &f_m2.image));
        assert!(Arc::ptr_eq(&f_v.image, &f_v2.image));
        assert!(Arc::ptr_eq(&f_a.image, &f_a2.image));
    }

    #[test]
    fn multi_height_surfaces_upgrade_decode_without_evicting_active_clip() {
        let mut cache = Cache::default();
        let gif = animated_gif();
        let sku = 10;
        let voice_slot = Slot::new(7, Surface::VoiceRow);
        let account_slot = Slot::new(7, Surface::Account);
        let members = [(voice_slot, sku), (account_slot, sku)];
        let active = [(voice_slot, sku, true), (account_slot, sku, true)];

        cache.encoded.insert(sku, Arc::new(gif.clone()));
        // Only VoiceRow painted initially (32px).
        cache.slot_heights.insert(voice_slot, (sku, 32));
        cache.seen.insert(voice_slot);
        let prep1 = cache.prepare_slots(&active, &members, &HashSet::new());
        assert_eq!(prep1.decode.len(), 1);
        assert_eq!(prep1.decode[0].2, 32);
        cache.finish_decode(sku, &gif, 32);

        // Now Account also paints at 56px alongside VoiceRow (32px).
        cache.slot_heights.insert(voice_slot, (sku, 32));
        cache.slot_heights.insert(account_slot, (sku, 56));
        cache.seen.extend([voice_slot, account_slot]);
        let prep2 = cache.prepare_slots(&active, &members, &HashSet::new());
        // Existing 32px clip remains active & non-evicted while 56px upgrade decode is queued.
        assert!(cache.animations.contains_key(&sku));
        assert!(prep2.retired.is_empty());
        assert_eq!(prep2.decode.len(), 1);
        assert_eq!(prep2.decode[0].2, 56);

        // Before the background decode finishes, preparing again must not re-queue or drop the clip.
        cache.seen.extend([voice_slot, account_slot]);
        let prep3 = cache.prepare_slots(&active, &members, &HashSet::new());
        assert!(cache.animations.contains_key(&sku));
        assert!(prep3.decode.is_empty());

        // Background decode finishes at height 56 -> no further decode churn across subsequent frames.
        cache.finish_decode(sku, &gif, 56);
        assert_eq!(
            cache.animations[&sku].as_ref().unwrap().scaled_height,
            Some(56)
        );
        cache.seen.extend([voice_slot, account_slot]);
        let prep4 = cache.prepare_slots(&active, &members, &HashSet::new());
        assert!(prep4.decode.is_empty());
    }

    #[test]
    fn zero_sku_custom_plate_retains_static_frame_across_prepare() {
        let source = RgbaImage::from_pixel(16, 16, Rgba([10, 200, 100, 255]));
        let mut encoded = std::io::Cursor::new(Vec::new());
        source
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        let voice_slot = Slot::new(99, Surface::VoiceRow);
        let spec = Spec {
            width: 180,
            height: 32,
            mask_start: 0,
            scale: 1f32.to_bits(),
            tint: None,
            hovered: false,
            selected: false,
            placement: Placement::VoiceRow,
        };
        let mut cache = Cache::default();
        let first = cache
            .frame_slot(voice_slot, 0, encoded.get_ref(), spec)
            .unwrap();
        let prep = cache.prepare_slots(&[], &[(voice_slot, 0)], &HashSet::new());
        assert!(prep.retired.is_empty());
        assert_eq!(cache.frames.len(), 1);
        let second = cache
            .frame_slot(voice_slot, 0, encoded.get_ref(), spec)
            .unwrap();
        assert!(Arc::ptr_eq(&first.image, &second.image));
    }

    #[test]
    fn account_placement_uses_full_width_gradient_and_account_artwork_opacity() {
        let dark_left = gradient_alpha(0.0, false, false, Placement::Account { light: false });
        let dark_right = gradient_alpha(1.0, false, false, Placement::Account { light: false });
        let light_right = gradient_alpha(1.0, false, false, Placement::Account { light: true });
        assert!((dark_left - 26. / 255.).abs() < 1e-6);
        assert!((dark_right - 102. / 255.).abs() < 1e-6);
        assert!((light_right - 77. / 255.).abs() < 1e-6);

        // Hovered account placement keeps the same gradient alpha rather than member-list hover ramps.
        assert_eq!(
            gradient_alpha(0.5, true, false, Placement::Account { light: false }),
            gradient_alpha(0.5, false, false, Placement::Account { light: false })
        );

        let art = RgbaImage::from_fn(2, 1, |x, _| {
            if x == 1 {
                Rgba([200, 100, 50, 255])
            } else {
                Rgba([0, 0, 0, 0])
            }
        });
        let spec = Spec {
            width: 4,
            height: 1,
            mask_start: 0,
            scale: 1f32.to_bits(),
            tint: Some(0x336699),
            hovered: false,
            selected: false,
            placement: Placement::Account { light: false },
        };
        let out = compose_scaled(&art, spec);
        // Far left has no artwork pixel yet, so its alpha is solely the account gradient (~0x1A..0x24).
        assert!(out.get_pixel(0, 0)[3] >= 26 && out.get_pixel(0, 0)[3] <= 40);
        // Rightmost pixel blends opaque artwork at 0.4 opacity over the end-stop tint.
        let right = out.get_pixel(3, 0);
        let backdrop = gradient_alpha(3.5 / 4.0, false, false, spec.placement);
        let expected_alpha = ((0.4f32 + backdrop * 0.6) * 255.).round() as u8;
        assert!((right[3] as i16 - expected_alpha as i16).abs() <= 1);
    }

    #[test]
    fn nameplate_animation_follows_focus_visibility_and_always_animate() {
        // Hidden / minimized: never animate, even with AlwaysAnimate and hover/selection.
        assert!(!should_animate_nameplate(
            false, false, false, false, false, true
        ));
        assert!(!should_animate_nameplate(
            false, false, false, true, true, true
        ));
        assert!(!should_animate_nameplate(
            false, false, true, true, false, true
        ));
        assert!(!should_animate_nameplate(
            false, false, false, true, false, false
        ));

        // Visible & unfocused: AlwaysAnimate keeps playing; official mode pauses.
        assert!(should_animate_nameplate(
            false, true, false, false, false, true
        ));
        assert!(should_animate_nameplate(
            false, true, true, false, false, true
        ));
        assert!(!should_animate_nameplate(
            false, true, false, true, true, false
        ));

        // Focused: AlwaysAnimate plays regardless of hover/selection or reduced motion.
        assert!(should_animate_nameplate(
            true, true, false, false, false, true
        ));
        assert!(should_animate_nameplate(
            true, true, true, false, false, true
        ));

        // Focused without AlwaysAnimate: requires hover or selection and no reduced motion.
        assert!(!should_animate_nameplate(
            true, true, false, false, false, false
        ));
        assert!(should_animate_nameplate(
            true, true, false, true, false, false
        ));
        assert!(should_animate_nameplate(
            true, true, false, false, true, false
        ));
        assert!(!should_animate_nameplate(
            true, true, true, true, true, false
        ));
    }

    #[test]
    fn suspend_if_idle_keeps_last_painted_frame_per_surface_and_stops_clock() {
        let spec = Spec {
            width: 16,
            height: 8,
            mask_start: 0,
            scale: 1,
            tint: None,
            hovered: true,
            selected: false,
            placement: Placement::MemberList,
        };
        let start = Instant::now();
        let mut cache = Cache::with_epoch(start);
        let member_slot = Slot::new(42, Surface::MemberList);
        let account_slot = Slot::new(42, Surface::Account);
        cache.animations.insert(10, Some(clip(3, 8)));
        cache.seen.extend([member_slot, account_slot]);
        cache.prepare_slots_at(
            &[(member_slot, 10, true), (account_slot, 10, true)],
            &[(member_slot, 10), (account_slot, 10)],
            &HashSet::new(),
            start,
        );
        let f_member = cache
            .frame_slot_at(member_slot, 10, &[], spec, start)
            .unwrap();
        let f_account = cache
            .frame_slot_at(account_slot, 10, &[], spec, start)
            .unwrap();
        assert_eq!(cache.composed.len(), 2);

        // Before HIDDEN_DETACH_AFTER, nothing is suspended.
        assert!(
            cache
                .suspend_if_idle(start + std::time::Duration::from_secs(2))
                .is_empty()
        );
        assert_eq!(cache.composed.len(), 2);

        // Past HIDDEN_DETACH_AFTER, composed loops drain, clocks suspend, and each surface retains its painted frame.
        let _retired = cache.suspend_if_idle(
            start
                + super::super::memory_release::HIDDEN_DETACH_AFTER
                + std::time::Duration::from_secs(1),
        );
        assert!(cache.composed.is_empty());
        assert!(cache.playing.is_empty());
        assert!(cache.animations.is_empty());
        assert!(Arc::ptr_eq(
            &cache.frames[&member_slot].image,
            &f_member.image
        ));
        assert!(Arc::ptr_eq(
            &cache.frames[&account_slot].image,
            &f_account.image
        ));
    }
}
