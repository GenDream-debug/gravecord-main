//! One replaceable, session-scoped clip. Decode and resample on the caller's worker.
use crate::{
    Controls,
    capture::Captured,
    sound::{self, Handle},
};
use std::sync::Arc;
use tokio::sync::watch;

#[derive(Clone)]
pub(crate) struct Clip {
    pcm: Arc<[f32]>,
    cancel: Handle,
}

impl Controls {
    pub fn stop_soundboard(&self) {
        self.board.send_if_modified(|clip| clip.take().is_some());
    }

    pub fn send_soundboard(&self, decoded: &sound::Decoded, gain: f32, cancel: Handle) {
        if !gain.is_finite() || gain <= 0. || decoded.rate == 0 {
            return;
        }
        let pcm = sound::render(decoded, 48000, 1, gain.min(1.));
        let state = self.state.borrow();
        if !state.self_mute && !state.self_deaf && !state.disconnect && !cancel.is_stopped() {
            let _ = self.board.send(Some(Clip {
                pcm: pcm.into(),
                cancel,
            }));
        }
    }
}

#[derive(Default)]
pub(crate) struct SoundboardTx {
    active: Option<Clip>,
    offset: usize,
}

impl SoundboardTx {
    pub fn update(&mut self, input: &mut watch::Receiver<Option<Clip>>, allowed: bool) {
        if input.has_changed().unwrap_or(false) {
            self.active = input.borrow_and_update().clone();
            self.offset = 0;
        }
        if !allowed || self.active.as_ref().is_some_and(|c| c.cancel.is_stopped()) {
            self.active = None;
        }
    }

    pub fn queued(&self) -> bool {
        self.active.is_some()
    }

    /// Immediately clear any queued/active soundboard clip and reset the playback offset.
    pub fn flush(&mut self) {
        self.active = None;
        self.offset = 0;
    }

    pub fn mix(&mut self, captured: &mut Captured) {
        let Some(clip) = &self.active else { return };
        if clip.cancel.is_stopped() {
            self.flush();
            return;
        }
        // Never open the microphone as a side effect of playing a sound, even on the last partial frame.
        if !captured.open {
            captured.frame.fill(0.);
        }
        for (sample, fx) in captured.frame.iter_mut().zip(&clip.pcm[self.offset..]) {
            *sample = mix_sample(*sample, *fx);
            self.offset += 1;
            captured.open = true;
        }
        if self.offset >= clip.pcm.len() {
            self.flush();
        }
    }
}

/// Smooth soft-knee limiter keeping combined voice + soundboard peaks strictly bounded within `[-1.0, 1.0]`.
#[inline]
pub(crate) fn soft_limit(x: f32) -> f32 {
    if !x.is_finite() {
        0.0
    } else if x.abs() <= 0.9 {
        x
    } else {
        // C1-continuous rational soft knee (slope 1.0 at |x| = 0.9, asymptotically approaches ±1.0).
        let excess = (x.abs() - 0.9) * 10.0;
        x.signum() * (0.9 + 0.1 * excess / (1.0 + excess))
    }
}

/// Mix a single voice sample and soundboard FX sample through the soft-knee limiter.
#[inline]
pub(crate) fn mix_sample(voice: f32, fx: f32) -> f32 {
    soft_limit(voice + fx)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_profile_leaves_soundboard_pcm_untouched_after_capture() {
        use crate::{
            NoiseSuppressionMode,
            capture::SendPacer,
            process::{ProcessingPrefs, Processor},
        };
        let mut processor = Processor::new();
        let prefs = ProcessingPrefs::new();
        let pcm: crate::Frame = std::array::from_fn(|i| 0.25 * (i as f32 * 0.41).sin());
        for mode in NoiseSuppressionMode::ALL {
            prefs.set_suppression(mode);
            let mut frame = [0.05; 960];
            processor.capture(&mut frame, &prefs);
            let (send, input) = std::sync::mpsc::channel();
            send.send(Captured { frame, open: false }).unwrap();
            let mut board = SoundboardTx {
                active: Some(Clip {
                    pcm: pcm.into(),
                    cancel: Handle::new(),
                }),
                offset: 0,
            };
            let sent = SendPacer::new(0).tick_with_board(
                &input,
                true,
                std::time::Instant::now(),
                &mut vec![],
                &mut board,
            );
            assert_eq!(sent, Some(pcm), "{mode:?}");
        }
    }

    #[test]
    fn soundboard_pacer_starts_and_closes_without_mic_or_ptt() {
        use crate::capture::{CLOSING_SILENCE, SendPacer, Step};
        use std::time::{Duration, Instant};
        let c = Controls::new();
        let mut rx = c.board.subscribe();
        let mut tx = SoundboardTx::default();
        let mut pacer = SendPacer::new(0);
        let (sender, input) = std::sync::mpsc::channel();
        let clip = sound::Decoded {
            rate: 48000,
            channels: 1,
            samples: vec![0.25; 960],
        };
        c.send_soundboard(&clip, 1., Handle::new());
        tx.update(&mut rx, true);
        let now = Instant::now();
        let mut steps = Vec::new();
        pacer.tick_with_board(&input, true, now, &mut steps, &mut tx);
        assert!(matches!(
            steps.as_slice(),
            [Step::Speaking(true), Step::Voice { timestamp: 0, .. }]
        ));
        assert!(!tx.queued());
        for i in 1..=CLOSING_SILENCE {
            sender
                .send(Captured {
                    frame: [0.85; 960],
                    open: false,
                })
                .unwrap();
            pacer.tick_with_board(
                &input,
                true,
                now + Duration::from_millis(u64::from(i) * 20),
                &mut steps,
                &mut tx,
            );
        }
        assert_eq!(steps.last(), Some(&Step::Speaking(false)));
        assert_eq!(
            steps
                .iter()
                .filter(|s| matches!(s, Step::Voice { .. }))
                .count(),
            1
        );
        c.send_soundboard(&clip, 1., Handle::new());
        tx.update(&mut rx, false);
        assert!(!tx.queued());
        c.set_self_deaf(true);
        c.send_soundboard(&clip, 1., Handle::new());
        tx.update(&mut rx, true);
        assert!(!tx.queued());
    }

    #[test]
    fn soundboard_closed_gate_never_leaks_mic_and_mute_cancels() {
        let controls = Controls::new();
        let mut rx = controls.board.subscribe();
        let mut tx = SoundboardTx::default();
        let clip = sound::Decoded {
            rate: 24000,
            channels: 2,
            samples: vec![0.4; 970],
        };
        controls.send_soundboard(&clip, 0.5, Handle::new());
        tx.update(&mut rx, true);
        let mut c = Captured {
            frame: [0.6; 960],
            open: false,
        };
        tx.mix(&mut c);
        assert!(c.open && c.frame.iter().all(|v| (*v - 0.2).abs() < 0.0001));
        c.open = false;
        c.frame.fill(0.8);
        tx.mix(&mut c);
        assert!(
            c.open && c.frame[9] > 0. && c.frame[10..].iter().all(|v| *v == 0.) && !tx.queued()
        );
        controls.send_soundboard(&clip, 1., Handle::new());
        tx.update(&mut rx, true);
        c.frame.fill(0.9);
        tx.mix(&mut c);
        assert!(c.frame.iter().all(|v| *v > 0.9 && *v <= 1.));
        controls.set_self_mute(true);
        tx.update(&mut rx, true);
        assert!(!tx.queued());
        controls.send_soundboard(&clip, 1., Handle::new());
        tx.update(&mut rx, true);
        assert!(!tx.queued());
    }

    #[test]
    fn soft_limiter_prevents_hard_clipping_and_handles_non_finite() {
        assert_eq!(soft_limit(f32::NAN), 0.0);
        assert_eq!(soft_limit(f32::INFINITY), 0.0);
        assert_eq!(soft_limit(f32::NEG_INFINITY), 0.0);
        assert_eq!(soft_limit(0.5), 0.5);
        assert_eq!(soft_limit(-0.9), -0.9);
        let peak = soft_limit(2.5);
        assert!(peak > 0.9 && peak < 1.0, "soft_limit(2.5) = {peak}");
        let neg = soft_limit(-2.5);
        assert!(neg < -0.9 && neg > -1.0, "soft_limit(-2.5) = {neg}");
        assert!((peak + neg).abs() < 1e-6, "limiter must be odd-symmetric");
        assert!(mix_sample(0.85, 0.85) < 1.0);
        assert!(mix_sample(-0.85, -0.85) > -1.0);
    }

    #[test]
    fn soundboard_stop_flush_and_split_tx_gain() {
        let controls = Controls::new();
        let mut rx = controls.board.subscribe();
        let mut tx = SoundboardTx::default();
        let clip = sound::Decoded {
            rate: 48_000,
            channels: 1,
            samples: vec![0.8; 1920],
        };
        // Zero TX gain must not queue outgoing soundboard audio.
        controls.send_soundboard(&clip, 0.0, Handle::new());
        tx.update(&mut rx, true);
        assert!(!tx.queued());

        // Split TX gain scales outgoing PCM independently of local monitor gain.
        controls.send_soundboard(&clip, 0.25, Handle::new());
        tx.update(&mut rx, true);
        assert!(tx.queued());
        let mut c = Captured {
            frame: [0.0; 960],
            open: false,
        };
        tx.mix(&mut c);
        assert!(c.open);
        assert!(c.frame.iter().all(|&s| (s - 0.2).abs() < 1e-4));

        // Explicit flush (Stop Sound / Stage upgrade / reconnect) clears remaining samples immediately.
        assert!(tx.queued());
        tx.flush();
        assert!(!tx.queued());
        assert_eq!(tx.offset, 0);

        // Controls::stop_soundboard cancels queued clip across watch channel.
        controls.send_soundboard(&clip, 0.5, Handle::new());
        tx.update(&mut rx, true);
        assert!(tx.queued());
        controls.stop_soundboard();
        tx.update(&mut rx, true);
        assert!(!tx.queued());
    }
}
