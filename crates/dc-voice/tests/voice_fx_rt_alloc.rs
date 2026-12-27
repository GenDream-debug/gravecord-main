//! Integration test verifying ZERO heap allocations during real-time Voice FX processing.
#![allow(unsafe_code)]

use dc_voice::voice_fx::{CompiledVoiceFx, FRAME_LEN, VoiceFxPreset, VoiceFxProcessor};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct CountingAlloc;

static COUNTING: AtomicBool = AtomicBool::new(false);
static ALLOCS: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[test]
fn voice_fx_rt_processing_performs_zero_heap_allocations() {
    let mut processor = VoiceFxProcessor::new();
    let radio = CompiledVoiceFx::from_preset(VoiceFxPreset::Radio);
    let cathedral = CompiledVoiceFx::from_preset(VoiceFxPreset::Cathedral);
    let off = CompiledVoiceFx::bypass();
    let mut frame = [0.2f32; FRAME_LEN];

    // Warm up outside measurement.
    processor.process_compiled(&mut frame, &radio);

    ALLOCS.store(0, Ordering::SeqCst);
    COUNTING.store(true, Ordering::SeqCst);
    for i in 0..30 {
        let fx = match i % 3 {
            0 => &radio,
            1 => &cathedral,
            _ => &off,
        };
        processor.process_compiled(&mut frame, fx);
    }
    COUNTING.store(false, Ordering::SeqCst);
    let count = ALLOCS.load(Ordering::SeqCst);
    assert_eq!(count, 0, "expected 0 RT allocations, got {count}");
}
