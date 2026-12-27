//! Pure deterministic state machine and budget rules for independent Join Call / Leave Call
//! sounds. Decoupled from GPUI and live sockets so timers, reconnects, channel switches,
//! `ExitSounds` fallback, second-click cancellation, and mic suppression are unit-testable.

/// Delay after actual TX readiness before playing the Join Call sound.
pub const JOIN_READY_DELAY_MS: u64 = 400;
/// Maximum total disconnect grace window (audio + tail) from the first Disconnect click.
pub const LEAVE_MAX_TOTAL_MS: u64 = 5_000;
/// Safety tail appended after the Leave Call clip so the final Opus frames flush cleanly.
pub const LEAVE_TAIL_MS: u64 = 150;
/// Maximum playable Leave Call clip duration inside the 5,000 ms total budget.
pub const LEAVE_MAX_AUDIO_MS: u64 = LEAVE_MAX_TOTAL_MS - LEAVE_TAIL_MS;
/// Existing `ExitSounds` plugin grace delay.
pub const EXIT_SOUNDS_DELAY_MS: u64 = 750;
/// Short per-user cooldown preventing rapid reconnect spam for friend join/leave sounds.
pub const FRIEND_EVENT_COOLDOWN_MS: u64 = 4_000;

/// Playback plan for a per-friend custom Join/Leave sound (STRICTLY local monitor only).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FriendCallEventPlan {
    pub user_id: u64,
    pub kind: crate::soundboard::contract::CallEventSlotKind,
    pub gain: f32,
    pub local_monitor_only: bool,
}

/// Per-user, per-event cooldown tracker for custom friend Join/Leave sounds.
#[derive(Clone, Debug, Default)]
pub struct FriendEventCooldowns {
    last_played_ms:
        std::collections::HashMap<(u64, crate::soundboard::contract::CallEventSlotKind), u64>,
}

impl FriendEventCooldowns {
    /// Evaluates whether a friend's custom Join/Leave sound should play locally right now.
    /// Always sets `local_monitor_only = true` so it NEVER echoes through microphone TX.
    #[allow(clippy::too_many_arguments)]
    pub fn try_plan(
        &mut self,
        now_ms: u64,
        user_id: u64,
        kind: crate::soundboard::contract::CallEventSlotKind,
        self_deaf: bool,
        monitor_muted: bool,
        monitor_volume: f32,
        slot: Option<&crate::soundboard::contract::CallEventSoundSlot>,
    ) -> Option<FriendCallEventPlan> {
        if self_deaf || monitor_muted {
            return None;
        }
        let slot = slot?;
        if !slot.enabled || !slot.is_assigned() {
            return None;
        }
        if !monitor_volume.is_finite() || !slot.gain.is_finite() {
            return None;
        }
        let gain = (monitor_volume.clamp(0.0, 1.0) * slot.gain.clamp(0.0, 2.0)).clamp(0.0, 2.0);
        if gain <= 0.0 {
            return None;
        }
        let key = (user_id, kind);
        if let Some(&prev_ms) = self.last_played_ms.get(&key)
            && now_ms.saturating_sub(prev_ms) < FRIEND_EVENT_COOLDOWN_MS
        {
            return None;
        }
        self.last_played_ms.insert(key, now_ms);
        Some(FriendCallEventPlan {
            user_id,
            kind,
            gain,
            local_monitor_only: true,
        })
    }
}

/// Computes `(audio_trim_ms, total_delay_ms)` for a Leave Call clip.
/// Returns `None` when duration is zero (immediate disconnect).
///
/// Expected examples:
/// - `0` -> `None`
/// - `600` -> `Some((600, 750))`
/// - `4850` -> `Some((4850, 5000))`
/// - `18000` -> `Some((4850, 5000))`
pub fn compute_leave_budget(effective_duration_ms: u32) -> Option<(u32, u64)> {
    if effective_duration_ms == 0 {
        return None;
    }
    let audio_ms = effective_duration_ms.min(LEAVE_MAX_AUDIO_MS as u32);
    let delay_ms = u64::from(audio_ms) + LEAVE_TAIL_MS;
    debug_assert!(delay_ms <= LEAVE_MAX_TOTAL_MS);
    Some((audio_ms, delay_ms))
}

/// Complete TX eligibility gate evaluated at both scheduling and callback time.
/// Monitor mute alone intentionally does NOT block TX.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CallEventTxGate {
    pub external_soundboard_on: bool,
    pub global_plugins_bypassed: bool,
    pub private_tx_allowed: bool,
    pub self_mute: bool,
    pub self_deaf: bool,
    pub engine_mute: bool,
    pub soundboard_disabled: bool,
    pub is_stage: bool,
    pub tx_volume: f32,
    pub slot_enabled: bool,
    pub slot_gain: f32,
    pub transport_ready: bool,
    pub has_pcm: bool,
}

impl CallEventTxGate {
    /// Returns the effective outgoing TX gain iff every safety, permission, mute, plugin,
    /// slot, transport, and PCM precondition holds.
    pub fn tx_gain(&self) -> Option<f32> {
        if !self.external_soundboard_on
            || self.global_plugins_bypassed
            || !self.private_tx_allowed
            || self.self_mute
            || self.self_deaf
            || self.engine_mute
            || self.soundboard_disabled
            || self.is_stage
            || !self.slot_enabled
            || !self.transport_ready
            || !self.has_pcm
        {
            return None;
        }
        if !self.tx_volume.is_finite() || !self.slot_gain.is_finite() {
            return None;
        }
        let gain =
            (self.tx_volume.clamp(0.0, 1.0) * self.slot_gain.clamp(0.0, 2.0)).clamp(0.0, 2.0);
        (gain > 0.0).then_some(gain)
    }
}

/// Active call identity `(guild, channel)`. DM/group calls use `guild == 0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallIdentity {
    pub guild: u64,
    pub channel: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingJoin {
    pub session_gen: u64,
    pub identity: CallIdentity,
    pub slot_rev: u64,
    pub fire_at_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeavingState {
    NewLeave {
        session_gen: u64,
        identity: CallIdentity,
        slot_rev: u64,
        deadline_ms: u64,
    },
    ExitSound {
        session_gen: u64,
        identity: CallIdentity,
        deadline_ms: u64,
    },
}

impl LeavingState {
    pub fn session_gen(&self) -> u64 {
        match *self {
            Self::NewLeave { session_gen, .. } | Self::ExitSound { session_gen, .. } => session_gen,
        }
    }

    pub fn is_new_leave(&self) -> bool {
        matches!(self, Self::NewLeave { .. })
    }
}

/// Result of an explicit user Disconnect click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisconnectDecision {
    FinishNow,
    WaitNewLeave {
        session_gen: u64,
        identity: CallIdentity,
        slot_rev: u64,
        audio_ms: u32,
        deadline_ms: u64,
    },
    WaitExitSound {
        session_gen: u64,
        identity: CallIdentity,
        deadline_ms: u64,
    },
}

/// Fakeable transport interface used by [`CallEventLifecycle`] tests.
#[cfg_attr(not(test), allow(dead_code))]
pub trait CallEventTransport {
    fn supports_mic_suppression(&self) -> bool;
    fn try_send_join(&mut self, gain: f32) -> bool;
    fn try_send_leave(&mut self, audio_ms: u32, gain: f32) -> bool;
    fn stop_all(&mut self);
}

/// Monotonic session-generation state machine coordinating Join Call, Leave Call,
/// and independent `ExitSounds` without overlapping delays or stale timers.
#[derive(Clone, Debug, Default)]
pub struct CallEventLifecycle {
    session_gen: u64,
    active: Option<CallIdentity>,
    join_armed: bool,
    join_consumed: bool,
    pending_join: Option<PendingJoin>,
    leaving: Option<LeavingState>,
}

impl CallEventLifecycle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn session_gen(&self) -> u64 {
        self.session_gen
    }

    pub fn leaving(&self) -> Option<LeavingState> {
        self.leaving
    }

    pub fn is_leaving(&self) -> bool {
        self.leaving.is_some()
    }

    pub fn is_leaving_with_new_sound(&self) -> bool {
        self.leaving.is_some_and(|l| l.is_new_leave())
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn pending_join(&self) -> Option<PendingJoin> {
        self.pending_join
    }

    /// Deliberate entry into a voice channel or DM call (including A -> B).
    /// Cancels any prior session's Join/Leave timers immediately and bumps `session_gen`.
    pub fn on_enter_call(&mut self, guild: u64, channel: u64) -> u64 {
        let identity = CallIdentity { guild, channel };
        self.session_gen = self.session_gen.wrapping_add(1);
        self.active = Some(identity);
        self.join_armed = true;
        self.join_consumed = false;
        self.pending_join = None;
        self.leaving = None;
        self.session_gen
    }

    /// Reopening the UI view for the already-active channel never arms or replays Join.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn on_reopen_same_channel(&mut self, _guild: u64, _channel: u64) {}

    /// Silent reconnect / server restart in the same channel never replays Join.
    pub fn on_reconnect_same_channel(&mut self) {
        self.pending_join = None;
        self.leaving = None;
    }

    /// Arms the single delayed Join timer once actual TX readiness is reached.
    /// Returns `Some(PendingJoin)` only on the first deliberate entry.
    pub fn on_connected_ready(&mut self, now_ms: u64, slot_rev: u64) -> Option<PendingJoin> {
        let identity = self.active?;
        if !self.join_armed || self.join_consumed || self.leaving.is_some() {
            return None;
        }
        let pending = PendingJoin {
            session_gen: self.session_gen,
            identity,
            slot_rev,
            fire_at_ms: now_ms.saturating_add(JOIN_READY_DELAY_MS),
        };
        self.pending_join = Some(pending);
        Some(pending)
    }

    /// Marks Join consumed once the runtime actually checks and attempts transmission.
    pub fn take_matching_join(
        &mut self,
        session_gen: u64,
        guild: u64,
        channel: u64,
        slot_rev: u64,
        current_slot_rev: u64,
    ) -> bool {
        let identity = CallIdentity { guild, channel };
        let Some(pending) = self.pending_join else {
            return false;
        };
        if pending.session_gen != session_gen
            || self.session_gen != session_gen
            || self.active != Some(identity)
            || pending.identity != identity
            || pending.slot_rev != slot_rev
            || current_slot_rev != slot_rev
            || self.leaving.is_some()
            || self.join_consumed
        {
            return false;
        }
        self.pending_join = None;
        self.join_consumed = true;
        true
    }

    /// Testable callback that checks all invariants + TX gate and calls `transport.try_send_join`.
    #[cfg_attr(not(test), allow(dead_code))]
    #[allow(clippy::too_many_arguments)]
    pub fn fire_join_timer(
        &mut self,
        session_gen: u64,
        guild: u64,
        channel: u64,
        slot_rev: u64,
        current_slot_rev: u64,
        gate: &CallEventTxGate,
        transport: &mut dyn CallEventTransport,
    ) -> bool {
        if !self.take_matching_join(session_gen, guild, channel, slot_rev, current_slot_rev) {
            return false;
        }
        let Some(gain) = gate.tx_gain() else {
            return false;
        };
        transport.try_send_join(gain)
    }

    /// Enters `LeavingState::NewLeave` for an explicit Disconnect (runtime calls after verifying transport accepted).
    pub fn begin_new_leave(
        &mut self,
        now_ms: u64,
        slot_rev: u64,
        duration_ms: u32,
    ) -> Option<DisconnectDecision> {
        let identity = self.active?;
        let (audio_ms, delay_ms) = compute_leave_budget(duration_ms)?;
        let deadline_ms = now_ms.saturating_add(delay_ms);
        self.pending_join = None;
        self.leaving = Some(LeavingState::NewLeave {
            session_gen: self.session_gen,
            identity,
            slot_rev,
            deadline_ms,
        });
        Some(DisconnectDecision::WaitNewLeave {
            session_gen: self.session_gen,
            identity,
            slot_rev,
            audio_ms,
            deadline_ms,
        })
    }

    /// Enters `LeavingState::ExitSound` for the independent `ExitSounds` plugin.
    pub fn begin_exit_sound(&mut self, now_ms: u64) -> Option<DisconnectDecision> {
        let identity = self.active?;
        let deadline_ms = now_ms.saturating_add(EXIT_SOUNDS_DELAY_MS);
        self.pending_join = None;
        self.leaving = Some(LeavingState::ExitSound {
            session_gen: self.session_gen,
            identity,
            deadline_ms,
        });
        Some(DisconnectDecision::WaitExitSound {
            session_gen: self.session_gen,
            identity,
            deadline_ms,
        })
    }

    /// Explicit Disconnect decision helper used directly by deterministic tests.
    #[cfg_attr(not(test), allow(dead_code))]
    #[allow(clippy::too_many_arguments)]
    pub fn on_explicit_disconnect(
        &mut self,
        now_ms: u64,
        leave_slot_rev: u64,
        gate: &CallEventTxGate,
        leave_duration_ms: u32,
        exit_sound_allowed: bool,
        transport: &mut dyn CallEventTransport,
    ) -> DisconnectDecision {
        // Second click during grace period cancels immediately and finishes exactly once.
        if self.leaving.is_some() {
            transport.stop_all();
            self.on_forced_teardown();
            return DisconnectDecision::FinishNow;
        }
        self.pending_join = None;
        let Some(_identity) = self.active else {
            return DisconnectDecision::FinishNow;
        };
        if gate.global_plugins_bypassed || gate.self_mute || gate.self_deaf || gate.engine_mute {
            return DisconnectDecision::FinishNow;
        }
        // Enabled new Leave slot takes priority over ExitSounds when ExternalSoundboard is active.
        if gate.external_soundboard_on && gate.slot_enabled {
            let Some(gain) = gate.tx_gain() else {
                return DisconnectDecision::FinishNow;
            };
            let Some((audio_ms, _delay_ms)) = compute_leave_budget(leave_duration_ms) else {
                return DisconnectDecision::FinishNow;
            };
            if !transport.supports_mic_suppression() {
                return DisconnectDecision::FinishNow;
            }
            if !transport.try_send_leave(audio_ms, gain) {
                return DisconnectDecision::FinishNow;
            }
            return self
                .begin_new_leave(now_ms, leave_slot_rev, leave_duration_ms)
                .unwrap_or(DisconnectDecision::FinishNow);
        }
        if exit_sound_allowed {
            return self
                .begin_exit_sound(now_ms)
                .unwrap_or(DisconnectDecision::FinishNow);
        }
        DisconnectDecision::FinishNow
    }

    /// Cancels pending Join unconditionally (e.g. when starting Leave).
    pub fn cancel_pending_join(&mut self) {
        self.pending_join = None;
    }

    /// Validates a Leave / ExitSound timer callback. Returns `true` iff this timer still
    /// belongs to the active session, call identity, and slot revision.
    pub fn fire_leave_timer(
        &mut self,
        session_gen: u64,
        guild: u64,
        channel: u64,
        expected_slot_rev: Option<u64>,
        current_slot_rev: Option<u64>,
    ) -> bool {
        let identity = CallIdentity { guild, channel };
        let matches = match (self.leaving, expected_slot_rev, current_slot_rev) {
            (
                Some(LeavingState::NewLeave {
                    session_gen: lg,
                    identity: li,
                    slot_rev: lr,
                    ..
                }),
                Some(er),
                Some(cr),
            ) => {
                lg == session_gen
                    && self.session_gen == session_gen
                    && li == identity
                    && lr == er
                    && cr == er
            }
            (
                Some(LeavingState::ExitSound {
                    session_gen: lg,
                    identity: li,
                    ..
                }),
                None,
                _,
            ) => lg == session_gen && self.session_gen == session_gen && li == identity,
            _ => false,
        };
        if !matches {
            return false;
        }
        self.leaving = None;
        self.pending_join = None;
        self.session_gen = self.session_gen.wrapping_add(1);
        true
    }

    /// Called when the user mutes, stops playback, or disables the plugin/slot during Leave grace.
    /// Returns `true` if a leave was in progress and must finish immediately.
    pub fn abort_leaving(&mut self) -> bool {
        if self.leaving.take().is_none() {
            return false;
        }
        self.pending_join = None;
        self.session_gen = self.session_gen.wrapping_add(1);
        true
    }

    /// Forced teardown (kick, network loss, transfer, session end, logout, shutdown, WM_CLOSE).
    /// Never waits for audio and invalidates all outstanding timers.
    pub fn on_forced_teardown(&mut self) {
        self.leaving = None;
        self.pending_join = None;
        self.active = None;
        self.join_armed = false;
        self.session_gen = self.session_gen.wrapping_add(1);
    }
}

#[cfg(test)]
mod friend_event_tests {
    use super::*;
    use crate::soundboard::contract::{CallEventSlotKind, CallEventSoundSlot, CallEventSounds};

    fn assigned_slot(file: &str, gain: f32) -> CallEventSoundSlot {
        CallEventSoundSlot {
            enabled: true,
            sound_id: Some("local:abc".to_owned()),
            title: "Friend Theme".to_owned(),
            source_url: None,
            cached_file: Some(file.to_owned()),
            duration_ms: 800,
            gain,
        }
    }

    #[test]
    fn friend_override_lookup_routes_local_only_and_respects_deaf_and_cooldown() {
        let mut cfg = CallEventSounds::default();
        cfg.set_friend_slot(
            42,
            "Alice".to_owned(),
            CallEventSlotKind::Join,
            assigned_slot("friend_42_join.ogg", 1.2),
        );
        let slot = cfg.friend_slot(42, CallEventSlotKind::Join);
        assert!(slot.is_some());
        assert!(cfg.references_file("friend_42_join.ogg"));

        let mut cd = FriendEventCooldowns::default();
        // Deafened blocks local playback.
        assert!(
            cd.try_plan(1_000, 42, CallEventSlotKind::Join, true, false, 0.8, slot)
                .is_none()
        );
        // Monitor mute blocks local playback.
        assert!(
            cd.try_plan(1_000, 42, CallEventSlotKind::Join, false, true, 0.8, slot)
                .is_none()
        );
        // First eligible join plays strictly local_monitor_only.
        let plan = cd
            .try_plan(1_000, 42, CallEventSlotKind::Join, false, false, 0.5, slot)
            .expect("should play");
        assert!(plan.local_monitor_only);
        assert!((plan.gain - 0.6).abs() < 1e-4);
        // Rapid reconnect inside cooldown window is suppressed.
        assert!(
            cd.try_plan(2_500, 42, CallEventSlotKind::Join, false, false, 0.5, slot)
                .is_none()
        );
        // After cooldown elapses it plays again.
        assert!(
            cd.try_plan(
                1_000 + FRIEND_EVENT_COOLDOWN_MS,
                42,
                CallEventSlotKind::Join,
                false,
                false,
                0.5,
                slot
            )
            .is_some()
        );
    }

    #[test]
    fn legacy_call_events_json_without_friend_overrides_deserializes_cleanly() {
        let json = serde_json::json!({
            "join": { "enabled": false, "title": "Hi" },
            "leave": { "enabled": false, "title": "Bye" }
        });
        let parsed: CallEventSounds = serde_json::from_value(json).expect("serde default");
        assert!(parsed.friend_overrides.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeTransport {
        supports_mic: bool,
        accept_join: bool,
        accept_leave: bool,
        joins: Vec<f32>,
        leaves: Vec<(u32, f32)>,
        stops: usize,
    }

    impl Default for FakeTransport {
        fn default() -> Self {
            Self {
                supports_mic: true,
                accept_join: true,
                accept_leave: true,
                joins: Vec::new(),
                leaves: Vec::new(),
                stops: 0,
            }
        }
    }

    impl CallEventTransport for FakeTransport {
        fn supports_mic_suppression(&self) -> bool {
            self.supports_mic
        }
        fn try_send_join(&mut self, gain: f32) -> bool {
            if self.accept_join {
                self.joins.push(gain);
                true
            } else {
                false
            }
        }
        fn try_send_leave(&mut self, audio_ms: u32, gain: f32) -> bool {
            if self.accept_leave {
                self.leaves.push((audio_ms, gain));
                true
            } else {
                false
            }
        }
        fn stop_all(&mut self) {
            self.stops += 1;
        }
    }

    fn allowed_gate() -> CallEventTxGate {
        CallEventTxGate {
            external_soundboard_on: true,
            global_plugins_bypassed: false,
            private_tx_allowed: true,
            self_mute: false,
            self_deaf: false,
            engine_mute: false,
            soundboard_disabled: false,
            is_stage: false,
            tx_volume: 0.8,
            slot_enabled: true,
            slot_gain: 1.0,
            transport_ready: true,
            has_pcm: true,
        }
    }

    #[test]
    fn leave_budget_matches_required_bounds() {
        assert_eq!(compute_leave_budget(0), None);
        assert_eq!(compute_leave_budget(600), Some((600, 750)));
        assert_eq!(compute_leave_budget(4850), Some((4850, 5000)));
        assert_eq!(compute_leave_budget(18000), Some((4850, 5000)));
    }

    #[test]
    fn join_plays_once_after_400ms_and_never_replays_on_reconnect_or_reopen() {
        let mut lc = CallEventLifecycle::new();
        let mut tx = FakeTransport::default();
        let gate = allowed_gate();

        let g1 = lc.on_enter_call(10, 100);
        let pending = lc.on_connected_ready(1000, 1).expect("join armed");
        assert_eq!(pending.fire_at_ms, 1400);
        assert!(lc.fire_join_timer(g1, 10, 100, 1, 1, &gate, &mut tx));
        assert_eq!(tx.joins.len(), 1);

        // Duplicate / reconnect / reopen same channel never replay Join.
        lc.on_reopen_same_channel(10, 100);
        assert!(lc.on_connected_ready(2000, 1).is_none());
        lc.on_reconnect_same_channel();
        assert!(lc.on_connected_ready(3000, 1).is_none());
        assert!(!lc.fire_join_timer(g1, 10, 100, 1, 1, &gate, &mut tx));
        assert_eq!(tx.joins.len(), 1);
    }

    #[test]
    fn leaving_within_400ms_cancels_join() {
        let mut lc = CallEventLifecycle::new();
        let mut tx = FakeTransport::default();
        let mut gate = allowed_gate();
        gate.slot_enabled = false;

        let g1 = lc.on_enter_call(10, 100);
        let _ = lc.on_connected_ready(1000, 1).unwrap();
        let dec = lc.on_explicit_disconnect(1200, 1, &gate, 0, false, &mut tx);
        assert_eq!(dec, DisconnectDecision::FinishNow);
        assert!(!lc.fire_join_timer(g1, 10, 100, 1, 1, &allowed_gate(), &mut tx));
        assert!(tx.joins.is_empty());
    }

    #[test]
    fn channel_switch_a_b_a_cancels_a_without_leave_and_rearms_join() {
        let mut lc = CallEventLifecycle::new();
        let mut tx = FakeTransport::default();
        let gate = allowed_gate();

        let g_a1 = lc.on_enter_call(1, 11);
        let _ = lc.on_connected_ready(100, 1).unwrap();

        // A -> B cancels A immediately without Leave, arms Join for B.
        let g_b = lc.on_enter_call(1, 22);
        assert_ne!(g_a1, g_b);
        assert!(tx.leaves.is_empty());
        assert!(!lc.fire_join_timer(g_a1, 1, 11, 1, 1, &gate, &mut tx));

        let _ = lc.on_connected_ready(200, 1).unwrap();
        assert!(lc.fire_join_timer(g_b, 1, 22, 1, 1, &gate, &mut tx));
        assert_eq!(tx.joins.len(), 1);

        // B -> A arms Join for A cleanly with a new session generation.
        let g_a2 = lc.on_enter_call(1, 11);
        assert_ne!(g_a1, g_a2);
        let _ = lc.on_connected_ready(300, 1).unwrap();
        assert!(lc.fire_join_timer(g_a2, 1, 11, 1, 1, &gate, &mut tx));
        assert_eq!(tx.joins.len(), 2);
    }

    #[test]
    fn mute_deaf_stage_and_disabled_plugins_block_tx_while_monitor_mute_does_not() {
        // Gate has no monitor_muted field: monitor mute never blocks TX.
        assert!(allowed_gate().tx_gain().is_some());

        for g in [
            {
                let mut x = allowed_gate();
                x.self_mute = true;
                x
            },
            {
                let mut x = allowed_gate();
                x.self_deaf = true;
                x
            },
            {
                let mut x = allowed_gate();
                x.engine_mute = true;
                x
            },
            {
                let mut x = allowed_gate();
                x.is_stage = true;
                x
            },
            {
                let mut x = allowed_gate();
                x.external_soundboard_on = false;
                x
            },
            {
                let mut x = allowed_gate();
                x.global_plugins_bypassed = true;
                x
            },
            {
                let mut x = allowed_gate();
                x.private_tx_allowed = false;
                x
            },
            {
                let mut x = allowed_gate();
                x.soundboard_disabled = true;
                x
            },
            {
                let mut x = allowed_gate();
                x.transport_ready = false;
                x
            },
            {
                let mut x = allowed_gate();
                x.has_pcm = false;
                x
            },
            {
                let mut x = allowed_gate();
                x.tx_volume = 0.0;
                x
            },
            {
                let mut x = allowed_gate();
                x.slot_gain = 0.0;
                x
            },
        ] {
            assert!(g.tx_gain().is_none());
        }
    }

    #[test]
    fn new_leave_priority_and_no_fallback_to_exit_sounds_on_failure() {
        let mut lc = CallEventLifecycle::new();
        let mut tx = FakeTransport::default();
        let mut gate = allowed_gate();

        lc.on_enter_call(1, 10);
        // Active Leave slot with missing PCM -> FinishNow without ExitSounds fallback.
        gate.has_pcm = false;
        assert_eq!(
            lc.on_explicit_disconnect(1000, 1, &gate, 600, true, &mut tx),
            DisconnectDecision::FinishNow
        );

        // Active Leave slot with rejected transport -> FinishNow without ExitSounds fallback.
        gate.has_pcm = true;
        tx.accept_leave = false;
        assert_eq!(
            lc.on_explicit_disconnect(1000, 1, &gate, 600, true, &mut tx),
            DisconnectDecision::FinishNow
        );

        // Active Leave slot with valid PCM + transport -> WaitNewLeave (trimmed to 4850 ms max).
        tx.accept_leave = true;
        match lc.on_explicit_disconnect(1000, 2, &gate, 18_000, true, &mut tx) {
            DisconnectDecision::WaitNewLeave {
                audio_ms,
                deadline_ms,
                slot_rev,
                ..
            } => {
                assert_eq!(audio_ms, 4850);
                assert_eq!(deadline_ms, 6000);
                assert_eq!(slot_rev, 2);
            }
            other => panic!("expected WaitNewLeave, got {other:?}"),
        }

        // Second click during grace stops playback immediately and finishes once.
        assert_eq!(
            lc.on_explicit_disconnect(1200, 2, &gate, 18_000, true, &mut tx),
            DisconnectDecision::FinishNow
        );
        assert_eq!(tx.stops, 1);
        assert!(!lc.is_leaving());

        // When Leave slot is off, ExitSounds still works with its 750 ms timer.
        lc.on_enter_call(1, 10);
        gate.slot_enabled = false;
        match lc.on_explicit_disconnect(2000, 2, &gate, 0, true, &mut tx) {
            DisconnectDecision::WaitExitSound { deadline_ms, .. } => {
                assert_eq!(deadline_ms, 2750);
            }
            other => panic!("expected WaitExitSound, got {other:?}"),
        }
    }

    #[test]
    fn stale_timers_and_forced_teardown_never_affect_next_session() {
        let mut lc = CallEventLifecycle::new();
        let mut tx = FakeTransport::default();
        let gate = allowed_gate();

        let g1 = lc.on_enter_call(1, 55);
        assert!(matches!(
            lc.on_explicit_disconnect(100, 3, &gate, 600, false, &mut tx),
            DisconnectDecision::WaitNewLeave { .. }
        ));

        // Forced teardown cancels grace immediately.
        lc.on_forced_teardown();
        assert!(!lc.is_leaving());

        // Rejoining the exact same channel creates a new session generation.
        let g2 = lc.on_enter_call(1, 55);
        assert_ne!(g1, g2);
        assert!(!lc.fire_leave_timer(g1, 1, 55, Some(3), Some(3)));
    }
}
