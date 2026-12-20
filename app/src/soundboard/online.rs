//! Isolated multi-provider Online Soundboard search and trending engine.
//!
//! Queries `myinstants.com` (EN & IT), `tuna-api.voicemod.net`, `soundbuttons.com` (SSR RSC),
//! and `online-soundboard.com` (SSR RSC + signed URLs) concurrently with per-provider timeouts,
//! a process-wide circuit breaker, canonical category mapping, title deduplication, and
//! round-robin interleaving.
//!
//! Strictly isolated from Discord networking: zero Discord tokens, zero cookies, zero auth
//! headers, HTTPS-only URLs, and private/loopback/file host rejection (including on redirects).

use super::audio_io::validate_audio_magic;
use super::contract::{
    ACCENT_PALETTE, MAX_ONLINE_DOWNLOAD_BYTES, OnlineProviderKind, OnlineSearchResult,
    OnlineSoundItem,
};
use futures_util::stream::{FuturesUnordered, StreamExt};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use regex::Regex;
use reqwest::header::{ACCEPT, ORIGIN, REFERER};
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use url::{Host, Url};

/// Maximum memory held by [`OnlineClipCache`] (24 MiB of compressed audio bytes).
pub const ONLINE_CLIP_CACHE_MAX_BYTES: usize = 24 * 1024 * 1024;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const PROVIDER_TIMEOUT: Duration = Duration::from_millis(3800);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const CIRCUIT_BREAKER_COOLDOWN: Duration = Duration::from_secs(120);
const CIRCUIT_BREAKER_THRESHOLD: u32 = 1;
const MAX_REDIRECTS: usize = 5;
const MAX_HTML_BYTES: usize = 4 * 1024 * 1024;
const MAX_API_JSON_BYTES: usize = 2 * 1024 * 1024;
const MAX_SIGNED_URL_JSON_BYTES: usize = 64 * 1024;
const MYINSTANTS_PAGE_SIZE: usize = 36;

const OSB_ORIGIN: &str = "https://online-soundboard.com";
const OSB_REFERER: &str = "https://online-soundboard.com/";
const OSB_SIGNED_URL_PREFIX: &str = "https://online-soundboard.com/api/signed-url/";
const SOUNDBUTTONS_ORIGIN: &str = "https://soundbuttons.com";

const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Clone, Debug, Default)]
struct ProviderHealth {
    consecutive_failures: u32,
    cooldown_until: Option<Instant>,
}

fn circuit_breakers() -> &'static Mutex<HashMap<OnlineProviderKind, ProviderHealth>> {
    static BREAKERS: OnceLock<Mutex<HashMap<OnlineProviderKind, ProviderHealth>>> = OnceLock::new();
    BREAKERS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn is_provider_in_cooldown(kind: OnlineProviderKind) -> bool {
    let Ok(guard) = circuit_breakers().lock() else {
        return false;
    };
    let Some(health) = guard.get(&kind) else {
        return false;
    };
    health
        .cooldown_until
        .is_some_and(|until| Instant::now() < until)
}

fn record_provider_success(kind: OnlineProviderKind) {
    if let Ok(mut guard) = circuit_breakers().lock() {
        let entry = guard.entry(kind).or_default();
        entry.consecutive_failures = 0;
        entry.cooldown_until = None;
    }
}

fn record_provider_failure(kind: OnlineProviderKind, immediate_cooldown: bool) {
    if let Ok(mut guard) = circuit_breakers().lock() {
        let entry = guard.entry(kind).or_default();
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        if immediate_cooldown || entry.consecutive_failures >= CIRCUIT_BREAKER_THRESHOLD {
            entry.cooldown_until = Some(Instant::now() + CIRCUIT_BREAKER_COOLDOWN);
        }
    }
}

fn looks_like_antibot_html(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    lower.contains("cf-browser-verification")
        || lower.contains("__cf_chl_opt")
        // A passive Cloudflare script also appears on full, usable catalog pages.
        || lower.contains("<title>just a moment...")
        || lower.contains("attention required! | cloudflare")
}

/// Memory-bounded LRU cache mapping online `item_id` to `(audio_bytes, canonical_ext)`.
pub struct OnlineClipCache {
    max_bytes: usize,
    bytes_used: usize,
    entries: HashMap<String, (Vec<u8>, &'static str)>,
    /// Front is least recently used; back is most recently used.
    order: VecDeque<String>,
}

impl Default for OnlineClipCache {
    fn default() -> Self {
        Self::new(ONLINE_CLIP_CACHE_MAX_BYTES)
    }
}

impl OnlineClipCache {
    /// Creates an empty cache bounded to `max_bytes`.
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            bytes_used: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    /// Returns a cloned copy of the cached audio for `item_id`, marking it as most recently used.
    pub fn get(&mut self, item_id: &str) -> Option<(Vec<u8>, &'static str)> {
        let entry = self.entries.get(item_id)?.clone();
        self.touch(item_id);
        Some(entry)
    }

    /// Inserts or replaces `item_id`, evicting the oldest entries until `bytes_used <= max_bytes`.
    /// Entries larger than `max_bytes` are not cached (and any prior entry for `item_id` is dropped).
    pub fn insert(&mut self, item_id: String, bytes: Vec<u8>, ext: &'static str) {
        let item_bytes = bytes.len();
        self.remove_inner(&item_id);
        if item_bytes > self.max_bytes {
            return;
        }
        while self.bytes_used.saturating_add(item_bytes) > self.max_bytes {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some((removed, _)) = self.entries.remove(&oldest) {
                self.bytes_used = self.bytes_used.saturating_sub(removed.len());
            }
        }
        self.bytes_used = self.bytes_used.saturating_add(item_bytes);
        self.order.push_back(item_id.clone());
        self.entries.insert(item_id, (bytes, ext));
    }

    /// Drops all cached clips.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.bytes_used = 0;
    }

    /// Number of clips currently cached.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns true when no clips are cached.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Total bytes occupied by cached audio buffers.
    pub fn bytes_used(&self) -> usize {
        self.bytes_used
    }

    fn remove_inner(&mut self, item_id: &str) {
        if let Some((removed, _)) = self.entries.remove(item_id) {
            self.bytes_used = self.bytes_used.saturating_sub(removed.len());
            self.order.retain(|existing| existing != item_id);
        }
    }

    fn touch(&mut self, item_id: &str) {
        if let Some(pos) = self.order.iter().position(|existing| existing == item_id)
            && let Some(key) = self.order.remove(pos)
        {
            self.order.push_back(key);
        }
    }
}

fn is_forbidden_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0xC0) == 64;
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || is_cgnat
}

fn is_forbidden_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_forbidden_ipv4(v4);
    }
    let seg0 = ip.segments()[0];
    let is_unique_local = (seg0 & 0xFE00) == 0xFC00;
    let is_link_local = (seg0 & 0xFFC0) == 0xFE80;
    ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || is_unique_local || is_link_local
}

/// Validates that `raw` is a safe `https://` URL without userinfo, loopback, or private hosts.
pub(crate) fn validate_safe_https_url(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    let url = Url::parse(trimmed).map_err(|e| format!("Invalid URL: {e}"))?;
    if url.scheme() != "https" {
        return Err("Only HTTPS URLs are allowed.".to_owned());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URLs with embedded credentials are not allowed.".to_owned());
    }
    let Some(host) = url.host() else {
        return Err("URL is missing a valid host.".to_owned());
    };
    match host {
        Host::Ipv4(ip) => {
            if is_forbidden_ipv4(ip) {
                return Err("Refusing to connect to a private or loopback IP address.".to_owned());
            }
        }
        Host::Ipv6(ip) => {
            if is_forbidden_ipv6(ip) {
                return Err("Refusing to connect to a private or loopback IP address.".to_owned());
            }
        }
        Host::Domain(domain) => {
            let lower = domain.trim().to_ascii_lowercase();
            let bare = lower.trim_end_matches('.');
            if bare.is_empty()
                || bare == "localhost"
                || bare.ends_with(".localhost")
                || bare.ends_with(".local")
                || bare.ends_with(".internal")
            {
                return Err("Refusing to connect to a local or internal hostname.".to_owned());
            }
            if let Ok(ip) = bare.parse::<IpAddr>() {
                let forbidden = match ip {
                    IpAddr::V4(v4) => is_forbidden_ipv4(v4),
                    IpAddr::V6(v6) => is_forbidden_ipv6(v6),
                };
                if forbidden {
                    return Err(
                        "Refusing to connect to a private or loopback IP address.".to_owned()
                    );
                }
            }
        }
    }
    Ok(url)
}

fn build_isolated_client() -> Result<reqwest::Client, String> {
    let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= MAX_REDIRECTS {
            return attempt.error("too many redirects");
        }
        if let Err(reason) = validate_safe_https_url(attempt.url().as_str()) {
            return attempt.error(reason);
        }
        attempt.follow()
    });

    reqwest::Client::builder()
        .user_agent(BROWSER_USER_AGENT)
        .timeout(REQUEST_TIMEOUT)
        .connect_timeout(CONNECT_TIMEOUT)
        .redirect(redirect_policy)
        .build()
        .map_err(|e| format!("Failed to build isolated HTTP client: {e}"))
}

fn run_blocking<T>(fut: impl std::future::Future<Output = Result<T, String>>) -> Result<T, String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("Failed to create HTTP runtime: {e}"))?;
    rt.block_on(fut)
}

async fn read_body_capped(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if let Some(len) = response.content_length()
        && len > max_bytes as u64
    {
        return Err("Response exceeded maximum allowed size.".to_owned());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("Failed reading response body: {e}"))?
    {
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err("Response exceeded maximum allowed size.".to_owned());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn accent_for_seed(seed: &str) -> u32 {
    let mut hash: u32 = 2_166_136_261;
    for b in seed.bytes() {
        hash ^= b as u32;
        hash = hash.wrapping_mul(16_777_619);
    }
    ACCENT_PALETTE[(hash as usize) % ACCENT_PALETTE.len()]
}

/// Maps a provider category string into one of the canonical categories (`"Memes"`, `"Games"`,
/// `"Anime"`, `"Reactions"`, `"SFX"`, `"Italia"`). Never returns `"Search"`, `"Trending"`, or `"All"`.
fn canonicalize_category(raw: Option<&str>, active_category: &str) -> String {
    if let Some(value) = raw {
        let lower = value.trim().to_ascii_lowercase();
        if !lower.is_empty() && !matches!(lower.as_str(), "search" | "trending" | "all" | "other") {
            if lower.contains("ital") {
                return "Italia".to_owned();
            }
            if lower.contains("meme")
                || lower.contains("funny")
                || lower.contains("viral")
                || lower.contains("tiktok")
                || lower.contains("brainrot")
                || lower.contains("prank")
            {
                return "Memes".to_owned();
            }
            if lower.contains("game")
                || lower.contains("gaming")
                || lower.contains("minecraft")
                || lower.contains("fortnite")
                || lower.contains("roblox")
            {
                return "Games".to_owned();
            }
            if lower.contains("anime") || lower.contains("manga") || lower.contains("weeb") {
                return "Anime".to_owned();
            }
            if lower.contains("react")
                || lower.contains("laugh")
                || lower.contains("applause")
                || lower.contains("scream")
            {
                return "Reactions".to_owned();
            }
            if lower.contains("sfx")
                || lower.contains("sound effect")
                || lower.contains("effect")
                || lower.contains("noise")
                || lower.contains("alarm")
                || lower.contains("alert")
            {
                return "SFX".to_owned();
            }
        }
    }

    match active_category.trim().to_ascii_lowercase().as_str() {
        "italia" => "Italia".to_owned(),
        "memes" => "Memes".to_owned(),
        "games" => "Games".to_owned(),
        "anime" => "Anime".to_owned(),
        "reactions" => "Reactions".to_owned(),
        "sfx" => "SFX".to_owned(),
        _ => "Memes".to_owned(),
    }
}

fn osb_category_url(category: &str) -> &'static str {
    match category.trim().to_ascii_lowercase().as_str() {
        "trending" => "https://online-soundboard.com/top/today",
        "memes" => "https://online-soundboard.com/category/memes",
        "games" => "https://online-soundboard.com/category/games",
        "anime" => "https://online-soundboard.com/category/anime",
        "sfx" => "https://online-soundboard.com/category/sfx",
        "reactions" => "https://online-soundboard.com/category/other",
        _ => "https://online-soundboard.com/top/today",
    }
}

fn myinstants_url(query: &str, category: &str, page: u32) -> String {
    let p = page.max(1);
    let q = query.trim();
    if !q.is_empty() {
        let encoded = utf8_percent_encode(q, NON_ALPHANUMERIC).to_string();
        return format!("https://www.myinstants.com/en/search/?name={encoded}&page={p}");
    }
    match category.trim().to_ascii_lowercase().as_str() {
        "new" => format!("https://www.myinstants.com/en/recent/?page={p}"),
        "trending" => format!("https://www.myinstants.com/en/index/us/?page={p}"),
        "memes" => format!("https://www.myinstants.com/en/categories/memes/?page={p}"),
        "games" => format!("https://www.myinstants.com/en/categories/games/?page={p}"),
        "anime" => {
            format!("https://www.myinstants.com/en/categories/anime%20%26%20manga/?page={p}")
        }
        "reactions" => format!("https://www.myinstants.com/en/categories/reactions/?page={p}"),
        "sfx" => format!("https://www.myinstants.com/en/categories/sound%20effects/?page={p}"),
        _ => format!("https://www.myinstants.com/en/index/us/?page={p}"),
    }
}

fn myinstants_it_url(query: &str, page: u32) -> String {
    let p = page.max(1);
    let q = query.trim();
    if !q.is_empty() {
        let encoded = utf8_percent_encode(q, NON_ALPHANUMERIC).to_string();
        return format!("https://www.myinstants.com/it/search/?name={encoded}&page={p}");
    }
    format!("https://www.myinstants.com/it/index/it/?page={p}")
}

fn tuna_url(query: &str, category: &str, page: u32) -> String {
    let p = page.max(1);
    let q = query.trim();
    let search_term = if !q.is_empty() {
        Some(q)
    } else {
        match category.trim().to_ascii_lowercase().as_str() {
            "trending" => None,
            "italia" => Some("italia"),
            "memes" => Some("meme"),
            "games" => Some("game"),
            "anime" => Some("anime"),
            "reactions" => Some("reaction"),
            "sfx" => Some("sfx"),
            _ => None,
        }
    };
    let mut url =
        format!("https://tuna-api.voicemod.net/v1/sounds/search?size=24&page={p}&sort=trending");
    if !q.is_empty() {
        url = url.replace("&sort=trending", "");
    } else if category.eq_ignore_ascii_case("new") {
        url = url.replace("sort=trending", "sort=newest");
    }
    if let Some(term) = search_term {
        let encoded = utf8_percent_encode(term, NON_ALPHANUMERIC).to_string();
        url.push_str("&search=");
        url.push_str(&encoded);
    }
    url
}

fn soundbuttons_url(query: &str, category: &str, page: u32) -> Option<String> {
    if page.max(1) > 1 {
        return None;
    }
    let q = query.trim();
    if !q.is_empty() {
        let slug = q
            .to_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("-");
        let encoded = utf8_percent_encode(&slug, NON_ALPHANUMERIC).to_string();
        return Some(format!("{SOUNDBUTTONS_ORIGIN}/search/{encoded}"));
    }
    let path = match category.trim().to_ascii_lowercase().as_str() {
        "new" => "/new",
        "trending" => "/trends",
        "memes" => "/categories/memes",
        "games" => "/categories/games",
        "anime" => "/categories/anime",
        "reactions" => "/categories/reactions",
        "sfx" => "/categories/sound-effects",
        "italia" => return None,
        _ => "/trends",
    };
    Some(format!("{SOUNDBUTTONS_ORIGIN}{path}"))
}

/// Decodes common HTML entities (`&amp;`, `&#39;`, `&quot;`, `&lt;`, `&gt;`, `&apos;`, `&nbsp;`,
/// decimal `&#N;`, and hexadecimal `&#xH;`).
pub(crate) fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        let after_amp = &rest[amp_idx + 1..];
        let Some(semi_idx) = after_amp.find(';') else {
            out.push_str(&rest[amp_idx..]);
            return out;
        };
        if semi_idx > 12 {
            out.push('&');
            rest = after_amp;
            continue;
        }
        let entity = &after_amp[..semi_idx];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" | "#x27" | "#X27" => Some('\''),
            "nbsp" => Some(' '),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                u32::from_str_radix(&entity[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if entity.starts_with('#') => {
                entity[1..].parse::<u32>().ok().and_then(char::from_u32)
            }
            _ => None,
        };
        if let Some(ch) = decoded {
            out.push(ch);
            rest = &after_amp[semi_idx + 1..];
        } else {
            out.push('&');
            out.push_str(entity);
            out.push(';');
            rest = &after_amp[semi_idx + 1..];
        }
    }
    out.push_str(rest);
    out
}

/// Unescapes one layer of JSON/JS string escapes (such as Next.js RSC payloads containing `\"`,
/// `\\`, `\/`, `\n`, `\r`, `\t`, and `\uXXXX` sequences).
fn unescape_rsc_fragment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some('/') => out.push('/'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('b') => out.push('\u{0008}'),
            Some('f') => out.push('\u{000C}'),
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                if hex.len() == 4
                    && let Ok(code) = u16::from_str_radix(&hex, 16)
                {
                    if let Some(decoded) = char::from_u32(code as u32) {
                        out.push(decoded);
                    }
                } else {
                    out.push_str("\\u");
                    out.push_str(&hex);
                }
            }
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Extracts a balanced JSON object starting at `start` (which must point to `'{'`).
fn extract_balanced_json_object(text: &str, start: usize) -> Option<&str> {
    let slice = text.get(start..)?;
    if !slice.starts_with('{') {
        return None;
    }
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, ch) in slice.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&slice[..=offset]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Finds the byte index of the `'{'` enclosing `pos` by scanning backward with brace depth.
fn find_enclosing_json_object_start(text: &str, pos: usize) -> Option<usize> {
    let prefix = text.get(..pos)?;
    let mut depth = 0i32;
    for (idx, ch) in prefix.char_indices().rev() {
        match ch {
            '}' => depth += 1,
            '{' => {
                if depth == 0 {
                    return Some(idx);
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    None
}

/// Parses an ISO-8601 duration string like `"PT5S"`, `"PT1M30S"`, or `"PT0.8S"` into milliseconds.
pub(crate) fn parse_iso_duration_ms(raw: &str) -> Option<u32> {
    let s = raw.trim().to_ascii_uppercase();
    let rest = s.strip_prefix("PT")?;
    if rest.is_empty() {
        return None;
    }
    let mut num_buf = String::new();
    let mut total_secs = 0.0f64;
    let mut saw_unit = false;
    for ch in rest.chars() {
        if ch.is_ascii_digit() || ch == '.' {
            num_buf.push(ch);
            continue;
        }
        let val: f64 = num_buf.parse().ok()?;
        num_buf.clear();
        match ch {
            'H' => total_secs += val * 3600.0,
            'M' => total_secs += val * 60.0,
            'S' => total_secs += val,
            _ => return None,
        }
        saw_unit = true;
    }
    if !saw_unit || !num_buf.is_empty() || !total_secs.is_finite() || total_secs <= 0.0 {
        return None;
    }
    let ms = (total_secs * 1000.0).round();
    if ms <= 0.0 {
        None
    } else {
        Some(ms.min(u32::MAX as f64) as u32)
    }
}

/// Parses sound items embedded in an `online-soundboard.com` Next.js RSC HTML document.
pub(crate) fn parse_osb_items(html: &str, requested_category: &str) -> Vec<OnlineSoundItem> {
    let mut items = Vec::new();
    let mut seen = HashSet::new();

    // Next.js RSC payloads normally escape quotes inside `self.__next_f.push([1,"..."])`.
    let escaped_needle = r#"\"item\":{"#;
    let plain_needle = r#""item":{"#;
    let (needle, is_escaped) = if html.contains(escaped_needle) {
        (escaped_needle, true)
    } else {
        (plain_needle, false)
    };

    let mut search_from = 0usize;
    while let Some(rel) = html[search_from..].find(needle) {
        let marker_pos = search_from + rel;
        let obj_start = marker_pos + needle.len() - 1;
        search_from = obj_start.saturating_add(1);

        let obj_json = if is_escaped {
            let max_end = html.len().min(obj_start.saturating_add(8192));
            let mut safe_end = max_end;
            while safe_end > obj_start && !html.is_char_boundary(safe_end) {
                safe_end -= 1;
            }
            let unescaped = unescape_rsc_fragment(&html[obj_start..safe_end]);
            extract_balanced_json_object(&unescaped, 0).map(str::to_owned)
        } else {
            extract_balanced_json_object(html, obj_start).map(str::to_owned)
        };

        let Some(json_str) = obj_json else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&json_str) else {
            continue;
        };
        let Some(num_id) = value.get("id").and_then(|v| v.as_u64()) else {
            continue;
        };
        let item_id = format!("osb:{num_id}");
        if !seen.insert(item_id.clone()) {
            continue;
        }
        let Some(raw_title) = value.get("filename").and_then(|v| v.as_str()) else {
            continue;
        };
        let title = decode_html_entities(raw_title).trim().to_owned();
        if title.is_empty() {
            continue;
        }
        let category = canonicalize_category(
            value.get("category").and_then(|v| v.as_str()),
            requested_category,
        );
        let author = value
            .get("username")
            .and_then(|v| v.as_str())
            .map(|u| decode_html_entities(u).trim().to_owned())
            .filter(|u| !u.is_empty());
        let plays = value
            .get("ranked_tap_count")
            .or_else(|| value.get("tap_count"))
            .and_then(|v| v.as_u64());

        items.push(OnlineSoundItem {
            id: item_id.clone(),
            provider: OnlineProviderKind::OnlineSoundboard,
            title,
            category,
            author,
            accent_color: accent_for_seed(&item_id),
            audio_url: String::new(),
            signed_url_endpoint: Some(format!("{OSB_SIGNED_URL_PREFIX}{num_id}")),
            plays,
            duration_ms: None,
        });
    }

    items
}

/// Parses JSON search results from `tuna-api.voicemod.net/v1/sounds/search`.
pub(crate) fn parse_tuna_items(
    json_bytes: &[u8],
    active_category: &str,
    page: u32,
) -> Result<(Vec<OnlineSoundItem>, bool), String> {
    let root: serde_json::Value = serde_json::from_slice(json_bytes)
        .map_err(|e| format!("Invalid Voicemod Tuna JSON: {e}"))?;
    let last_page = root.get("lastPage").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    let has_more = last_page > page.max(1);

    let mut items = Vec::new();
    let mut seen = HashSet::new();
    let Some(arr) = root.get("items").and_then(|v| v.as_array()) else {
        return Ok((items, false));
    };

    for entry in arr {
        let Some(raw_id) = entry.get("id").and_then(|v| {
            v.as_str()
                .map(str::to_owned)
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        }) else {
            continue;
        };
        let raw_id = raw_id.trim();
        if raw_id.is_empty() {
            continue;
        }
        let item_id = format!("tuna:{raw_id}");
        if !seen.insert(item_id.clone()) {
            continue;
        }

        let Some(raw_title) = entry.get("title").and_then(|v| v.as_str()) else {
            continue;
        };
        let title = decode_html_entities(raw_title).trim().to_owned();
        if title.is_empty() {
            continue;
        }

        let raw_audio = entry
            .get("path")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                entry
                    .get("oggPath")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
            });
        let Some(audio_url_raw) = raw_audio else {
            continue;
        };
        let Ok(validated_url) = validate_safe_https_url(audio_url_raw) else {
            continue;
        };

        let raw_cat = entry.get("category").and_then(|v| v.as_str()).or_else(|| {
            entry
                .get("categories")
                .and_then(|v| v.as_array())
                .and_then(|cats| cats.first())
                .and_then(|c| c.get("name").or(Some(c)))
                .and_then(|v| v.as_str())
        });
        let category = canonicalize_category(raw_cat, active_category);

        let author = entry
            .get("owner")
            .and_then(|o| o.get("name"))
            .and_then(|v| v.as_str())
            .map(|n| decode_html_entities(n).trim().to_owned())
            .filter(|n| !n.is_empty());

        let duration_ms = entry
            .get("properties")
            .and_then(|p| p.get("duration"))
            .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f.round() as u64)))
            .filter(|&d| d > 0)
            .map(|d| d.min(u32::MAX as u64) as u32);

        let plays = entry
            .get("stats")
            .and_then(|s| s.get("playedCount"))
            .and_then(|v| v.as_u64());

        items.push(OnlineSoundItem {
            id: item_id.clone(),
            provider: OnlineProviderKind::VoicemodTuna,
            title,
            category,
            author,
            accent_color: accent_for_seed(&item_id),
            audio_url: validated_url.to_string(),
            signed_url_endpoint: None,
            plays,
            duration_ms,
        });
    }

    Ok((items, has_more))
}

/// Parses sound objects embedded in `soundbuttons.com` Next.js RSC HTML payloads.
pub(crate) fn parse_soundbuttons_items(html: &str, active_category: &str) -> Vec<OnlineSoundItem> {
    let mut items = Vec::new();
    let mut seen = HashSet::new();

    let escaped_needle = r#"\"sound_file\""#;
    let plain_needle = r#""sound_file""#;
    let (needle, is_escaped) = if html.contains(escaped_needle) {
        (escaped_needle, true)
    } else {
        (plain_needle, false)
    };

    let mut search_from = 0usize;
    while let Some(rel) = html[search_from..].find(needle) {
        let marker_pos = search_from + rel;
        search_from = marker_pos.saturating_add(needle.len());

        let obj_json = if is_escaped {
            let win_start_raw = marker_pos.saturating_sub(2048);
            let mut win_start = win_start_raw;
            while win_start < html.len() && !html.is_char_boundary(win_start) {
                win_start += 1;
            }
            let win_end_raw = html.len().min(marker_pos.saturating_add(4096));
            let mut win_end = win_end_raw;
            while win_end > win_start && !html.is_char_boundary(win_end) {
                win_end -= 1;
            }
            let rel_marker = marker_pos.saturating_sub(win_start);
            let unescaped_prefix = unescape_rsc_fragment(&html[win_start..marker_pos]);
            let unescaped_full = unescape_rsc_fragment(&html[win_start..win_end]);
            let target_pos = unescaped_prefix.len().min(unescaped_full.len());
            let _ = rel_marker;
            let Some(obj_start) = find_enclosing_json_object_start(&unescaped_full, target_pos)
            else {
                continue;
            };
            extract_balanced_json_object(&unescaped_full, obj_start).map(str::to_owned)
        } else {
            let Some(obj_start) = find_enclosing_json_object_start(html, marker_pos) else {
                continue;
            };
            extract_balanced_json_object(html, obj_start).map(str::to_owned)
        };

        let Some(json_str) = obj_json else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&json_str) else {
            continue;
        };

        let Some(raw_id) = value.get("id").and_then(|v| {
            v.as_u64()
                .map(|n| n.to_string())
                .or_else(|| v.as_str().map(str::to_owned))
        }) else {
            continue;
        };
        let raw_id = raw_id.trim();
        if raw_id.is_empty() {
            continue;
        }
        let item_id = format!("sb:{raw_id}");
        if !seen.insert(item_id.clone()) {
            continue;
        }

        let Some(raw_title) = value.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let title = decode_html_entities(raw_title).trim().to_owned();
        if title.is_empty() {
            continue;
        }

        let Some(raw_file) = value.get("sound_file").and_then(|v| v.as_str()) else {
            continue;
        };
        let trimmed_file = raw_file.trim();
        if trimmed_file.is_empty() {
            continue;
        }
        let candidate_url = if trimmed_file.starts_with("sounds/") {
            format!("https://api-v6.soundbuttons.com/media/{trimmed_file}")
        } else if trimmed_file.starts_with('/') {
            format!("{SOUNDBUTTONS_ORIGIN}{trimmed_file}")
        } else {
            trimmed_file.to_owned()
        };
        let Ok(validated_url) = validate_safe_https_url(&candidate_url) else {
            continue;
        };

        let category = canonicalize_category(
            value.get("category_name").and_then(|v| v.as_str()),
            active_category,
        );
        let plays = value.get("views").and_then(|v| v.as_u64());
        let duration_ms = value
            .get("duration")
            .and_then(|v| v.as_str())
            .and_then(parse_iso_duration_ms);

        items.push(OnlineSoundItem {
            id: item_id.clone(),
            provider: OnlineProviderKind::SoundButtons,
            title,
            category,
            author: None,
            accent_color: accent_for_seed(&item_id),
            audio_url: validated_url.to_string(),
            signed_url_endpoint: None,
            plays,
            duration_ms,
        });
    }

    items
}

/// Resolves a short-lived signed HTTPS audio URL from `online-soundboard.com/api/signed-url/{id}`.
pub fn resolve_osb_signed_url(endpoint: &str) -> Result<String, String> {
    let trimmed = endpoint.trim();
    let Some(id_part) = trimmed.strip_prefix(OSB_SIGNED_URL_PREFIX) else {
        return Err("Rejected unexpected signed URL endpoint.".to_owned());
    };
    if id_part.is_empty() || !id_part.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Rejected malformed signed URL sound ID.".to_owned());
    }
    let safe_endpoint = validate_safe_https_url(trimmed)?;

    let body = run_blocking(async move {
        let client = build_isolated_client()?;
        let response = client
            .post(safe_endpoint)
            .header(ORIGIN, OSB_ORIGIN)
            .header(REFERER, OSB_REFERER)
            .header(ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| format!("Failed to resolve signed audio URL: {e}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "Signed URL endpoint returned HTTP {}",
                response.status()
            ));
        }
        read_body_capped(response, MAX_SIGNED_URL_JSON_BYTES).await
    })?;

    let json: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|e| format!("Invalid JSON from signed URL endpoint: {e}"))?;
    let Some(signed_url) = json.get("url").and_then(|v| v.as_str()) else {
        return Err("Signed URL response is missing the 'url' field.".to_owned());
    };
    let validated = validate_safe_https_url(signed_url)?;
    Ok(validated.to_string())
}

fn myinstants_play_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"play\(\s*'(/media/sounds/[^']+\.mp3)'\s*,\s*'loader-([^']+)'\s*,\s*'([^']+)'\s*\)"#,
        )
        .expect("valid myinstants play regex")
    })
}

fn myinstants_link_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?s)<a\s+[^>]*?href="/[a-z]{2}/instant/([^"/]+)/?"[^>]*?class="[^"]*instant-link[^"]*"[^>]*>(.*?)</a>"#)
            .expect("valid myinstants link regex")
    })
}

fn myinstants_link_alt_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?s)<a\s+[^>]*?class="[^"]*instant-link[^"]*"[^>]*?href="/[a-z]{2}/instant/([^"/]+)/?"[^>]*>(.*?)</a>"#)
            .expect("valid myinstants alt link regex")
    })
}

fn myinstants_color_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"background-color\s*:\s*#([0-9a-fA-F]{6})"#)
            .expect("valid myinstants color regex")
    })
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

/// Parses sound cards from a `myinstants.com` listing or search HTML page for a specific
/// provider variant (`MyInstants` with `"mi"` prefix or `MyInstantsItaly` with `"mi-it"` prefix).
pub(crate) fn parse_myinstants_items_with_provider(
    html: &str,
    category: &str,
    provider: OnlineProviderKind,
    id_prefix: &str,
) -> Vec<OnlineSoundItem> {
    let play_re = myinstants_play_re();
    let link_re = myinstants_link_re();
    let link_alt_re = myinstants_link_alt_re();
    let color_re = myinstants_color_re();

    // Build slug -> decoded title map first so cards work regardless of exact DOM nesting.
    let mut titles_by_slug: HashMap<String, String> = HashMap::new();
    for caps in link_re
        .captures_iter(html)
        .chain(link_alt_re.captures_iter(html))
    {
        let slug = caps[1].trim().to_owned();
        if titles_by_slug.contains_key(&slug) {
            continue;
        }
        let cleaned = decode_html_entities(&strip_html_tags(&caps[2]))
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if !cleaned.is_empty() {
            titles_by_slug.insert(slug, cleaned);
        }
    }

    let canonical_cat = canonicalize_category(None, category);
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    let play_matches: Vec<_> = play_re.captures_iter(html).collect();

    for (idx, caps) in play_matches.iter().enumerate() {
        let rel_path = caps[1].trim();
        let slug = caps[3].trim();
        if slug.is_empty() {
            continue;
        }
        let item_id = format!("{id_prefix}:{slug}");
        if !seen.insert(item_id.clone()) {
            continue;
        }

        let audio_url = format!("https://www.myinstants.com{rel_path}");
        if validate_safe_https_url(&audio_url).is_err() {
            continue;
        }

        let m = caps.get(0).expect("full regex match exists");
        let win_start = if idx > 0 {
            let prev_end = play_matches[idx - 1].get(0).unwrap().end();
            m.start().saturating_sub(400).max(prev_end)
        } else {
            m.start().saturating_sub(400)
        };
        let win_end = if idx + 1 < play_matches.len() {
            let next_start = play_matches[idx + 1].get(0).unwrap().start();
            m.end().saturating_add(400).min(next_start)
        } else {
            m.end().saturating_add(400).min(html.len())
        };
        let mut safe_start = win_start;
        while safe_start < html.len() && !html.is_char_boundary(safe_start) {
            safe_start += 1;
        }
        let mut safe_end = win_end.min(html.len());
        while safe_end > safe_start && !html.is_char_boundary(safe_end) {
            safe_end -= 1;
        }
        let window = &html[safe_start..safe_end];

        let accent_color = color_re
            .captures(window)
            .and_then(|c| u32::from_str_radix(&c[1], 16).ok())
            .filter(|&c| c != 0)
            .unwrap_or_else(|| accent_for_seed(&item_id));

        let title = titles_by_slug
            .get(slug)
            .cloned()
            .unwrap_or_else(|| slug.replace('-', " "));

        items.push(OnlineSoundItem {
            id: item_id,
            provider,
            title,
            category: canonical_cat.clone(),
            author: None,
            accent_color,
            audio_url,
            signed_url_endpoint: None,
            plays: None,
            duration_ms: None,
        });
    }

    items
}

/// Parses sound cards from an English `myinstants.com` listing or search HTML page.
pub(crate) fn parse_myinstants_items(html: &str, category: &str) -> Vec<OnlineSoundItem> {
    parse_myinstants_items_with_provider(html, category, OnlineProviderKind::MyInstants, "mi")
}

/// Normalizes a sound title for cross-provider deduplication by lowercasing, keeping only
/// alphanumeric tokens, and stripping trailing boilerplate words.
pub(crate) fn normalize_title_for_dedup(title: &str) -> String {
    let mut tokens: Vec<String> = title
        .to_lowercase()
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();

    loop {
        if tokens.len() >= 2
            && tokens[tokens.len() - 2] == "sound"
            && tokens[tokens.len() - 1] == "effect"
        {
            tokens.truncate(tokens.len() - 2);
            continue;
        }
        let Some(last) = tokens.last().map(String::as_str) else {
            break;
        };
        if matches!(last, "sound" | "sfx" | "mp3" | "button") && tokens.len() > 1 {
            tokens.pop();
            continue;
        }
        break;
    }

    tokens.join(" ")
}

// HTML search pages can append unrelated discovery feeds after the results.
fn result_section<'a>(html: &'a str, query: &str, kind: OnlineProviderKind) -> &'a str {
    if query.is_empty() {
        return html;
    }
    use OnlineProviderKind::*;
    let (marker, stops): (&str, &[&str]) = match kind {
        MyInstants | MyInstantsItaly => (
            "instants result-page",
            &["<aside", "<footer", "<h2", "</main>"],
        ),
        Guys => (
            "id=\"sounds-tab-pane\"",
            &[
                "<h3 class=\"sound-section-title",
                "id=\"profiles-tab-pane\"",
                "<footer",
            ],
        ),
        Guy => (
            "SEARCH RESULT FOR:",
            &["<h2", "</main>", "<aside", "<footer"],
        ),
        SoundButtons => ("initialSounds", &["initialMeta", "</script>"]),
        _ => return "",
    };
    let Some((_, section)) = html.split_once(marker) else {
        return "";
    };
    let end = stops
        .iter()
        .filter_map(|s| section.find(s))
        .min()
        .unwrap_or(section.len());
    &section[..end]
}

fn relevance(title: &str, q: &str) -> u8 {
    if title == q {
        0
    } else if title.starts_with(q) {
        1
    } else if q
        .split_whitespace()
        .all(|word| title.split_whitespace().any(|t| t == word))
    {
        2
    } else if title.contains(q) {
        3
    } else {
        4
    }
}

pub(crate) fn rank_search(items: &mut Vec<OnlineSoundItem>, query: &str) {
    if query.trim().is_empty() {
        return;
    }
    let q = normalize_title_for_dedup(query);
    let q = if q.is_empty() {
        query.trim().to_lowercase()
    } else {
        q
    };
    items.retain(|i| {
        i.provider == OnlineProviderKind::VoicemodTuna
            || relevance(&normalize_title_for_dedup(&i.title), &q) < 4
    });
    items.sort_by_cached_key(|i| relevance(&normalize_title_for_dedup(&i.title), &q));
    let mut urls = HashSet::new();
    items.retain(|i| urls.insert(i.audio_url.clone()));
}

#[test]
fn soundboard_search_excludes_browse_and_sidebar() {
    use OnlineProviderKind::*;
    assert!(!candidate_providers("dune", "Trending", 1).contains(&OnlineSoundboard));
    assert_eq!(
        result_section(
            "SEARCH RESULT FOR:dune<h2>Categories</h2>noise",
            "dune",
            Guy
        ),
        "dune"
    );
    let fallback = r#"id="sounds-tab-pane">No sounds found<h3 class="sound-section-title">Popular</h3><img class="sound-btn" alt="iPhone Notification sound button" filename="iphone.mp3">"#;
    assert_eq!(parse_buttons(fallback, Guys, "Trending").len(), 1);
    assert!(parse_buttons(result_section(fallback, "dune", Guys), Guys, "Trending").is_empty());
    assert_eq!(relevance("iphone notification", "dune"), 4);
    assert!(relevance("dune", "dune") < relevance("dune intro", "dune"));
    assert!(relevance("dune intro", "dune") < relevance("the dune", "dune"));
}

/// Returns preferred provider interleaving order for the active query/category.
fn provider_priority_order(query: &str, category: &str) -> &'static [OnlineProviderKind] {
    use OnlineProviderKind::*;
    if query.is_empty() && category.eq_ignore_ascii_case("italia") {
        &[MyInstantsItaly, VoicemodTuna, MyInstants]
    } else {
        &[
            MyInstants,
            Guys,
            VoicemodTuna,
            SoundButtons,
            MyInstantsItaly,
            Guy,
            OnlineSoundboard,
        ]
    }
}

fn parse_buttons(html: &str, kind: OnlineProviderKind, category: &str) -> Vec<OnlineSoundItem> {
    let guys = kind == OnlineProviderKind::Guys;
    let re = if guys {
        r#"<img class="sound-btn"[^>]*?alt="([^"]+) sound button"[^>]*?filename="([^"]+\.mp3)""#
    } else {
        r#"data-source="(https://soundboardguy\.com/wp-content/uploads/[^"]+\.mp3)"\s+data-name="([^"]+)""#
    };
    Regex::new(re)
        .unwrap()
        .captures_iter(html)
        .filter_map(|m| {
            let (title, audio_url) = if guys {
                let dir = if m[2].starts_with("user-uploaded-sound-files/") {
                    ""
                } else {
                    "sound-files/"
                };
                (
                    decode_html_entities(&m[1]),
                    format!("https://media.soundboardguys.com/{dir}{}", &m[2]),
                )
            } else {
                (m[2].replace('-', " "), m[1].to_owned())
            };
            let id = format!("{}:{}", kind.label(), audio_url.rsplit('/').next()?);
            Some(OnlineSoundItem {
                accent_color: accent_for_seed(&id),
                id,
                provider: kind,
                title,
                category: category.to_owned(),
                audio_url: validate_safe_https_url(&audio_url).ok()?.to_string(),
                author: None,
                plays: None,
                duration_ms: None,
                signed_url_endpoint: None,
            })
        })
        .take(72)
        .collect()
}

/// Round-robin interleaves provider buckets in `order`, removing cross-provider duplicates
/// using [`normalize_title_for_dedup`].
pub(crate) fn interleave_and_dedup(
    mut buckets: HashMap<OnlineProviderKind, Vec<OnlineSoundItem>>,
    order: &[OnlineProviderKind],
) -> Vec<OnlineSoundItem> {
    let mut queues: Vec<VecDeque<OnlineSoundItem>> = order
        .iter()
        .filter_map(|kind| {
            let items = buckets.remove(kind)?;
            if items.is_empty() {
                None
            } else {
                Some(VecDeque::from(items))
            }
        })
        .collect();

    for (_, items) in buckets {
        if !items.is_empty() {
            queues.push(VecDeque::from(items));
        }
    }

    let mut result = Vec::new();
    let mut seen_titles = HashSet::new();
    let mut seen_ids = HashSet::new();

    loop {
        let mut progressed = false;
        for queue in &mut queues {
            while let Some(item) = queue.pop_front() {
                if !seen_ids.insert(item.id.clone()) {
                    continue;
                }
                let norm = normalize_title_for_dedup(&item.title);
                let dedup_key = if norm.is_empty() {
                    item.id.clone()
                } else {
                    norm
                };
                if seen_titles.insert(dedup_key) {
                    result.push(item);
                    progressed = true;
                    break;
                }
            }
        }
        if !progressed {
            break;
        }
    }

    result
}

struct ProviderFetchOutput {
    kind: OnlineProviderKind,
    items: Vec<OnlineSoundItem>,
    has_more: bool,
}

async fn fetch_html_provider(
    client: &reqwest::Client,
    url: String,
    kind: OnlineProviderKind,
) -> Result<String, (String, bool)> {
    let safe_url = validate_safe_https_url(&url).map_err(|e| (e, false))?;
    let response = client
        .get(safe_url)
        .header(
            ACCEPT,
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        )
        .send()
        .await
        .map_err(|e| (format!("{} request failed: {e}", kind.label()), false))?;
    let status = response.status();
    if !status.is_success() {
        let code = status.as_u16();
        let trip = code == 403 || code == 429 || code >= 500;
        return Err((format!("{} returned HTTP {status}", kind.label()), trip));
    }
    let bytes = read_body_capped(response, MAX_HTML_BYTES)
        .await
        .map_err(|e| (e, false))?;
    let html = String::from_utf8_lossy(&bytes).into_owned();
    if looks_like_antibot_html(&html) {
        return Err((
            format!("{} returned anti-bot challenge HTML", kind.label()),
            true,
        ));
    }
    Ok(html)
}

async fn fetch_one_provider(
    client: reqwest::Client,
    kind: OnlineProviderKind,
    query: String,
    category: String,
    page: u32,
) -> Result<ProviderFetchOutput, String> {
    let p = page.max(1);
    let fut = async {
        match kind {
            OnlineProviderKind::Guys | OnlineProviderKind::Guy => {
                let term = utf8_percent_encode(&query, NON_ALPHANUMERIC).to_string();
                let url = if kind == OnlineProviderKind::Guy {
                    format!("https://soundboardguy.com/?s={term}")
                        .trim_end_matches("?s=")
                        .to_owned()
                } else {
                    let path = if !term.is_empty() {
                        format!("search/{term}")
                    } else {
                        match category.to_ascii_lowercase().as_str() {
                            "new" => "sort/latest",
                            "memes" => "categories/meme",
                            "tiktok" => "categories/tiktok",
                            _ => "sort/trending",
                        }
                        .to_owned()
                    };
                    format!("https://soundboardguys.com/{path}")
                };
                let html = fetch_html_provider(&client, url, kind).await?;
                let html = result_section(&html, &query, kind);
                Ok(ProviderFetchOutput {
                    kind,
                    items: parse_buttons(&html, kind, &category),
                    has_more: false,
                })
            }
            OnlineProviderKind::MyInstants => {
                let url = myinstants_url(&query, &category, p);
                let html = fetch_html_provider(&client, url, kind).await?;
                let html = result_section(&html, &query, kind);
                let items = parse_myinstants_items(&html, &category);
                let next_marker = format!("page={}", p.saturating_add(1));
                let has_more = items.len() >= MYINSTANTS_PAGE_SIZE || html.contains(&next_marker);
                Ok::<ProviderFetchOutput, (String, bool)>(ProviderFetchOutput {
                    kind,
                    items,
                    has_more,
                })
            }
            OnlineProviderKind::MyInstantsItaly => {
                let url = if query.is_empty() && category.eq_ignore_ascii_case("new") {
                    format!("https://www.myinstants.com/it/recent/?page={p}")
                } else {
                    myinstants_it_url(&query, p)
                };
                let html = fetch_html_provider(&client, url, kind).await?;
                let html = result_section(&html, &query, kind);
                let items = parse_myinstants_items_with_provider(
                    &html,
                    if query.trim().is_empty() && !category.eq_ignore_ascii_case("new") {
                        "Italia"
                    } else {
                        &category
                    },
                    OnlineProviderKind::MyInstantsItaly,
                    "mi-it",
                );
                let next_marker = format!("page={}", p.saturating_add(1));
                let has_more = items.len() >= MYINSTANTS_PAGE_SIZE || html.contains(&next_marker);
                Ok(ProviderFetchOutput {
                    kind,
                    items,
                    has_more,
                })
            }
            OnlineProviderKind::VoicemodTuna => {
                let url = tuna_url(&query, &category, p);
                let safe_url = validate_safe_https_url(&url).map_err(|e| (e, false))?;
                let response = client
                    .get(safe_url)
                    .header(ACCEPT, "application/json")
                    .send()
                    .await
                    .map_err(|e| (format!("Voicemod Tuna request failed: {e}"), false))?;
                let status = response.status();
                if !status.is_success() {
                    let code = status.as_u16();
                    let trip = code == 403 || code == 429 || code >= 500;
                    return Err((format!("Voicemod Tuna returned HTTP {status}"), trip));
                }
                let bytes = read_body_capped(response, MAX_API_JSON_BYTES)
                    .await
                    .map_err(|e| (e, false))?;
                let (items, has_more) =
                    parse_tuna_items(&bytes, &category, p).map_err(|e| (e, false))?;
                Ok(ProviderFetchOutput {
                    kind,
                    items,
                    has_more,
                })
            }
            OnlineProviderKind::SoundButtons => {
                let Some(url) = soundbuttons_url(&query, &category, p) else {
                    return Ok(ProviderFetchOutput {
                        kind,
                        items: Vec::new(),
                        has_more: false,
                    });
                };
                let html = fetch_html_provider(&client, url, kind).await?;
                let items =
                    parse_soundbuttons_items(result_section(&html, &query, kind), &category);
                Ok(ProviderFetchOutput {
                    kind,
                    items,
                    has_more: false,
                })
            }
            OnlineProviderKind::OnlineSoundboard => {
                let url = osb_category_url(&category).to_owned();
                let html = fetch_html_provider(&client, url, kind).await?;
                let items = parse_osb_items(&html, &category);
                Ok(ProviderFetchOutput {
                    kind,
                    items,
                    has_more: false,
                })
            }
        }
    };

    match tokio::time::timeout(PROVIDER_TIMEOUT, fut).await {
        Ok(Ok(output)) => {
            record_provider_success(kind);
            Ok(output)
        }
        Ok(Err((err, immediate_cooldown))) => {
            record_provider_failure(kind, immediate_cooldown);
            Err(err)
        }
        Err(_) => {
            record_provider_failure(kind, false);
            Err(format!("{} timed out.", kind.label()))
        }
    }
}

fn candidate_providers(query: &str, category: &str, page: u32) -> Vec<OnlineProviderKind> {
    use OnlineProviderKind::*;
    let cat = category.to_ascii_lowercase();
    provider_priority_order(query, category)
        .iter()
        .copied()
        .filter(|kind| match kind {
            MyInstantsItaly => {
                !query.is_empty() || matches!(cat.as_str(), "new" | "italia" | "trending")
            }
            Guys => {
                page <= 1
                    && (!query.is_empty()
                        || matches!(cat.as_str(), "new" | "trending" | "memes" | "tiktok"))
            }
            Guy => page <= 1 && (!query.is_empty() || cat == "trending"),
            OnlineSoundboard => page <= 1 && query.is_empty() && cat != "new",
            SoundButtons => page <= 1,
            _ => true,
        })
        .collect()
}

/// Fetches, deduplicates, and interleaves online sounds concurrently across all healthy providers.
pub fn fetch_online_sounds(
    query: &str,
    category: &str,
    page: u32,
    mut cancel: tokio::sync::oneshot::Receiver<()>,
    mut publish: impl FnMut(Vec<OnlineSoundItem>),
) -> Result<OnlineSearchResult, String> {
    let p = page.max(1);
    let trimmed_query = query.trim().to_owned();
    let trimmed_category = category.trim().to_owned();

    let all_candidates = candidate_providers(&trimmed_query, &trimmed_category, p);
    let healthy: Vec<OnlineProviderKind> = all_candidates
        .iter()
        .copied()
        .filter(|&kind| !is_provider_in_cooldown(kind))
        .collect();
    let order = provider_priority_order(&trimmed_query, &trimmed_category);
    run_blocking(async move {
        let client = build_isolated_client()?;
        let mut pending: FuturesUnordered<_> = healthy
            .into_iter()
            .map(|kind| {
                fetch_one_provider(
                    client.clone(),
                    kind,
                    trimmed_query.clone(),
                    trimmed_category.clone(),
                    p,
                )
            })
            .collect();
        let mut buckets: HashMap<OnlineProviderKind, Vec<OnlineSoundItem>> = HashMap::new();
        let mut has_more = false;
        let mut any_succeeded = false;
        let mut last_error: Option<String> = None;

        loop {
            let outcome = tokio::select! {
                biased;
                _ = &mut cancel => return Err("Search cancelled".into()),
                next = pending.next() => match next {
                    Some(outcome) => outcome,
                    None => break,
                }
            };
            match outcome {
                Ok(mut output) => {
                    rank_search(&mut output.items, &trimmed_query);
                    any_succeeded = true;
                    if output.has_more {
                        has_more = true;
                    }
                    if !output.items.is_empty() {
                        buckets.insert(output.kind, output.items);
                        if !pending.is_empty() && p == 1 {
                            let mut partial = interleave_and_dedup(buckets.clone(), order);
                            rank_search(&mut partial, &trimmed_query);
                            publish(partial);
                        }
                    }
                }
                Err(err) => {
                    last_error = Some(err);
                }
            }
        }

        let mut items = interleave_and_dedup(buckets, order);
        rank_search(&mut items, &trimmed_query);

        if items.is_empty() && !any_succeeded {
            return Err(
                last_error.unwrap_or_else(|| "All online sound providers failed.".to_owned())
            );
        }

        Ok(OnlineSearchResult {
            items,
            page: p,
            has_more,
        })
    })
}

/// Downloads and magic-byte-validates the audio payload for an [`OnlineSoundItem`].
///
/// Enforces HTTPS-only URLs, blocks loopback/private hosts (including across redirects), and caps
/// the body at [`MAX_ONLINE_DOWNLOAD_BYTES`].
pub fn download_online_audio(item: &OnlineSoundItem) -> Result<(Vec<u8>, &'static str), String> {
    let target_url = if let Some(endpoint) = item.signed_url_endpoint.as_deref() {
        resolve_osb_signed_url(endpoint)?
    } else {
        item.audio_url.clone()
    };
    let safe_url = validate_safe_https_url(&target_url)?;

    let bytes = run_blocking(async move {
        let client = build_isolated_client()?;
        let response = client
            .get(safe_url)
            .header(ACCEPT, "audio/*,*/*;q=0.8")
            .send()
            .await
            .map_err(|e| format!("Failed to download online sound: {e}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "Audio download returned HTTP {}",
                response.status()
            ));
        }
        read_body_capped(response, MAX_ONLINE_DOWNLOAD_BYTES).await
    })?;

    if bytes.is_empty() {
        return Err("Downloaded audio file is empty.".to_owned());
    }
    let Some(ext) = validate_audio_magic(&bytes) else {
        return Err("Downloaded response is not a valid audio file.".to_owned());
    };
    Ok((bytes, ext))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "live provider integration"]
    fn live_provider_probe() {
        for category in ["New", "Trending", "bruh", "dune"] {
            let (query, cat) = if matches!(category, "bruh" | "dune") {
                (category, "Trending")
            } else {
                ("", category)
            };
            let (_cancel, rx) = tokio::sync::oneshot::channel();
            let result = fetch_online_sounds(query, cat, 1, rx, |_| {}).unwrap();
            if query == "dune" {
                println!(
                    "dune titles: {:?}",
                    result.items.iter().map(|i| &i.title).collect::<Vec<_>>()
                );
                assert!(
                    result
                        .items
                        .iter()
                        .all(|i| i.provider == OnlineProviderKind::VoicemodTuna
                            || i.title.to_lowercase().contains(query))
                );
                continue;
            }
            for kind in candidate_providers(query, cat, 1) {
                let items = result
                    .items
                    .iter()
                    .filter(|i| i.provider == kind)
                    .collect::<Vec<_>>();
                println!(
                    "{category} {kind:?}: {} items, first download {:?}",
                    items.len(),
                    items
                        .first()
                        .map(|item| download_online_audio(item).map(|(b, e)| (b.len(), e)))
                );
            }
            assert!(!result.items.is_empty());
        }
    }
    #[test]
    fn fresh_sources_and_breaker() {
        assert!(!looks_like_antibot_html(
            "<button>play</button><script src='/cdn-cgi/challenge-platform/'></script>"
        ));
        assert!(looks_like_antibot_html("<title>Just a moment...</title>"));
        use OnlineProviderKind::*;
        assert_eq!(
            candidate_providers("", "New", 1),
            vec![
                MyInstants,
                Guys,
                VoicemodTuna,
                SoundButtons,
                MyInstantsItaly
            ]
        );
        assert!(myinstants_url("", "New", 1).contains("/recent/"));
        assert!(tuna_url("", "New", 1).contains("sort=newest"));
        assert!(soundbuttons_url("", "New", 1).unwrap().ends_with("/new"));
        let items = parse_buttons(
            r#"<img class="sound-btn" alt="Bruh sound button" filename="bruh.mp3">"#,
            Guys,
            "New",
        );
        assert_eq!(
            items[0].audio_url,
            "https://media.soundboardguys.com/sound-files/bruh.mp3"
        );
        assert_eq!(parse_buttons(r#"data-source="https://soundboardguy.com/wp-content/uploads/1.mp3" data-name="bruh-sound""#,Guy,"Trending")[0].title,"bruh sound");
        record_provider_failure(Guys, false);
        assert!(is_provider_in_cooldown(Guys));
        record_provider_success(Guys);
        assert!(!is_provider_in_cooldown(Guys));
    }
    #[test]
    fn validate_safe_https_url_allows_public_https_and_blocks_unsafe_targets() {
        assert!(
            validate_safe_https_url("https://www.myinstants.com/media/sounds/vine.mp3").is_ok()
        );
        assert!(
            validate_safe_https_url("https://content-prod.online-soundboard.com/a.m4a?sig=1")
                .is_ok()
        );
        assert!(validate_safe_https_url("https://tuna-api.voicemod.net/v1/sounds/search").is_ok());

        assert!(
            validate_safe_https_url("http://www.myinstants.com/media/sounds/vine.mp3").is_err()
        );
        assert!(validate_safe_https_url("file:///C:/Windows/System32/cmd.exe").is_err());
        assert!(validate_safe_https_url("https://user:pass@example.com/a.mp3").is_err());
        assert!(validate_safe_https_url("https://localhost/a.mp3").is_err());
        assert!(validate_safe_https_url("https://sub.localhost/a.mp3").is_err());
        assert!(validate_safe_https_url("https://printer.local/a.mp3").is_err());
        assert!(validate_safe_https_url("https://127.0.0.1/a.mp3").is_err());
        assert!(validate_safe_https_url("https://10.0.0.5/a.mp3").is_err());
        assert!(validate_safe_https_url("https://172.16.0.1/a.mp3").is_err());
        assert!(validate_safe_https_url("https://192.168.1.10/a.mp3").is_err());
        assert!(validate_safe_https_url("https://169.254.169.254/latest/meta-data").is_err());
        assert!(validate_safe_https_url("https://100.64.0.1/a.mp3").is_err());
        assert!(validate_safe_https_url("https://[::1]/a.mp3").is_err());
        assert!(validate_safe_https_url("https://[fc00::1]/a.mp3").is_err());
        assert!(validate_safe_https_url("https://[fe80::1]/a.mp3").is_err());
        assert!(validate_safe_https_url("https://[::ffff:127.0.0.1]/a.mp3").is_err());
    }

    #[test]
    fn decode_html_entities_handles_named_decimal_and_hex() {
        assert_eq!(
            decode_html_entities("Tom &amp; Jerry&#39;s &quot;Boom&quot; &lt;1&gt;"),
            "Tom & Jerry's \"Boom\" <1>"
        );
        assert_eq!(decode_html_entities("caf&#233; &#x266A;"), "café ♪");
        assert_eq!(decode_html_entities("plain text"), "plain text");
        assert_eq!(decode_html_entities("dangling &amp"), "dangling &amp");
    }

    #[test]
    fn parse_osb_items_extracts_escaped_rsc_json_and_deduplicates() {
        let html = r#"<script>self.__next_f.push([1,"{\"item\":{\"id\":42,\"user_id\":9,\"location\":\"s3://x\",\"filename\":\"Vine Boom &amp; Bass\",\"category\":\"memes\",\"username\":\"memer\",\"ranked_tap_count\":1234}},{\"item\":{\"id\":42,\"filename\":\"Duplicate\",\"category\":\"memes\",\"username\":\"memer\",\"ranked_tap_count\":1}},{\"item\":{\"id\":7,\"filename\":\"Anime Wow\",\"category\":\"anime\",\"username\":\"weeb\",\"ranked_tap_count\":55}}"])</script>"#;

        let items = parse_osb_items(html, "Trending");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "osb:42");
        assert_eq!(items[0].provider, OnlineProviderKind::OnlineSoundboard);
        assert_eq!(items[0].title, "Vine Boom & Bass");
        assert_eq!(items[0].category, "Memes");
        assert_eq!(items[0].author.as_deref(), Some("memer"));
        assert_eq!(items[0].plays, Some(1234));
        assert_eq!(items[0].duration_ms, None);
        assert_eq!(
            items[0].signed_url_endpoint.as_deref(),
            Some("https://online-soundboard.com/api/signed-url/42")
        );
        assert_eq!(items[1].id, "osb:7");
        assert_eq!(items[1].title, "Anime Wow");
        assert_eq!(items[1].category, "Anime");
    }

    #[test]
    fn parse_myinstants_items_extracts_cards_colors_and_entities() {
        let html = r#"
        <div class="instant">
            <div class="circle small-button-background" style="background-color:#FF4500;"></div>
            <button class="small-button" onclick="play('/media/sounds/vine-boom.mp3', 'loader-123', 'vine-boom-123')" title="Play"></button>
            <a href="/en/instant/vine-boom-123/" class="instant-link link-secondary">Vine &amp; Boom&#39;s</a>
        </div>
        <div class="instant">
            <button class="small-button" onclick="play('/media/sounds/bruh.mp3', 'loader-456', 'bruh-456')"></button>
            <a class="instant-link" href="/en/instant/bruh-456/">Bruh</a>
        </div>
        "#;

        let items = parse_myinstants_items(html, "Memes");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "mi:vine-boom-123");
        assert_eq!(items[0].provider, OnlineProviderKind::MyInstants);
        assert_eq!(items[0].title, "Vine & Boom's");
        assert_eq!(items[0].accent_color, 0xFF4500);
        assert_eq!(
            items[0].audio_url,
            "https://www.myinstants.com/media/sounds/vine-boom.mp3"
        );
        assert_eq!(items[0].signed_url_endpoint, None);
        assert_eq!(items[0].duration_ms, None);
        assert_eq!(items[1].id, "mi:bruh-456");
        assert_eq!(items[1].title, "Bruh");
        assert_eq!(
            items[1].audio_url,
            "https://www.myinstants.com/media/sounds/bruh.mp3"
        );
    }

    #[test]
    fn parse_myinstants_it_items_matches_it_instant_links() {
        let html = r#"
        <div class="instant">
            <button class="small-button" onclick="play('/media/sounds/mamma-mia.mp3', 'loader-11', 'mamma-mia-11')"></button>
            <a href="/it/instant/mamma-mia-11/" class="instant-link link-secondary">Mamma Mia!</a>
        </div>
        <div class="instant">
            <button class="small-button" onclick="play('/media/sounds/porco-zio.mp3', 'loader-22', 'porco-zio-22')"></button>
            <a class="instant-link" href="/it/instant/porco-zio-22/">Ma Dai</a>
        </div>
        "#;

        let items = parse_myinstants_items_with_provider(
            html,
            "Italia",
            OnlineProviderKind::MyInstantsItaly,
            "mi-it",
        );
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "mi-it:mamma-mia-11");
        assert_eq!(items[0].provider, OnlineProviderKind::MyInstantsItaly);
        assert_eq!(items[0].title, "Mamma Mia!");
        assert_eq!(items[0].category, "Italia");
        assert_eq!(items[1].id, "mi-it:porco-zio-22");
        assert_eq!(items[1].title, "Ma Dai");
    }

    #[test]
    fn parse_tuna_items_extracts_metadata_duration_and_pagination() {
        let json = r#"{
            "lastPage": 3,
            "items": [
                {
                    "id": "abc-123",
                    "title": "Metal Pipe &amp; Drop",
                    "category": "memes",
                    "owner": { "name": "PipeMaster" },
                    "path": "https://tuna.voicemod.net/sounds/pipe.mp3",
                    "oggPath": "https://tuna.voicemod.net/sounds/pipe.ogg",
                    "properties": { "duration": 2450 },
                    "stats": { "playedCount": 98765 }
                },
                {
                    "id": "bad-url",
                    "title": "Unsafe",
                    "path": "http://insecure.example.com/a.mp3"
                },
                {
                    "id": "ogg-fallback",
                    "title": "Only OGG",
                    "path": "",
                    "oggPath": "https://tuna.voicemod.net/sounds/only.ogg",
                    "properties": { "duration": 0 }
                }
            ]
        }"#;

        let (items, has_more) = parse_tuna_items(json.as_bytes(), "Search", 1).unwrap();
        assert!(has_more);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "tuna:abc-123");
        assert_eq!(items[0].provider, OnlineProviderKind::VoicemodTuna);
        assert_eq!(items[0].title, "Metal Pipe & Drop");
        assert_eq!(items[0].category, "Memes");
        assert_eq!(items[0].author.as_deref(), Some("PipeMaster"));
        assert_eq!(
            items[0].audio_url,
            "https://tuna.voicemod.net/sounds/pipe.mp3"
        );
        assert_eq!(items[0].duration_ms, Some(2450));
        assert_eq!(items[0].plays, Some(98765));

        assert_eq!(items[1].id, "tuna:ogg-fallback");
        assert_eq!(items[1].category, "Memes"); // never "Search"
        assert_eq!(
            items[1].audio_url,
            "https://tuna.voicemod.net/sounds/only.ogg"
        );
        assert_eq!(items[1].duration_ms, None);

        let (_, has_more_last) = parse_tuna_items(json.as_bytes(), "Trending", 3).unwrap();
        assert!(!has_more_last);
    }

    #[test]
    fn parse_soundbuttons_items_extracts_escaped_rsc_and_iso_duration() {
        assert_eq!(parse_iso_duration_ms("PT5S"), Some(5000));
        assert_eq!(parse_iso_duration_ms("PT1M30S"), Some(90_000));
        assert_eq!(parse_iso_duration_ms("PT0.8S"), Some(800));
        assert_eq!(parse_iso_duration_ms("PT0S"), None);
        assert_eq!(parse_iso_duration_ms("invalid"), None);

        let html = r#"<script>self.__next_f.push([1,"{\"id\":77,\"name\":\"Airhorn Classic\",\"sound_file\":\"https://cdn.soundbuttons.com/airhorn.mp3\",\"views\":4200,\"category_name\":\"Sound Effects\",\"duration\":\"PT5S\"},{\"id\":88,\"name\":\"Victory Fanfare\",\"sound_file\":\"/media/victory.mp3\",\"views\":100,\"category_name\":\"Games\",\"duration\":\"PT1M2S\"}"])</script>"#;

        let items = parse_soundbuttons_items(html, "Trending");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "sb:77");
        assert_eq!(items[0].provider, OnlineProviderKind::SoundButtons);
        assert_eq!(items[0].title, "Airhorn Classic");
        assert_eq!(items[0].category, "SFX");
        assert_eq!(items[0].plays, Some(4200));
        assert_eq!(items[0].duration_ms, Some(5000));
        assert_eq!(
            items[0].audio_url,
            "https://cdn.soundbuttons.com/airhorn.mp3"
        );

        assert_eq!(items[1].id, "sb:88");
        assert_eq!(items[1].category, "Games");
        assert_eq!(items[1].duration_ms, Some(62_000));
        assert_eq!(
            items[1].audio_url,
            "https://soundbuttons.com/media/victory.mp3"
        );
    }

    #[test]
    fn normalize_title_and_round_robin_interleave_deduplicate_across_providers() {
        assert_eq!(
            normalize_title_for_dedup("Vine Boom Sound Effect"),
            "vine boom"
        );
        assert_eq!(
            normalize_title_for_dedup("Vine Boom! MP3 button"),
            "vine boom"
        );
        assert_eq!(normalize_title_for_dedup("Bruh SFX"), "bruh");

        let mk = |id: &str, provider: OnlineProviderKind, title: &str| OnlineSoundItem {
            id: id.to_owned(),
            provider,
            title: title.to_owned(),
            category: "Memes".to_owned(),
            author: None,
            accent_color: 0x5865F2,
            audio_url: "https://example.com/a.mp3".to_owned(),
            signed_url_endpoint: None,
            plays: None,
            duration_ms: None,
        };

        let mut buckets = HashMap::new();
        buckets.insert(
            OnlineProviderKind::MyInstants,
            vec![
                mk(
                    "mi:1",
                    OnlineProviderKind::MyInstants,
                    "Vine Boom Sound Effect",
                ),
                mk("mi:2", OnlineProviderKind::MyInstants, "Bruh"),
            ],
        );
        buckets.insert(
            OnlineProviderKind::VoicemodTuna,
            vec![
                mk("tuna:1", OnlineProviderKind::VoicemodTuna, "Vine Boom MP3"),
                mk("tuna:2", OnlineProviderKind::VoicemodTuna, "Metal Pipe"),
            ],
        );
        buckets.insert(
            OnlineProviderKind::SoundButtons,
            vec![mk("sb:1", OnlineProviderKind::SoundButtons, "Airhorn")],
        );

        let order = &[
            OnlineProviderKind::MyInstants,
            OnlineProviderKind::VoicemodTuna,
            OnlineProviderKind::SoundButtons,
        ];
        let interleaved = interleave_and_dedup(buckets, order);
        let ids: Vec<&str> = interleaved.iter().map(|i| i.id.as_str()).collect();
        // Round 1: mi:1 (Vine Boom), tuna:2 (Metal Pipe, since tuna:1 is dup of Vine Boom), sb:1 (Airhorn)
        // Round 2: mi:2 (Bruh)
        assert_eq!(ids, vec!["mi:1", "tuna:2", "sb:1", "mi:2"]);
    }

    #[test]
    fn online_clip_cache_evicts_lru_and_rejects_oversized_entries() {
        let mut cache = OnlineClipCache::new(10);
        cache.insert("a".to_owned(), vec![1; 4], "mp3");
        cache.insert("b".to_owned(), vec![2; 4], "m4a");
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.bytes_used(), 8);

        assert_eq!(cache.get("a"), Some((vec![1; 4], "mp3")));
        cache.insert("c".to_owned(), vec![3; 5], "mp3");
        assert_eq!(cache.len(), 2);
        assert!(cache.get("b").is_none());
        assert!(cache.get("a").is_some());
        assert!(cache.get("c").is_some());
        assert_eq!(cache.bytes_used(), 9);

        cache.insert("huge".to_owned(), vec![9; 11], "wav");
        assert!(cache.get("huge").is_none());
        assert_eq!(cache.len(), 2);

        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.bytes_used(), 0);
    }
}
