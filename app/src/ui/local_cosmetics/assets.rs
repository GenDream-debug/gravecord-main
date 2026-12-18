//! Isolated image loader & bounded disk cache. Zero Discord auth headers, cookies, or referrer.
use reqwest::Url;
use sha2::{Digest, Sha256};
use std::{
    io::{Cursor, Read},
    path::{Path, PathBuf},
    time::Duration,
};

pub(in crate::ui) const LIMIT: usize = 8 * 1024 * 1024;
pub(in crate::ui) const REMOTE_LIMIT: usize = 12 * 1024 * 1024;
const DISK_CACHE_BUDGET_BYTES: u64 = 96 * 1024 * 1024;
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) enum AssetError {
    InvalidUrl,
    HttpStatus(u16),
    HtmlResponse,
    TooLarge,
    UnsupportedFormat,
    Network(String),
}

impl AssetError {
    pub fn short_message(&self) -> String {
        match self {
            Self::InvalidUrl => "Invalid or unsafe image URL.".to_owned(),
            Self::HttpStatus(code) => format!("Image host returned HTTP {code}."),
            Self::HtmlResponse => {
                "URL returned an HTML webpage instead of a direct image.".to_owned()
            }
            Self::TooLarge => "Image exceeds the 12 MiB limit.".to_owned(),
            Self::UnsupportedFormat => {
                "Unsupported or corrupt image (use GIF, WebP, PNG, or JPEG).".to_owned()
            }
            Self::Network(msg) => format!("Network error: {msg}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct AssetInfo {
    pub animated: bool,
    pub width: u32,
    pub height: u32,
    pub bytes_len: usize,
    pub format_label: &'static str,
}

impl AssetInfo {
    pub fn size_label(&self) -> String {
        let mib = self.bytes_len as f64 / (1024.0 * 1024.0);
        if mib >= 0.95 {
            format!("{mib:.1} MiB")
        } else {
            format!("{} KiB", (self.bytes_len / 1024).max(1))
        }
    }

    pub fn badge_text(&self) -> String {
        let size_str = self.size_label();
        if self.animated {
            format!(
                "Animated {} detected · {} ({}×{})",
                self.format_label, size_str, self.width, self.height
            )
        } else {
            format!(
                "Static {} · {} ({}×{})",
                self.format_label, size_str, self.width, self.height
            )
        }
    }

    /// Friendly validation pill for the Quick Banner Popover, e.g. `"Animated GIF · 1.6 MiB · Shareable"`.
    pub fn shareable_badge_text(&self, is_local_file: bool) -> String {
        let kind = if self.animated {
            format!("Animated {}", self.format_label)
        } else {
            format!("Static {}", self.format_label)
        };
        let size_str = self.size_label();
        if is_local_file && self.bytes_len > LIMIT {
            format!("{kind} · {size_str} · Too large to share (max 8 MiB)")
        } else if is_local_file {
            format!("{kind} · {size_str} · Auto-shared on publish")
        } else {
            format!("{kind} · {size_str} · Shareable")
        }
    }
}

pub(in crate::ui) fn file_url(path: &Path) -> Option<String> {
    Url::from_file_path(path)
        .ok()
        .filter(|u| u.host_str().is_none())
        .map(Into::into)
}

/// Normalizes common direct-image share URLs (Google Drive, Dropbox) while leaving standard URLs untouched.
pub(in crate::ui) fn normalize_direct_image_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(mut url) = Url::parse(trimmed) {
        if let Some(host) = url.host_str().map(str::to_ascii_lowercase) {
            if host == "drive.google.com" {
                let path = url.path().to_owned();
                if let Some(rest) = path.strip_prefix("/file/d/")
                    && let Some(id) = rest.split('/').next()
                    && !id.is_empty()
                {
                    return format!(
                        "https://drive.usercontent.google.com/download?id={id}&export=download"
                    );
                }
                if let Some((_, id)) = url.query_pairs().find(|(k, _)| k == "id")
                    && !id.is_empty()
                {
                    return format!(
                        "https://drive.usercontent.google.com/download?id={id}&export=download"
                    );
                }
            } else if host.ends_with("dropbox.com") {
                let mut changed = false;
                let pairs: Vec<(String, String)> = url
                    .query_pairs()
                    .map(|(k, v)| {
                        if k == "dl" && v == "0" {
                            changed = true;
                            ("dl".to_owned(), "1".to_owned())
                        } else {
                            (k.into_owned(), v.into_owned())
                        }
                    })
                    .collect();
                if changed {
                    url.query_pairs_mut().clear().extend_pairs(pairs);
                    return url.into();
                }
            }
        }
    }
    trimmed.to_owned()
}

fn parse(raw: &str) -> Option<Url> {
    let normalized = normalize_direct_image_url(raw);
    let url = Url::parse(&normalized).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    match url.scheme() {
        "http" | "https" if url.host_str().is_some() => Some(url),
        "file" if url.host_str().is_none() && url.to_file_path().is_ok() => Some(url),
        _ => None,
    }
}

pub(in crate::ui) fn valid(raw: &str) -> bool {
    parse(raw).is_some()
}

fn has_apng_actl_multi_frame(bytes: &[u8]) -> bool {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return false;
    }
    let mut pos = 8usize;
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let kind = &bytes[pos + 4..pos + 8];
        if kind == b"acTL" && len >= 4 && pos + 12 <= bytes.len() {
            let frames = u32::from_be_bytes([
                bytes[pos + 8],
                bytes[pos + 9],
                bytes[pos + 10],
                bytes[pos + 11],
            ]);
            return frames > 1;
        }
        if kind == b"IEND" || kind == b"IDAT" {
            break;
        }
        let Some(next) = pos.checked_add(12).and_then(|v| v.checked_add(len)) else {
            break;
        };
        pos = next;
    }
    false
}

pub(in crate::ui) fn animated(bytes: &[u8]) -> bool {
    crate::ui::gif_tiles::animated(bytes) || has_apng_actl_multi_frame(bytes)
}

pub(in crate::ui) fn inspect(bytes: &[u8]) -> Option<AssetInfo> {
    if bytes.len() > REMOTE_LIMIT {
        return None;
    }
    let fmt = image::guess_format(bytes).ok()?;
    let format_label = match fmt {
        image::ImageFormat::Gif => "GIF",
        image::ImageFormat::WebP => "WebP",
        image::ImageFormat::Png => {
            if has_apng_actl_multi_frame(bytes) {
                "APNG"
            } else {
                "PNG"
            }
        }
        image::ImageFormat::Jpeg => "JPEG",
        _ => return None,
    };
    let (width, height) = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    if width == 0
        || height == 0
        || width > 8192
        || height > 8192
        || u64::from(width) * u64::from(height) > 16_777_216
    {
        return None;
    }
    Some(AssetInfo {
        animated: animated(bytes),
        width,
        height,
        bytes_len: bytes.len(),
        format_label,
    })
}

pub(in crate::ui) fn validate(bytes: &[u8]) -> bool {
    bytes.len() <= LIMIT && inspect(bytes).is_some()
}

pub(in crate::ui) fn validate_remote(bytes: &[u8]) -> bool {
    bytes.len() <= REMOTE_LIMIT && inspect(bytes).is_some()
}

fn looks_like_html(bytes: &[u8]) -> bool {
    let trimmed = bytes
        .iter()
        .copied()
        .skip_while(|b| b.is_ascii_whitespace())
        .take(64)
        .collect::<Vec<u8>>();
    let lower = String::from_utf8_lossy(&trimmed).to_ascii_lowercase();
    lower.starts_with("<!doctype")
        || lower.starts_with("<html")
        || lower.starts_with("<head")
        || lower.starts_with("<script")
        || lower.starts_with("<?xml")
}

fn cache_dir() -> Option<PathBuf> {
    crate::storage::data_dir().map(|d| d.join("local_cosmetics_cache"))
}

/// Strips volatile Discord CDN signing query parameters (`ex`, `is`, `hm`) while keeping host, path, and
/// other query params intact so refreshed attachment URLs hit the disk cache without colliding across attachments.
pub(in crate::ui) fn canonical_cache_key(source: &str) -> String {
    if let Ok(mut url) = Url::parse(source)
        && matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some_and(|h| {
            let h = h.to_ascii_lowercase();
            h == "cdn.discordapp.com" || h == "media.discordapp.net"
        })
        && (url.path().starts_with("/attachments/")
            || url.path().starts_with("/ephemeral-attachments/"))
    {
        let kept: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(k, _)| !matches!(k.as_ref(), "ex" | "is" | "hm"))
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        if kept.is_empty() {
            url.set_query(None);
        } else {
            url.query_pairs_mut().clear().extend_pairs(kept);
        }
        return url.into();
    }
    source.to_owned()
}

fn cache_key_file(source: &str) -> Option<PathBuf> {
    let dir = cache_dir()?;
    let canonical = canonical_cache_key(source);
    let mut hasher = Sha256::new();
    hasher.update(canonical.as_bytes());
    let hex: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Some(dir.join(format!("{hex}.bin")))
}

fn cache_alias_file(uid: u64, slot: &str) -> Option<PathBuf> {
    let dir = cache_dir()?;
    Some(dir.join(format!("u_{uid}_{slot}.bin")))
}

pub(in crate::ui) fn disk_cache_read(source: &str) -> Option<Vec<u8>> {
    let path = cache_key_file(source)?;
    let bytes = std::fs::read(path).ok()?;
    validate_remote(&bytes).then_some(bytes)
}

pub(in crate::ui) fn disk_cache_read_alias(uid: u64, slot: &str) -> Option<Vec<u8>> {
    let path = cache_alias_file(uid, slot)?;
    let bytes = std::fs::read(path).ok()?;
    validate_remote(&bytes).then_some(bytes)
}

pub(in crate::ui) fn disk_cache_write(source: &str, uid: u64, slot: &str, bytes: &[u8]) {
    let Some(dir) = cache_dir() else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    if let Some(path) = cache_key_file(source) {
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
    if uid > 0
        && let Some(alias) = cache_alias_file(uid, slot)
    {
        let tmp = alias.with_extension("tmp");
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &alias);
        }
    }
    prune_disk_cache(&dir);
}

fn prune_disk_cache(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            let len = meta.len();
            total += len;
            let mtime = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            files.push((path, len, mtime));
        }
    }
    if total <= DISK_CACHE_BUDGET_BYTES {
        return;
    }
    files.sort_by_key(|(_, _, mtime)| *mtime);
    for (path, len, _) in files {
        if total <= DISK_CACHE_BUDGET_BYTES {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

async fn download_detailed(url: Url) -> Result<Vec<u8>, AssetError> {
    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 8 {
                return attempt.error("too many redirects");
            }
            let next = attempt.url();
            if matches!(next.scheme(), "http" | "https")
                && next.host_str().is_some()
                && next.username().is_empty()
                && next.password().is_none()
            {
                attempt.follow()
            } else {
                attempt.error("unsafe redirect blocked")
            }
        }))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(25))
        .build()
        .map_err(|e| AssetError::Network(e.to_string()))?;

    let mut res = client
        .get(url)
        .header(
            "Accept",
            "image/webp,image/apng,image/gif,image/*,*/*;q=0.8",
        )
        .send()
        .await
        .map_err(|e| AssetError::Network(e.to_string()))?;

    let status = res.status();
    if !status.is_success() {
        return Err(AssetError::HttpStatus(status.as_u16()));
    }
    let is_html_ct = res
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/html"));
    if is_html_ct {
        return Err(AssetError::HtmlResponse);
    }
    if res
        .content_length()
        .is_some_and(|n| n > REMOTE_LIMIT as u64)
    {
        return Err(AssetError::TooLarge);
    }
    let mut out = Vec::new();
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|e| AssetError::Network(e.to_string()))?
    {
        if out.len() + chunk.len() > REMOTE_LIMIT {
            return Err(AssetError::TooLarge);
        }
        out.extend_from_slice(&chunk);
    }
    if looks_like_html(&out) {
        return Err(AssetError::HtmlResponse);
    }
    if !validate_remote(&out) {
        return Err(AssetError::UnsupportedFormat);
    }
    Ok(out)
}

pub(in crate::ui) fn read_detailed(raw: &str) -> Result<Vec<u8>, AssetError> {
    let url = parse(raw).ok_or(AssetError::InvalidUrl)?;
    if url.scheme() == "file" {
        let path = url.to_file_path().map_err(|()| AssetError::InvalidUrl)?;
        if !path.is_file() {
            return Err(AssetError::InvalidUrl);
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .map_err(|e| AssetError::Network(e.to_string()))?
            .take(REMOTE_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| AssetError::Network(e.to_string()))?;
        if bytes.len() > REMOTE_LIMIT {
            return Err(AssetError::TooLarge);
        }
        if !validate_remote(&bytes) {
            return Err(AssetError::UnsupportedFormat);
        }
        return Ok(bytes);
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| AssetError::Network(e.to_string()))?;
    rt.block_on(download_detailed(url))
}

pub(in crate::ui) fn read(raw: &str) -> Option<Vec<u8>> {
    read_detailed(raw).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_cosmetics_media_isolation() {
        assert!(!valid("file://remote/share"));
        assert!(!valid("https://a:b@example.com/a"));
        assert!(!valid("ftp://example.com/a"));
        assert!(!validate(&vec![0; LIMIT + 1]));
        assert!(animated(b"RIFFxxxxWEBPVP8Xxxxx\x02\x00"));
        assert!(animated(b"RIFFxxxxWEBP????ANIM"));
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = socket.local_addr().unwrap();
        let reader = std::thread::spawn(move || {
            use std::io::Write;
            let (mut client, _) = socket.accept().unwrap();
            let mut buf = [0; 4096];
            let n = client.read(&mut buf).unwrap();
            client
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
            String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase()
        });
        let _ = read(&format!("http://{addr}/a"));
        let headers = reader.join().unwrap();
        for h in [
            "authorization:",
            "cookie:",
            "x-super-properties:",
            "x-discord-",
            "referer:",
        ] {
            assert!(!headers.contains(h));
        }
    }

    #[test]
    fn magic_byte_animation_and_html_rejection_work() {
        // Google Drive URL normalization
        assert_eq!(
            normalize_direct_image_url("https://drive.google.com/file/d/1ABCxyz/view?usp=sharing"),
            "https://drive.usercontent.google.com/download?id=1ABCxyz&export=download"
        );
        // HTML response detection
        assert!(looks_like_html(
            b"  <!DOCTYPE html><html><body>Rate limit</body></html>"
        ));
        assert!(!looks_like_html(b"GIF89a..."));
        // APNG acTL multi-frame detection (no .png/.apng extension needed)
        let mut apng = b"\x89PNG\r\n\x1a\n".to_vec();
        apng.extend_from_slice(&8u32.to_be_bytes());
        apng.extend_from_slice(b"acTL");
        apng.extend_from_slice(&3u32.to_be_bytes()); // num_frames = 3
        apng.extend_from_slice(&0u32.to_be_bytes());
        assert!(animated(&apng));
    }

    #[test]
    fn canonical_cache_key_strips_discord_signing_params_only() {
        let a1 = "https://cdn.discordapp.com/attachments/10/20/cat.gif?ex=111&is=222&hm=aaa";
        let a2 = "https://cdn.discordapp.com/attachments/10/20/cat.gif?ex=999&is=888&hm=bbb";
        let b1 = "https://cdn.discordapp.com/attachments/10/21/cat.gif?ex=111&is=222&hm=aaa";
        assert_eq!(canonical_cache_key(a1), canonical_cache_key(a2));
        assert_ne!(canonical_cache_key(a1), canonical_cache_key(b1));
        assert_eq!(
            canonical_cache_key(a1),
            "https://cdn.discordapp.com/attachments/10/20/cat.gif"
        );
    }

    #[test]
    fn shareable_badge_text_formats_animated_and_size_limits() {
        let gif = AssetInfo {
            animated: true,
            width: 600,
            height: 240,
            bytes_len: (1.6 * 1024.0 * 1024.0) as usize,
            format_label: "GIF",
        };
        assert_eq!(
            gif.shareable_badge_text(false),
            "Animated GIF · 1.6 MiB · Shareable"
        );
        assert_eq!(
            gif.shareable_badge_text(true),
            "Animated GIF · 1.6 MiB · Auto-shared on publish"
        );
        let huge = AssetInfo {
            bytes_len: LIMIT + 1024,
            ..gif
        };
        assert!(
            huge.shareable_badge_text(true)
                .contains("Too large to share")
        );
    }
}
