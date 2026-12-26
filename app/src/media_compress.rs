//! Auto-fit <= 10 MB attachment compressor for non-Nitro uploads and 1-click "Export for Discord".
//!
//! Compresses images via a resize + JPEG/WebP quality ladder and videos/clips via a streaming
//! frame-by-frame resolution/fps/bitrate ladder (decode -> scale into reusable I420 scratch planes
//! -> OpenH264 H.264 encode -> MP4 mux via `dc_clips::mp4::write`). Runs strictly on bounded
//! background workers (`crate::hardware::acquire_bg_worker(2)`) at below-normal OS thread priority
//! (`crate::hardware::lower_current_thread_priority()`) so voice packets and UI rendering never stutter.

use crate::video_container::VideoTrack;
use dc_clips::mp4::{self, AudioInput, VideoInput, VideoSample};
use dc_clips::sps;
use dc_media::decode::{VodConfig, VodDecoder};
use dc_media::{Layout, Picture};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::webp::WebPEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView};
use openh264::OpenH264API;
use openh264::encoder::{
    BitRate, ColorPrimaries, Complexity, Encoder, EncoderConfig, FrameRate, FrameType,
    IntraFramePeriod, MatrixCoefficients, Profile, RateControlMode, TransferCharacteristics,
    UsageType, VuiConfig,
};
use openh264::formats::YUVSlices;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Standard non-Nitro Discord attachment size ceiling (10 MiB).
pub const DISCORD_FREE_LIMIT_BYTES: u64 = 10 * 1024 * 1024;
/// Target output size ceiling (9.5 MiB) leaving headroom for multipart/MP4 metadata overhead.
pub const TARGET_FIT_BYTES: u64 = 9 * 1024 * 1024 + 512 * 1024;
/// Threshold above which any image offers the manual 1-click "Compress" pill (8 MiB).
pub const MANUAL_COMPRESS_ANY_IMAGE_BYTES: u64 = 8 * 1024 * 1024;
/// Threshold above which PNG images offer the manual 1-click "Compress" pill (4 MiB).
pub const MANUAL_COMPRESS_PNG_BYTES: u64 = 4 * 1024 * 1024;
/// Target output ceiling for manual 1-click image compression (8.5 MiB).
pub const MANUAL_COMPRESS_TARGET_BYTES: u64 = 8 * 1024 * 1024 + 512 * 1024;
/// Storage key for the auto-fit upload compression toggle.
const STORAGE_KEY: &str = "autoFitUploads";

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct AutoFitSettings {
    #[serde(default = "default_true")]
    enabled: bool,
}

fn default_true() -> bool {
    true
}

impl Default for AutoFitSettings {
    fn default() -> Self {
        Self { enabled: true }
    }
}

static AUTO_FIT_CACHE: AtomicBool = AtomicBool::new(true);
static AUTO_FIT_LOADED: AtomicBool = AtomicBool::new(false);

fn ensure_loaded() {
    if !AUTO_FIT_LOADED.swap(true, Ordering::AcqRel) {
        let enabled = crate::storage::get(STORAGE_KEY)
            .and_then(|v| serde_json::from_value::<AutoFitSettings>(v).ok())
            .map_or(true, |s| s.enabled);
        AUTO_FIT_CACHE.store(enabled, Ordering::Release);
    }
}

/// Whether automatic <= 10 MB attachment compression is enabled.
pub fn auto_fit_enabled() -> bool {
    ensure_loaded();
    AUTO_FIT_CACHE.load(Ordering::Acquire)
}

/// Updates and persists the automatic <= 10 MB attachment compression toggle.
pub fn set_auto_fit_enabled(enabled: bool) {
    AUTO_FIT_LOADED.store(true, Ordering::Release);
    AUTO_FIT_CACHE.store(enabled, Ordering::Release);
    let val = serde_json::to_value(AutoFitSettings { enabled }).unwrap_or_default();
    crate::storage::set(STORAGE_KEY, val);
}

/// Progress snapshot reported during background compression.
#[derive(Clone, Debug)]
pub struct CompressionProgress {
    pub stage: &'static str,
    pub percent: u8,
    pub attempt: usize,
    pub total_attempts: usize,
}

/// Callback invoked periodically while compressing a file.
pub type ProgressFn = Arc<dyn Fn(CompressionProgress) + Send + Sync>;

/// Result of attempting to fit a file under `target_bytes`.
#[derive(Clone, Debug)]
pub enum CompressOutcome {
    /// File was already within the target ceiling (or compression wasn't applicable).
    Unchanged(PathBuf),
    /// File was compressed into `path`.
    Compressed {
        path: PathBuf,
        original_bytes: u64,
        compressed_bytes: u64,
        is_temp: bool,
    },
}

impl CompressOutcome {
    pub fn path(&self) -> &Path {
        match self {
            Self::Unchanged(p) => p,
            Self::Compressed { path, .. } => path,
        }
    }
}

fn extension_lower(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

pub fn is_image_path(path: &Path) -> bool {
    matches!(
        extension_lower(path).as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "ico"
    )
}

pub fn is_video_path(path: &Path) -> bool {
    matches!(
        extension_lower(path).as_str(),
        "mp4" | "m4v" | "mov" | "webm" | "mkv"
    )
}

/// Returns `true` when `path` is a compressible image or video exceeding `limit_bytes`.
pub fn should_auto_fit(path: &Path, limit_bytes: u64) -> bool {
    if !auto_fit_enabled() {
        return false;
    }
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() <= limit_bytes {
        return false;
    }
    is_image_path(path) || is_video_path(path)
}

/// Returns `true` when a pending image attachment should show the 1-click "Compress" pill.
pub fn should_offer_manual_compress(path: &Path, file_bytes: u64) -> bool {
    if !is_image_path(path) {
        return false;
    }
    let ext = extension_lower(path);
    file_bytes > MANUAL_COMPRESS_ANY_IMAGE_BYTES
        || (ext == "png" && file_bytes > MANUAL_COMPRESS_PNG_BYTES)
}

/// Compresses an oversized pending image attachment off the UI thread targeting `<= 8.5 MiB`
/// and strictly smaller than its original byte size. Uses only already-present `image` codecs
/// (JPEG / WebP).
pub fn compress_image_for_discord(path: &Path) -> Result<CompressOutcome, String> {
    let meta = fs::metadata(path).map_err(|e| format!("failed to stat image: {e}"))?;
    let original_bytes = meta.len();
    if !is_image_path(path) {
        return Ok(CompressOutcome::Unchanged(path.to_path_buf()));
    }
    let _permit = crate::hardware::acquire_bg_worker(2);
    crate::hardware::lower_current_thread_priority();

    let target = MANUAL_COMPRESS_TARGET_BYTES.min(original_bytes.saturating_sub(1));
    if target == 0 {
        return Ok(CompressOutcome::Unchanged(path.to_path_buf()));
    }
    let progress = None;
    let outcome = compress_image_to_fit(path, original_bytes, target, &progress)?;
    if let CompressOutcome::Compressed {
        compressed_bytes,
        path: ref out_path,
        is_temp,
        ..
    } = outcome
        && compressed_bytes >= original_bytes
    {
        if is_temp {
            let _ = fs::remove_file(out_path);
        }
        return Ok(CompressOutcome::Unchanged(path.to_path_buf()));
    }
    Ok(outcome)
}

fn temp_dir() -> PathBuf {
    std::env::temp_dir().join("gravecord-autofit")
}

fn temp_output_path(source: &Path, ext: &str) -> PathBuf {
    let stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("media");
    let clean: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    temp_dir().join(format!("{clean}-{}.{ext}", uuid::Uuid::new_v4().simple()))
}

fn emit(
    progress: &Option<ProgressFn>,
    stage: &'static str,
    percent: u8,
    attempt: usize,
    total: usize,
) {
    if let Some(cb) = progress {
        cb(CompressionProgress {
            stage,
            percent: percent.min(100),
            attempt,
            total_attempts: total,
        });
    }
}

/// Compresses `path` to fit under `target_bytes` (typically [`TARGET_FIT_BYTES`]).
///
/// Runs inside a bounded background worker permit (`acquire_bg_worker(2)`) at below-normal OS
/// thread priority so weak CPUs stay responsive.
pub fn compress_to_fit(
    path: &Path,
    target_bytes: u64,
    progress: Option<ProgressFn>,
) -> Result<CompressOutcome, String> {
    let meta = fs::metadata(path).map_err(|e| format!("failed to stat file: {e}"))?;
    let original_bytes = meta.len();
    if original_bytes <= target_bytes {
        return Ok(CompressOutcome::Unchanged(path.to_path_buf()));
    }
    let _permit = crate::hardware::acquire_bg_worker(2);
    crate::hardware::lower_current_thread_priority();

    if is_image_path(path) {
        compress_image_to_fit(path, original_bytes, target_bytes, &progress)
    } else if is_video_path(path) {
        compress_video_to_fit(path, original_bytes, target_bytes, None, &progress)
    } else {
        Ok(CompressOutcome::Unchanged(path.to_path_buf()))
    }
}

/// Compresses a video/clip file directly to `dest_path` (atomically via `.mp4.part` rename),
/// fitting strictly under `target_bytes` (used by 1-click "Export for Discord").
pub fn compress_video_to_path(
    source: &Path,
    dest_path: &Path,
    target_bytes: u64,
    progress: Option<ProgressFn>,
) -> Result<u64, String> {
    let meta = fs::metadata(source).map_err(|e| format!("failed to stat video: {e}"))?;
    let original_bytes = meta.len();
    let _permit = crate::hardware::acquire_bg_worker(2);
    crate::hardware::lower_current_thread_priority();

    if original_bytes <= target_bytes {
        if let Some(parent) = dest_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("failed to create directory: {e}"))?;
        }
        let part = dest_path.with_extension("mp4.part");
        let copy_res = fs::copy(source, &part).and_then(|bytes| {
            fs::rename(&part, dest_path)?;
            Ok(bytes)
        });
        if copy_res.is_err() {
            let _ = fs::remove_file(&part);
        }
        return copy_res.map_err(|e| format!("failed to copy video: {e}"));
    }

    match compress_video_to_fit(
        source,
        original_bytes,
        target_bytes,
        Some(dest_path),
        &progress,
    )? {
        CompressOutcome::Compressed {
            compressed_bytes, ..
        } => Ok(compressed_bytes),
        CompressOutcome::Unchanged(_) => Ok(original_bytes),
    }
}

fn has_meaningful_alpha(img: &DynamicImage) -> bool {
    match img {
        DynamicImage::ImageRgba8(buf) => buf.pixels().any(|p| p[3] < 250),
        DynamicImage::ImageLumaA8(buf) => buf.pixels().any(|p| p[1] < 250),
        DynamicImage::ImageRgba16(buf) => buf.pixels().any(|p| p[3] < 64_000),
        DynamicImage::ImageLumaA16(buf) => buf.pixels().any(|p| p[1] < 64_000),
        _ => false,
    }
}

fn write_atomic_bytes(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("failed to create temp dir: {e}"))?;
    }
    let part = dest.with_extension("part");
    let res = (|| {
        let mut out = BufWriter::new(File::create(&part)?);
        out.write_all(bytes)?;
        out.flush()?;
        fs::rename(&part, dest)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&part);
    }
    res.map_err(|e| format!("failed to write compressed file: {e}"))
}

fn compress_image_to_fit(
    path: &Path,
    original_bytes: u64,
    target_bytes: u64,
    progress: &Option<ProgressFn>,
) -> Result<CompressOutcome, String> {
    emit(progress, "Decoding image...", 5, 0, 1);
    let decoded = image::open(path).map_err(|e| format!("failed to decode image: {e}"))?;
    let (src_w, src_h) = decoded.dimensions();
    let keep_alpha = has_meaningful_alpha(&decoded);

    let max_dims: [Option<u32>; 7] = [
        None,
        Some(1920),
        Some(1600),
        Some(1280),
        Some(960),
        Some(720),
        Some(512),
    ];
    let qualities: [u8; 6] = [88, 78, 68, 58, 48, 38];
    let total_steps = max_dims.len() * qualities.len();
    let mut step = 0usize;
    let mut encoded_buf = Vec::new();
    let mut best_fit: Option<(Vec<u8>, &'static str)> = None;

    for max_dim in max_dims {
        let scaled = match max_dim {
            Some(limit) if src_w > limit || src_h > limit => {
                decoded.resize(limit, limit, FilterType::Triangle)
            }
            Some(_) => continue,
            None => decoded.clone(),
        };

        // For transparent images, try lossless WebP first before falling back to JPEG.
        if keep_alpha {
            encoded_buf.clear();
            let webp_res = WebPEncoder::new_lossless(&mut encoded_buf).encode(
                scaled.to_rgba8().as_raw(),
                scaled.width(),
                scaled.height(),
                image::ExtendedColorType::Rgba8,
            );
            if webp_res.is_ok() && (encoded_buf.len() as u64) <= target_bytes {
                best_fit = Some((encoded_buf.clone(), "webp"));
                break;
            }
        }

        let rgb = scaled.to_rgb8();
        for &quality in &qualities {
            step += 1;
            let pct = 10 + ((step * 85) / total_steps.max(1)) as u8;
            emit(progress, "Compressing image...", pct, step, total_steps);
            encoded_buf.clear();
            if JpegEncoder::new_with_quality(&mut encoded_buf, quality)
                .encode_image(&rgb)
                .is_ok()
                && (encoded_buf.len() as u64) <= target_bytes
            {
                best_fit = Some((encoded_buf.clone(), "jpg"));
                break;
            }
        }
        if best_fit.is_some() {
            break;
        }
    }

    let (bytes, ext) =
        best_fit.ok_or_else(|| format!("could not compress image below {} bytes", target_bytes))?;
    let out_path = temp_output_path(path, ext);
    write_atomic_bytes(&out_path, &bytes)?;
    emit(progress, "Compressed", 100, step.max(1), total_steps.max(1));
    Ok(CompressOutcome::Compressed {
        path: out_path,
        original_bytes,
        compressed_bytes: bytes.len() as u64,
        is_temp: true,
    })
}

/// Resolution/FPS ladder rungs ordered from highest to lowest quality.
const VIDEO_LADDER: [(u32, u32, u32); 5] = [
    (1920, 1080, 60),
    (1280, 720, 30),
    (960, 540, 30),
    (854, 480, 24),
    (640, 360, 24),
];

fn fit_even(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let scale = (f64::from(max_w) / f64::from(src_w.max(1)))
        .min(f64::from(max_h) / f64::from(src_h.max(1)))
        .min(1.0);
    let w = (((f64::from(src_w) * scale).round() as u32) & !1).max(2);
    let h = (((f64::from(src_h) * scale).round() as u32) & !1).max(2);
    (w, h)
}

/// Scales `picture` into pre-allocated planar I420 buffers `(y, u, v)` of dimensions `(out_w, out_h)`.
/// Reuses existing buffer allocations across frames to keep RAM usage flat.
fn scale_picture_to_i420(
    picture: &Picture,
    out_w: usize,
    out_h: usize,
    y_out: &mut Vec<u8>,
    u_out: &mut Vec<u8>,
    v_out: &mut Vec<u8>,
) -> bool {
    let cw = out_w / 2;
    let ch = out_h / 2;
    y_out.resize(out_w * out_h, 16);
    u_out.resize(cw * ch, 128);
    v_out.resize(cw * ch, 128);

    let (src_w, src_h) = (picture.width as usize, picture.height as usize);
    if src_w == 0 || src_h == 0 {
        return false;
    }
    let Some(data) = picture.materialize() else {
        return false;
    };
    let Some(expected) = picture.layout.len(picture.width, picture.height) else {
        return false;
    };
    if data.len() != expected {
        return false;
    }
    let src_cw = src_w.div_ceil(2);
    let src_ch = src_h.div_ceil(2);
    let plane = src_w * src_h;

    match picture.layout {
        Layout::I420 => {
            let v_base = plane + src_cw * src_ch;
            for dy in 0..out_h {
                let sy = (dy * src_h / out_h).min(src_h - 1);
                let srow = &data[sy * src_w..(sy + 1) * src_w];
                let drow = &mut y_out[dy * out_w..(dy + 1) * out_w];
                for dx in 0..out_w {
                    let sx = (dx * src_w / out_w).min(src_w - 1);
                    drow[dx] = srow[sx];
                }
            }
            for dy in 0..ch {
                let sy = (dy * src_ch / ch).min(src_ch - 1);
                let su = &data[plane + sy * src_cw..plane + (sy + 1) * src_cw];
                let sv = &data[v_base + sy * src_cw..v_base + (sy + 1) * src_cw];
                let du = &mut u_out[dy * cw..(dy + 1) * cw];
                let dv = &mut v_out[dy * cw..(dy + 1) * cw];
                for dx in 0..cw {
                    let sx = (dx * src_cw / cw).min(src_cw - 1);
                    du[dx] = su[sx];
                    dv[dx] = sv[sx];
                }
            }
            true
        }
        Layout::Nv12 => {
            for dy in 0..out_h {
                let sy = (dy * src_h / out_h).min(src_h - 1);
                let srow = &data[sy * src_w..(sy + 1) * src_w];
                let drow = &mut y_out[dy * out_w..(dy + 1) * out_w];
                for dx in 0..out_w {
                    let sx = (dx * src_w / out_w).min(src_w - 1);
                    drow[dx] = srow[sx];
                }
            }
            for dy in 0..ch {
                let sy = (dy * src_ch / ch).min(src_ch - 1);
                let suv = &data[plane + sy * src_cw * 2..plane + (sy + 1) * src_cw * 2];
                let du = &mut u_out[dy * cw..(dy + 1) * cw];
                let dv = &mut v_out[dy * cw..(dy + 1) * cw];
                for dx in 0..cw {
                    let sx = (dx * src_cw / cw).min(src_cw - 1);
                    du[dx] = suv[sx * 2];
                    dv[dx] = suv[sx * 2 + 1];
                }
            }
            true
        }
        Layout::Rgba => {
            for dy in 0..out_h {
                let sy = (dy * src_h / out_h).min(src_h - 1);
                let drow = &mut y_out[dy * out_w..(dy + 1) * out_w];
                for dx in 0..out_w {
                    let sx = (dx * src_w / out_w).min(src_w - 1);
                    let off = (sy * src_w + sx) * 4;
                    let r = i32::from(data[off]);
                    let g = i32::from(data[off + 1]);
                    let b = i32::from(data[off + 2]);
                    drow[dx] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(16, 235) as u8;
                }
            }
            for dy in 0..ch {
                let sy = ((dy * 2) * src_h / out_h).min(src_h - 1);
                let du = &mut u_out[dy * cw..(dy + 1) * cw];
                let dv = &mut v_out[dy * cw..(dy + 1) * cw];
                for dx in 0..cw {
                    let sx = ((dx * 2) * src_w / out_w).min(src_w - 1);
                    let off = (sy * src_w + sx) * 4;
                    let r = i32::from(data[off]);
                    let g = i32::from(data[off + 1]);
                    let b = i32::from(data[off + 2]);
                    du[dx] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
                    dv[dx] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
                }
            }
            true
        }
    }
}

fn transcode_video_pass(
    bytes: &[u8],
    audio_tracks: &[AudioInput],
    dest_path: &Path,
    out_w: u32,
    out_h: u32,
    target_fps: u32,
    video_bps: u32,
    attempt: usize,
    total_attempts: usize,
    progress: &Option<ProgressFn>,
) -> Result<u64, String> {
    let track = VideoTrack::read(bytes).map_err(|e| e.to_string())?;
    let (samples, _, reorder_depth) = track.vod_timing();
    if samples.is_empty() {
        return Err("video contains no samples".to_owned());
    }
    let dims = track.dimensions();
    let mut decoder = VodDecoder::new_cpu(VodConfig {
        codec: track.codec(),
        width: dims.map(|(w, _)| w),
        height: dims.map(|(_, h)| h),
        extra_data: track.extra_data(),
    })
    .map_err(|e| e.to_string())?;
    decoder.set_reorder(reorder_depth);

    let colour = VuiConfig::new()
        .color_primaries(ColorPrimaries::Bt709)
        .transfer_characteristics(TransferCharacteristics::Bt709)
        .matrix_coefficients(MatrixCoefficients::Smpte170M)
        .full_range(false);
    let gop = (target_fps * 2).max(1);
    let enc_cfg = EncoderConfig::new()
        .vui(colour)
        .bitrate(BitRate::from_bps(video_bps))
        .max_frame_rate(FrameRate::from_hz(target_fps as f32))
        .rate_control_mode(RateControlMode::Bitrate)
        .intra_frame_period(IntraFramePeriod::from_num_frames(gop))
        .profile(Profile::Baseline)
        .usage_type(UsageType::CameraVideoRealTime)
        .complexity(Complexity::Low)
        .num_threads(crate::hardware::bg_worker_limit(2) as u16);

    let mut encoder = Encoder::with_api_config(OpenH264API::from_source(), enc_cfg)
        .map_err(|e| format!("openh264 encoder failed to start: {e}"))?;

    let mut y_buf = Vec::new();
    let mut u_buf = Vec::new();
    let mut v_buf = Vec::new();
    let mut encoded_samples: Vec<VideoSample> = Vec::new();
    let mut sps_nal: Option<Vec<u8>> = None;
    let mut pps_nal: Option<Vec<u8>> = None;
    let mut annex_b = Vec::new();
    let frame_ticks = (mp4::VIDEO_TIMESCALE / target_fps.max(1)).max(1);
    let min_step_100ns = 10_000_000i64 / i64::from(target_fps.max(1));
    let mut last_kept_pts: Option<i64> = None;
    let mut frame_index = 0u64;
    let total_samples = samples.len().max(1);

    let mut push_encoded = |picture: &Picture, pts_100ns: i64| -> Result<(), String> {
        if let Some(prev) = last_kept_pts
            && pts_100ns - prev < min_step_100ns
        {
            return Ok(());
        }
        last_kept_pts = Some(pts_100ns);
        if !scale_picture_to_i420(
            picture,
            out_w as usize,
            out_h as usize,
            &mut y_buf,
            &mut u_buf,
            &mut v_buf,
        ) {
            return Ok(());
        }
        let slices = YUVSlices::new(
            (&y_buf, &u_buf, &v_buf),
            (out_w as usize, out_h as usize),
            (out_w as usize, out_w as usize / 2, out_w as usize / 2),
        );
        let ts_ms = (frame_index * 1000) / u64::from(target_fps.max(1));
        frame_index += 1;
        let bit_stream = encoder
            .encode_at(&slices, openh264::Timestamp::from_millis(ts_ms))
            .map_err(|e| format!("H.264 encode failed: {e}"))?;
        if matches!(
            bit_stream.frame_type(),
            FrameType::Skip | FrameType::Invalid
        ) {
            return Ok(());
        }
        let keyframe = matches!(bit_stream.frame_type(), FrameType::IDR | FrameType::I);
        annex_b.clear();
        for layer_idx in 0..bit_stream.num_layers() {
            if let Some(layer) = bit_stream.layer(layer_idx) {
                for nal_idx in 0..layer.nal_count() {
                    if let Some(nal) = layer.nal_unit(nal_idx) {
                        annex_b.extend_from_slice(nal);
                    }
                }
            }
        }
        if sps_nal.is_none() || pps_nal.is_none() {
            for nal in dc_media::h264::nals(&annex_b) {
                match nal[0] & 31 {
                    dc_media::h264::NAL_SPS => sps_nal = Some(nal.to_vec()),
                    dc_media::h264::NAL_PPS => pps_nal = Some(nal.to_vec()),
                    _ => {}
                }
            }
        }
        let packed = mp4::to_length_prefixed(&annex_b);
        if !packed.is_empty() {
            encoded_samples.push(VideoSample {
                data: packed,
                duration: frame_ticks,
                sync: keyframe,
            });
        }
        Ok(())
    };

    for (idx, sample) in samples.iter().enumerate() {
        let unit = track.vod_sample(sample.index)?;
        let decoded = match decoder.decode(&unit, sample.pts_100ns, sample.is_sync) {
            Ok(frames) => frames,
            Err(dc_media::decode::DecodeError::NeedKeyframe) => continue,
            Err(e) => return Err(e.to_string()),
        };
        for (pts, picture) in decoded {
            push_encoded(&picture, pts)?;
        }
        if idx % 15 == 0 || idx + 1 == total_samples {
            let pct = 5 + ((idx + 1) * 90 / total_samples) as u8;
            emit(
                progress,
                "Compressing video...",
                pct,
                attempt,
                total_attempts,
            );
        }
    }
    for (pts, picture) in decoder.finish().map_err(|e| e.to_string())? {
        push_encoded(&picture, pts)?;
    }

    let (Some(sps_bytes), Some(pps_bytes)) = (sps_nal, pps_nal) else {
        return Err("encoded video is missing H.264 SPS/PPS".to_owned());
    };
    let info = sps::parse(&sps_bytes).ok_or_else(|| "invalid H.264 SPS".to_owned())?;
    let video_in = VideoInput {
        sps: sps_bytes,
        pps: pps_bytes,
        info,
        samples: encoded_samples,
    };

    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("failed to create output dir: {e}"))?;
    }
    let part = dest_path.with_extension("mp4.part");
    let written = (|| -> std::io::Result<u64> {
        let file = File::create(&part)?;
        let mut writer = BufWriter::new(file);
        let size = mp4::write(&mut writer, &video_in, audio_tracks, &[])?;
        writer.flush()?;
        fs::rename(&part, dest_path)?;
        Ok(size)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&part);
    }
    written.map_err(|e| format!("failed to write compressed MP4: {e}"))
}

fn compress_video_to_fit(
    path: &Path,
    original_bytes: u64,
    target_bytes: u64,
    explicit_dest: Option<&Path>,
    progress: &Option<ProgressFn>,
) -> Result<CompressOutcome, String> {
    emit(progress, "Analyzing video...", 2, 0, VIDEO_LADDER.len());
    let bytes = fs::read(path).map_err(|e| format!("failed to read video: {e}"))?;
    let track = VideoTrack::read(&bytes).map_err(|e| e.to_string())?;
    let (src_w, src_h) = track.dimensions().unwrap_or((1280, 720));
    let duration_s = track
        .durations()
        .map(|d| d.iter().map(|x| x.as_secs_f64()).sum::<f64>())
        .unwrap_or(1.0)
        .max(0.5);

    // Keep Opus audio tracks if present (e.g. Gravecord clips); plain videos gracefully stay silent.
    let audio_tracks = File::open(path)
        .ok()
        .and_then(|mut f| mp4::read_audio_tracks(&mut f).ok())
        .unwrap_or_default();
    let audio_bytes: u64 = audio_tracks
        .iter()
        .flat_map(|t| t.packets.iter().map(|p| p.len() as u64))
        .sum();

    let dest_path = explicit_dest
        .map(Path::to_path_buf)
        .unwrap_or_else(|| temp_output_path(path, "mp4"));
    let available_video_bytes = target_bytes.saturating_sub(audio_bytes).max(128 * 1024);
    let base_video_bps = ((available_video_bytes as f64 * 8.0) / duration_s * 0.88)
        .clamp(120_000.0, 12_000_000.0) as u32;

    let mut scale_factor = 1.0_f64;
    for (idx, &(max_w, max_h, fps)) in VIDEO_LADDER.iter().enumerate() {
        let (out_w, out_h) = fit_even(src_w, src_h, max_w, max_h);
        let bitrate = ((base_video_bps as f64) * scale_factor).max(100_000.0) as u32;
        let written = transcode_video_pass(
            &bytes,
            &audio_tracks,
            &dest_path,
            out_w,
            out_h,
            fps,
            bitrate,
            idx + 1,
            VIDEO_LADDER.len(),
            progress,
        )?;
        if written <= target_bytes {
            emit(progress, "Compressed", 100, idx + 1, VIDEO_LADDER.len());
            return Ok(CompressOutcome::Compressed {
                path: dest_path,
                original_bytes,
                compressed_bytes: written,
                is_temp: explicit_dest.is_none(),
            });
        }
        scale_factor *= 0.72;
    }

    let final_len = fs::metadata(&dest_path).map_or(0, |m| m.len());
    if final_len > 0 && final_len <= target_bytes {
        Ok(CompressOutcome::Compressed {
            path: dest_path,
            original_bytes,
            compressed_bytes: final_len,
            is_temp: explicit_dest.is_none(),
        })
    } else {
        let _ = fs::remove_file(&dest_path);
        Err(format!(
            "could not compress video below {target_bytes} bytes (smallest: {final_len} bytes)"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_even_preserves_aspect_and_never_upscales() {
        assert_eq!(fit_even(1920, 1080, 1280, 720), (1280, 720));
        assert_eq!(fit_even(640, 360, 1920, 1080), (640, 360));
        assert_eq!(fit_even(1281, 721, 1281, 721), (1280, 720));
        assert_eq!(fit_even(100, 100, 2, 2), (2, 2));
    }

    #[test]
    fn target_fit_stays_under_discord_limit() {
        assert!(TARGET_FIT_BYTES < DISCORD_FREE_LIMIT_BYTES);
        assert_eq!(TARGET_FIT_BYTES, 9 * 1024 * 1024 + 512 * 1024);
    }

    #[test]
    fn manual_compress_thresholds_match_discord_policy() {
        assert!(!should_offer_manual_compress(
            Path::new("small.png"),
            2 * 1024 * 1024
        ));
        assert!(should_offer_manual_compress(
            Path::new("large.png"),
            5 * 1024 * 1024
        ));
        assert!(!should_offer_manual_compress(
            Path::new("photo.jpg"),
            6 * 1024 * 1024
        ));
        assert!(should_offer_manual_compress(
            Path::new("huge.jpg"),
            9 * 1024 * 1024
        ));
        assert!(!should_offer_manual_compress(
            Path::new("archive.zip"),
            20 * 1024 * 1024
        ));
        assert!(MANUAL_COMPRESS_TARGET_BYTES < DISCORD_FREE_LIMIT_BYTES);
    }
}
