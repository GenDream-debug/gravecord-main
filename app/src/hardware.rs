//! Adaptive hardware tier detection, dynamic cache/animation budgets, and bounded low-priority
//! background worker scheduling shared across UI caches, clip export, attachment compression,
//! and sound-pack encoding.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

const STORAGE_KEY: &str = "hardware.perf_tier_mode";

/// Detected or overridden hardware performance tier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PerfTier {
    LowSpec,
    #[default]
    Balanced,
    High,
}

impl PerfTier {
    pub fn label(self) -> &'static str {
        match self {
            Self::LowSpec => "Low-Spec",
            Self::Balanced => "Balanced",
            Self::High => "High",
        }
    }

    #[cfg_attr(test, allow(dead_code))]
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::LowSpec,
            2 => Self::High,
            _ => Self::Balanced,
        }
    }

    pub fn as_u8(self) -> u8 {
        match self {
            Self::LowSpec => 0,
            Self::Balanced => 1,
            Self::High => 2,
        }
    }
}

/// User-selectable performance profile override (`Auto` uses detected hardware tier).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PerfTierMode {
    #[default]
    Auto,
    LowSpec,
    Balanced,
    High,
}

impl PerfTierMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::LowSpec => "Low-Spec",
            Self::Balanced => "Balanced",
            Self::High => "High",
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::LowSpec,
            2 => Self::Balanced,
            3 => Self::High,
            _ => Self::Auto,
        }
    }

    fn as_u8(self) -> u8 {
        match self {
            Self::Auto => 0,
            Self::LowSpec => 1,
            Self::Balanced => 2,
            Self::High => 3,
        }
    }
}

/// Snapshot of detected machine hardware capabilities.
#[derive(Clone, Debug)]
pub struct HardwareProfile {
    pub total_ram_mb: u64,
    pub logical_cores: usize,
    pub gpu_name: Option<Arc<str>>,
    pub integrated_gpu: bool,
    pub vram_mb: Option<u64>,
}

impl HardwareProfile {
    /// Classifies the machine into a [`PerfTier`]:
    /// - `LowSpec`: RAM `<= 8192 MiB`, logical cores `<= 4`, integrated GPU, or known VRAM `<= 2048 MiB`.
    /// - `High`: RAM `>= 16384 MiB`, logical cores `>= 8`, discrete GPU, and VRAM unknown or `>= 4096 MiB`.
    /// - `Balanced`: everything in between.
    pub fn classify(&self) -> PerfTier {
        let low_ram = self.total_ram_mb > 0 && self.total_ram_mb <= 8 * 1024;
        let low_cores = self.logical_cores <= 4;
        let low_vram = self.vram_mb.is_some_and(|vram| vram > 0 && vram <= 2048);
        if low_ram || low_cores || self.integrated_gpu || low_vram {
            return PerfTier::LowSpec;
        }
        let high_ram = self.total_ram_mb >= 16 * 1024;
        let high_cores = self.logical_cores >= 8;
        let high_vram = self.vram_mb.is_none_or(|vram| vram >= 4096);
        if high_ram && high_cores && high_vram {
            PerfTier::High
        } else {
            PerfTier::Balanced
        }
    }

    /// Concise one-line summary for Settings -> Performance.
    pub fn summary(&self) -> String {
        let ram = if self.total_ram_mb > 0 {
            format!("{:.1} GB RAM", self.total_ram_mb as f64 / 1024.0)
        } else {
            "RAM unknown".to_owned()
        };
        let gpu = match self.gpu_name.as_deref() {
            Some(name) if self.integrated_gpu => format!("{name} (iGPU)"),
            Some(name) => name.to_owned(),
            None => "GPU pending".to_owned(),
        };
        format!("{} · {} cores · {}", ram, self.logical_cores, gpu)
    }
}

/// Dynamic memory, concurrency, and animation pacing budgets derived from the active [`PerfTier`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BudgetProfile {
    pub soundboard_pcm_bytes: usize,
    pub image_cache_bytes: usize,
    pub encoded_image_budget: usize,
    pub encoded_image_soft: usize,
    pub gif_total_decoded_bytes: usize,
    pub gif_offscreen_posters_bytes: usize,
    pub gif_loop_cache_bytes: usize,
    pub nameplate_clip_bytes: usize,
    pub nameplate_composed_bytes: usize,
    pub max_gif_decoders: usize,
    pub default_fps_cap_ms: u64,
    pub static_posters_on_idle: bool,
}

impl BudgetProfile {
    pub const fn for_tier(tier: PerfTier) -> Self {
        match tier {
            PerfTier::LowSpec => Self {
                soundboard_pcm_bytes: 16 * 1024 * 1024,
                image_cache_bytes: 4 * 1024 * 1024,
                encoded_image_budget: 4 * 1024 * 1024,
                encoded_image_soft: 2 * 1024 * 1024,
                gif_total_decoded_bytes: 24 * 1024 * 1024,
                gif_offscreen_posters_bytes: 8 * 1024 * 1024,
                gif_loop_cache_bytes: 8 * 1024 * 1024,
                nameplate_clip_bytes: 8 * 1024 * 1024,
                nameplate_composed_bytes: 8 * 1024 * 1024,
                max_gif_decoders: 2,
                default_fps_cap_ms: 50, // 20 FPS
                static_posters_on_idle: true,
            },
            PerfTier::Balanced => Self {
                soundboard_pcm_bytes: 64 * 1024 * 1024,
                image_cache_bytes: 6 * 1024 * 1024,
                encoded_image_budget: 6 * 1024 * 1024,
                encoded_image_soft: 3 * 1024 * 1024,
                gif_total_decoded_bytes: 64 * 1024 * 1024,
                gif_offscreen_posters_bytes: 24 * 1024 * 1024,
                gif_loop_cache_bytes: 32 * 1024 * 1024,
                nameplate_clip_bytes: 24 * 1024 * 1024,
                nameplate_composed_bytes: 24 * 1024 * 1024,
                max_gif_decoders: 4,
                default_fps_cap_ms: 16, // 60 FPS
                static_posters_on_idle: false,
            },
            PerfTier::High => Self {
                soundboard_pcm_bytes: 96 * 1024 * 1024,
                image_cache_bytes: 12 * 1024 * 1024,
                encoded_image_budget: 12 * 1024 * 1024,
                encoded_image_soft: 6 * 1024 * 1024,
                gif_total_decoded_bytes: 96 * 1024 * 1024,
                gif_offscreen_posters_bytes: 32 * 1024 * 1024,
                gif_loop_cache_bytes: 48 * 1024 * 1024,
                nameplate_clip_bytes: 32 * 1024 * 1024,
                nameplate_composed_bytes: 32 * 1024 * 1024,
                max_gif_decoders: 8,
                default_fps_cap_ms: 16, // 60 FPS
                static_posters_on_idle: false,
            },
        }
    }
}

struct GpuState {
    name: Option<Arc<str>>,
    integrated: bool,
    vram_mb: Option<u64>,
}

static BASE_RAM_MB: AtomicU64 = AtomicU64::new(0);
static BASE_CORES: OnceLock<usize> = OnceLock::new();
static GPU_STATE: OnceLock<Mutex<GpuState>> = OnceLock::new();
static TIER_MODE: AtomicU8 = AtomicU8::new(PerfTierMode::Auto as u8);
static MODE_LOADED: AtomicBool = AtomicBool::new(false);
static DETECTED_TIER: AtomicU8 = AtomicU8::new(PerfTier::Balanced as u8);
static INITIALIZED: AtomicBool = AtomicBool::new(false);

fn gpu_state() -> &'static Mutex<GpuState> {
    GPU_STATE.get_or_init(|| {
        Mutex::new(GpuState {
            name: None,
            integrated: false,
            vram_mb: None,
        })
    })
}

fn ensure_detected() {
    if INITIALIZED.load(Ordering::Acquire) {
        return;
    }
    let ram_mb = detect_total_ram_mb();
    BASE_RAM_MB.store(ram_mb, Ordering::Relaxed);
    let cores = detect_logical_cores();
    let _ = BASE_CORES.set(cores);
    #[cfg(windows)]
    if let Ok(mut gpu) = gpu_state().lock()
        && gpu.vram_mb.is_none()
    {
        gpu.vram_mb = detect_registry_vram_mb();
    }
    recompute_detected_tier();
    INITIALIZED.store(true, Ordering::Release);
}

fn ensure_mode_loaded() {
    if MODE_LOADED.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Some(saved) = crate::storage::get(STORAGE_KEY)
        && let Ok(parsed) = serde_json::from_value::<PerfTierMode>(saved)
    {
        TIER_MODE.store(parsed.as_u8(), Ordering::Release);
    }
}

fn recompute_detected_tier() {
    let p = build_profile();
    DETECTED_TIER.store(p.classify().as_u8(), Ordering::Release);
}

fn build_profile() -> HardwareProfile {
    let total_ram_mb = BASE_RAM_MB.load(Ordering::Relaxed);
    let logical_cores = *BASE_CORES.get_or_init(detect_logical_cores);
    let (gpu_name, integrated_gpu, vram_mb) = match gpu_state().lock() {
        Ok(guard) => (guard.name.clone(), guard.integrated, guard.vram_mb),
        Err(poison) => {
            let guard = poison.into_inner();
            (guard.name.clone(), guard.integrated, guard.vram_mb)
        }
    };
    HardwareProfile {
        total_ram_mb,
        logical_cores,
        gpu_name,
        integrated_gpu,
        vram_mb,
    }
}

/// Heuristic check for integrated / software / low-capability graphics adapters.
pub fn looks_integrated_gpu(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("intel")
        && (lower.contains("uhd")
            || lower.contains("hd graphics")
            || lower.contains("iris")
            || lower.contains("integrated"))
        || lower.contains("amd radeon(tm) graphics")
        || lower.contains("radeon graphics")
        || lower.contains("vega 8")
        || lower.contains("vega 3")
        || lower.contains("vega 6")
        || lower.contains("vega 11")
        || lower.contains("microsoft basic render")
        || lower.contains("llvmpipe")
        || lower.contains("swiftshader")
        || lower.contains("warp")
        || lower.contains("software")
        || lower.contains("apple m")
}

/// Returns the detected hardware profile.
pub fn profile() -> HardwareProfile {
    ensure_detected();
    build_profile()
}

/// Updates GPU adapter info (typically called once from GPUI `window.gpu_specs()`).
pub fn set_gpu_info(name: &str, vram_mb: Option<u64>) {
    ensure_detected();
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return;
    }
    let integrated = looks_integrated_gpu(trimmed);
    let mut changed = false;
    if let Ok(mut gpu) = gpu_state().lock() {
        if gpu.name.as_deref() != Some(trimmed) {
            gpu.name = Some(Arc::from(trimmed));
            gpu.integrated = integrated;
            changed = true;
        }
        if let Some(vram) = vram_mb
            && gpu.vram_mb != Some(vram)
        {
            gpu.vram_mb = Some(vram);
            changed = true;
        }
    }
    if changed {
        recompute_detected_tier();
    }
}

/// Current user-selected performance mode (`Auto` by default).
pub fn mode() -> PerfTierMode {
    ensure_mode_loaded();
    PerfTierMode::from_u8(TIER_MODE.load(Ordering::Acquire))
}

/// Updates the in-memory performance mode override without writing to `storage.json`.
pub fn set_mode_in_memory(new_mode: PerfTierMode) {
    MODE_LOADED.store(true, Ordering::Release);
    TIER_MODE.store(new_mode.as_u8(), Ordering::Release);
}

/// Updates the performance mode override and persists it to `storage.json`.
pub fn set_mode(new_mode: PerfTierMode) {
    set_mode_in_memory(new_mode);
    if let Ok(val) = serde_json::to_value(new_mode) {
        crate::storage::set(STORAGE_KEY, val);
    }
}

#[cfg(test)]
thread_local! {
    static TEST_TIER_OVERRIDE: std::cell::Cell<Option<PerfTier>> = const { std::cell::Cell::new(None) };
}

/// Overrides [`effective_tier`] on the current test thread so unit tests stay deterministic across CI runners.
#[cfg(test)]
pub fn set_test_tier(tier: Option<PerfTier>) {
    TEST_TIER_OVERRIDE.with(|slot| slot.set(tier));
}

/// Returns the effective [`PerfTier`] after applying any user override.
pub fn effective_tier() -> PerfTier {
    #[cfg(test)]
    {
        return TEST_TIER_OVERRIDE
            .with(std::cell::Cell::get)
            .unwrap_or(PerfTier::Balanced);
    }
    #[cfg(not(test))]
    {
        ensure_detected();
        match mode() {
            PerfTierMode::Auto => PerfTier::from_u8(DETECTED_TIER.load(Ordering::Acquire)),
            PerfTierMode::LowSpec => PerfTier::LowSpec,
            PerfTierMode::Balanced => PerfTier::Balanced,
            PerfTierMode::High => PerfTier::High,
        }
    }
}

/// Returns the dynamic [`BudgetProfile`] for the active [`PerfTier`].
pub fn budgets() -> BudgetProfile {
    BudgetProfile::for_tier(effective_tier())
}

/// True when the system has constrained CPU headroom and lightweight RNNoise 2.0 should be recommended
/// over heavy DeepFilterNet 3 / HybridAdaptive models (without overriding explicit user selection).
pub fn recommend_lightweight_denoise() -> bool {
    ensure_detected();
    effective_tier() == PerfTier::LowSpec || *BASE_CORES.get_or_init(detect_logical_cores) <= 4
}

/// Clamps background worker concurrency strictly to `min(available_parallelism / 2, cap)` (at least 1).
pub fn bg_worker_limit(cap: usize) -> usize {
    let cores = *BASE_CORES.get_or_init(detect_logical_cores);
    (cores / 2).clamp(1, cap.max(1))
}

/// Lowers the calling thread's scheduling priority to `THREAD_PRIORITY_BELOW_NORMAL` on Windows
/// so UI rendering and real-time voice stay fluid on dual/quad-core CPUs. No-op on other platforms.
pub fn lower_current_thread_priority() {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        };
        // SAFETY: `GetCurrentThread()` returns a pseudo-handle valid for the calling thread.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
    }
}

struct BgSemaphore {
    active: Mutex<usize>,
    cv: Condvar,
}

impl BgSemaphore {
    const fn new() -> Self {
        Self {
            active: Mutex::new(0),
            cv: Condvar::new(),
        }
    }
}

static BG_SEMAPHORE: BgSemaphore = BgSemaphore::new();

/// RAII permit holding one slot in the global bounded low-priority background worker pool.
pub struct BgWorkerPermit {
    _private: (),
}

impl Drop for BgWorkerPermit {
    fn drop(&mut self) {
        if let Ok(mut active) = BG_SEMAPHORE.active.lock() {
            *active = active.saturating_sub(1);
            BG_SEMAPHORE.cv.notify_one();
        }
    }
}

/// Blocks until a background worker slot below `bg_worker_limit(cap)` is available.
pub fn acquire_bg_worker(cap: usize) -> BgWorkerPermit {
    let limit = bg_worker_limit(cap);
    let mut active = BG_SEMAPHORE
        .active
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    while *active >= limit {
        active = BG_SEMAPHORE
            .cv
            .wait(active)
            .unwrap_or_else(|e| e.into_inner());
    }
    *active += 1;
    BgWorkerPermit { _private: () }
}

/// Non-blocking attempt to acquire a background worker slot below `bg_worker_limit(cap)`.
#[allow(dead_code)]
pub fn try_acquire_bg_worker(cap: usize) -> Option<BgWorkerPermit> {
    let limit = bg_worker_limit(cap);
    let mut active = BG_SEMAPHORE
        .active
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if *active >= limit {
        return None;
    }
    *active += 1;
    Some(BgWorkerPermit { _private: () })
}

/// Spawns a named background thread clamped to `bg_worker_limit(cap)` with `THREAD_PRIORITY_BELOW_NORMAL`.
#[allow(dead_code)]
pub fn spawn_low_priority<F>(
    name: &'static str,
    cap: usize,
    f: F,
) -> std::io::Result<std::thread::JoinHandle<()>>
where
    F: FnOnce() + Send + 'static,
{
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            lower_current_thread_priority();
            let _permit = acquire_bg_worker(cap);
            f();
        })
}

fn detect_logical_cores() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .max(1)
}

#[cfg(windows)]
fn detect_total_ram_mb() -> u64 {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `status.dwLength` is initialized to exact struct size.
    if unsafe { GlobalMemoryStatusEx(&mut status) }.is_ok() {
        status.ullTotalPhys / (1024 * 1024)
    } else {
        0
    }
}

#[cfg(not(windows))]
fn detect_total_ram_mb() -> u64 {
    let Ok(text) = std::fs::read_to_string("/proc/meminfo") else {
        return 0;
    };
    text.lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))
        .and_then(|rest| {
            rest.trim()
                .trim_end_matches("kB")
                .trim()
                .parse::<u64>()
                .ok()
        })
        .map(|kib| kib / 1024)
        .unwrap_or(0)
}

/// Best-effort discrete GPU VRAM read from the Windows Display class registry key (avoids adding DXGI Cargo feature).
#[cfg(windows)]
fn detect_registry_vram_mb() -> Option<u64> {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_QWORD, RRF_RT_REG_BINARY, RegCloseKey,
        RegGetValueW, RegOpenKeyExW,
    };
    use windows::core::PCWSTR;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let subkey =
        wide(r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}\0000");
    let value_name = wide("HardwareInformation.qwMemorySize");
    let mut hkey = HKEY::default();
    // SAFETY: read-only registry query with properly null-terminated UTF-16 strings.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    };
    if status.is_err() {
        return None;
    }
    let mut bytes = [0u8; 8];
    let mut len = bytes.len() as u32;
    let res = unsafe {
        RegGetValueW(
            hkey,
            PCWSTR::null(),
            PCWSTR(value_name.as_ptr()),
            RRF_RT_QWORD | RRF_RT_REG_BINARY,
            None,
            Some(bytes.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if res.is_ok() {
        let raw = match len {
            8 => u64::from_le_bytes(bytes),
            4 => u64::from(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
            _ => 0,
        };
        if raw > 0 {
            return Some(raw / (1024 * 1024));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_profile_classifies_tiers() {
        let low_ram = HardwareProfile {
            total_ram_mb: 8192,
            logical_cores: 8,
            gpu_name: Some(Arc::from("RTX 3060")),
            integrated_gpu: false,
            vram_mb: Some(12288),
        };
        assert_eq!(low_ram.classify(), PerfTier::LowSpec);

        let low_cores = HardwareProfile {
            total_ram_mb: 16384,
            logical_cores: 4,
            gpu_name: Some(Arc::from("RTX 3060")),
            integrated_gpu: false,
            vram_mb: Some(12288),
        };
        assert_eq!(low_cores.classify(), PerfTier::LowSpec);

        let igpu = HardwareProfile {
            total_ram_mb: 16384,
            logical_cores: 12,
            gpu_name: Some(Arc::from("Intel(R) Iris(R) Xe Graphics")),
            integrated_gpu: true,
            vram_mb: None,
        };
        assert_eq!(igpu.classify(), PerfTier::LowSpec);

        let high = HardwareProfile {
            total_ram_mb: 32768,
            logical_cores: 16,
            gpu_name: Some(Arc::from("NVIDIA GeForce RTX 4070")),
            integrated_gpu: false,
            vram_mb: Some(12288),
        };
        assert_eq!(high.classify(), PerfTier::High);

        let balanced = HardwareProfile {
            total_ram_mb: 12288,
            logical_cores: 6,
            gpu_name: Some(Arc::from("NVIDIA GeForce GTX 1660")),
            integrated_gpu: false,
            vram_mb: Some(6144),
        };
        assert_eq!(balanced.classify(), PerfTier::Balanced);
    }

    #[test]
    fn igpu_heuristic_detects_integrated_and_software_adapters() {
        assert!(looks_integrated_gpu("Intel(R) UHD Graphics 620"));
        assert!(looks_integrated_gpu("Intel(R) Iris(R) Xe Graphics"));
        assert!(looks_integrated_gpu("AMD Radeon(TM) Graphics"));
        assert!(looks_integrated_gpu("Microsoft Basic Render Driver"));
        assert!(!looks_integrated_gpu("NVIDIA GeForce RTX 4070"));
        assert!(!looks_integrated_gpu("AMD Radeon RX 7800 XT"));
    }

    #[test]
    fn budgets_scale_by_tier() {
        let low = BudgetProfile::for_tier(PerfTier::LowSpec);
        let bal = BudgetProfile::for_tier(PerfTier::Balanced);
        let high = BudgetProfile::for_tier(PerfTier::High);
        assert_eq!(low.soundboard_pcm_bytes, 16 * 1024 * 1024);
        assert_eq!(bal.soundboard_pcm_bytes, 64 * 1024 * 1024);
        assert!(high.soundboard_pcm_bytes >= bal.soundboard_pcm_bytes);
        assert!(low.max_gif_decoders < bal.max_gif_decoders);
        assert!(low.static_posters_on_idle);
        assert!(!bal.static_posters_on_idle);
    }

    #[test]
    fn bg_worker_limit_clamps_to_at_least_one() {
        assert!(bg_worker_limit(1) == 1);
        assert!(bg_worker_limit(0) == 1);
        assert!(bg_worker_limit(8) >= 1);
        assert!(bg_worker_limit(8) <= 8);
    }

    #[test]
    fn permit_releases_on_drop() {
        let p = acquire_bg_worker(1);
        assert!(try_acquire_bg_worker(1).is_none());
        drop(p);
        assert!(try_acquire_bg_worker(1).is_some());
    }
}
