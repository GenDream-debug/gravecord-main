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

    pub fn mix(&mut self, captured: &mut Captured) {
        let Some(clip) = &self.active else { return };
        if clip.cancel.is_stopped() {
            self.active = None;
            return;
        }
        // Never open the microphone as a side effect of playing a sound, even on the last partial frame.
        if !captured.open {
            captured.frame.fill(0.);
        }
        for (sample, fx) in captured.frame.iter_mut().zip(&clip.pcm[self.offset..]) {
            let x = *sample + fx;
            *sample = if !x.is_finite() {
                0.
            } else if x.abs() <= 0.9 {
                x
            } else {
                x.signum() * (0.9 + 0.1 * ((x.abs() - 0.9) * 10.).tanh())
            };
            self.offset += 1;
            captured.open = true;
        }
        if self.offset >= clip.pcm.len() {
            self.active = None;
        }
    }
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
}
