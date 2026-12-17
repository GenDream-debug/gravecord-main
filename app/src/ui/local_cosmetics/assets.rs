//! Isolated image loader. No API client, cookie jar, referrer, or shared request headers.
use reqwest::Url;
use std::{
    io::{Cursor, Read},
    path::Path,
    time::Duration,
};
pub(in crate::ui) const LIMIT: usize = 8 * 1024 * 1024;

pub(in crate::ui) fn file_url(path: &Path) -> Option<String> {
    Url::from_file_path(path)
        .ok()
        .filter(|u| u.host_str().is_none())
        .map(Into::into)
}
fn parse(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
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
pub(in crate::ui) fn animated(bytes: &[u8]) -> bool {
    crate::ui::gif_tiles::animated(bytes)
}
pub(in crate::ui) fn validate(bytes: &[u8]) -> bool {
    if bytes.len() > LIMIT
        || !matches!(
            image::guess_format(bytes),
            Ok(image::ImageFormat::Png
                | image::ImageFormat::Jpeg
                | image::ImageFormat::WebP
                | image::ImageFormat::Gif)
        )
    {
        return false;
    }
    image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_dimensions().ok())
        .is_some_and(|(x, y)| {
            x > 0 && y > 0 && x <= 8192 && y <= 8192 && u64::from(x) * u64::from(y) <= 16_777_216
        })
}

async fn download(url: Url) -> Option<Vec<u8>> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .ok()?;
    let mut res = client.get(url).send().await.ok()?;
    if !res.status().is_success() || res.content_length().is_some_and(|n| n > LIMIT as u64) {
        return None;
    }
    let mut out = Vec::new();
    while let Some(chunk) = res.chunk().await.ok()? {
        if out.len() + chunk.len() > LIMIT {
            return None;
        }
        out.extend_from_slice(&chunk);
    }
    Some(out)
}
pub(in crate::ui) fn read(raw: &str) -> Option<Vec<u8>> {
    let url = parse(raw)?;
    let bytes = if url.scheme() == "file" {
        let path = url.to_file_path().ok()?;
        if !path.is_file() {
            return None;
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        bytes
    } else {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?
            .block_on(download(url))?
    };
    validate(&bytes).then_some(bytes)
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
}
