//! One Xiph RNNoise v0.2 stream, confined to its capture worker.
use crate::Frame;
use std::{ffi::c_void, ptr::NonNull};

const HOP: usize = 480;
const SCALE: f32 = 32768.0;

unsafe extern "C" {
    fn rnnoise_create(model: *mut c_void) -> *mut c_void;
    fn rnnoise_destroy(state: *mut c_void);
    fn rnnoise_process_frame(state: *mut c_void, output: *mut f32, input: *const f32) -> f32;
}

pub(super) struct RnNoise(NonNull<c_void>);

// SAFETY: the C state owns no thread-local resources, points only into its own
// allocation and immutable model tables, and is accessed through &mut self.
// A recorder can move it to its worker, but cannot share it (no Sync).
unsafe impl Send for RnNoise {}

impl RnNoise {
    pub fn new() -> Option<Self> {
        // SAFETY: null selects the built-in model. We own the returned stream.
        NonNull::new(unsafe { rnnoise_create(std::ptr::null_mut()) }).map(Self)
    }

    pub fn process(&mut self, frame: &mut Frame) -> [f32; 2] {
        let mut vad = [0.0; 2];
        for (prob, block) in vad.iter_mut().zip(frame.as_chunks_mut::<HOP>().0) {
            let input = block.map(|x| {
                if x.is_finite() {
                    (x * SCALE).clamp(-SCALE, SCALE - 1.0)
                } else {
                    0.0
                }
            });
            // SAFETY: exclusive live state and two disjoint arrays of exactly 480 floats.
            let p = unsafe {
                rnnoise_process_frame(self.0.as_ptr(), block.as_mut_ptr(), input.as_ptr())
            };
            *prob = if p.is_finite() {
                p.clamp(0.0, 1.0)
            } else {
                0.0
            };
            for x in block {
                *x = crate::process::bounded(*x / SCALE);
            }
        }
        vad
    }
}

impl Drop for RnNoise {
    fn drop(&mut self) {
        // SAFETY: unique pointer from rnnoise_create, released exactly once.
        unsafe { rnnoise_destroy(self.0.as_ptr()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rnnoise_real_frames_preserve_speech_and_attenuate_white_noise() {
        let mut stream = RnNoise::new().unwrap();
        let mut silence = [0.0; 960];
        assert_eq!(stream.process(&mut silence), [0.0; 2]);
        assert_eq!(silence, [0.0; 960]);
        let mut speech_power = 0.0;
        let mut input_power = 0.0;
        let mut peak_vad = 0.0_f32;
        let mut output = Vec::new();
        let speech = crate::level_lab::scaled(&crate::level_lab::speech(3.0), -22.0);
        for raw in speech.as_chunks::<960>().0 {
            let mut frame = *raw;
            for p in stream.process(&mut frame) {
                assert!((0.0..=1.0).contains(&p));
                peak_vad = peak_vad.max(p);
            }
            assert!(frame.iter().all(|x| x.abs() < 1.0));
            output.extend_from_slice(&frame);
            speech_power += frame.iter().map(|x| x * x).sum::<f32>();
            input_power += raw.iter().map(|x| x * x).sum::<f32>();
        }
        // The peak correlation should be one 20 ms frame behind the dry signal.
        let correlation = |lag: usize| {
            speech
                .iter()
                .zip(&output[lag..])
                .map(|(x, y)| x * y)
                .sum::<f32>()
        };
        assert!(correlation(960) > 0.65 * input_power);
        assert!(correlation(960) > correlation(480).abs());
        let speech_ratio = speech_power / input_power;
        assert!(
            (0.1..1.5).contains(&speech_ratio),
            "speech ratio {speech_ratio}"
        );
        assert!(peak_vad > 0.5, "VAD {peak_vad}");
        let mut seed = 17_u32;
        let mut noise = 0.0;
        let mut residual = 0.0;
        for i in 0..100 {
            let mut frame = std::array::from_fn(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed as i32 as f32 / i32::MAX as f32) * 0.08
            });
            if i >= 40 {
                noise += frame.iter().map(|x| x * x).sum::<f32>();
            }
            stream.process(&mut frame);
            assert!(frame.iter().all(|x| x.abs() < 1.0));
            if i >= 40 {
                residual += frame.iter().map(|x| x * x).sum::<f32>();
            }
        }
        eprintln!(
            "speech power {speech_ratio}, peak VAD {peak_vad}, white noise power {}",
            residual / noise
        );
        assert!(residual < noise * 0.15);
    }

    #[test]
    fn rnnoise_v02_hops_match_pcm16_reference_and_dry_delay() {
        let mut stream = RnNoise::new().unwrap();
        let reference = RnNoise::new().unwrap();
        let mut energy = 0.0;
        for i in 0..30 {
            let mut frame: Frame = std::array::from_fn(|n| {
                let t = (i * 960 + n) as f32 * std::f32::consts::TAU * 165.0 / 48000.0;
                0.19 * t.sin() + 0.09 * (2.0 * t).sin() + 0.05 * (3.0 * t).sin()
            });
            let raw = frame;
            let vad = stream.process(&mut frame);
            for (j, hop) in raw.as_chunks::<480>().0.iter().enumerate() {
                let pcm = hop.map(|x| x * 32768.0);
                let mut out = [0.0; 480];
                // SAFETY: exclusive reference stream and disjoint 480-float buffers.
                let prob = unsafe {
                    rnnoise_process_frame(reference.0.as_ptr(), out.as_mut_ptr(), pcm.as_ptr())
                };
                assert_eq!(prob, vad[j]);
                for (n, x) in out.iter().enumerate() {
                    assert_eq!(frame[j * 480 + n], *x / 32768.0);
                }
            }
            // First hop is empty, the second may contain spectral pre-ringing.
            if i == 0 {
                assert!(frame[..480].iter().all(|x| x.abs() < 1e-5));
            }
            energy += frame.iter().map(|x| x * x).sum::<f32>();
        }
        assert!(energy > 0.001);
    }
}
