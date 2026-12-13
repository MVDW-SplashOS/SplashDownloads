//! Files Downloads fetches itself (an address added with the + button):
//! plain HTTP(S) in a thread of its own. The main loop reads a
//! [`Transfer`]'s counters; nothing here touches GTK.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What the server says about an address, before downloading it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    /// after redirects
    pub url: String,
    pub name: String,
    pub mime: String,
    /// -1: not known
    pub size: i64,
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(60))
        .user_agent(concat!("SplashOS-Downloads/", env!("CARGO_PKG_VERSION")))
        .build()
}

fn get(url: &str) -> Result<ureq::Response, String> {
    match agent().get(url).call() {
        Ok(r) => Ok(r),
        Err(ureq::Error::Status(code, r)) => {
            Err(format!("The server answered {code} {}", r.status_text()))
        }
        Err(ureq::Error::Transport(t)) => Err(t
            .message()
            .map_or_else(|| t.kind().to_string(), str::to_string)),
    }
}

/// Ask the server what `url` is (a GET whose body is not read: many
/// servers answer HEAD badly).
pub fn probe(url: &str) -> Result<Head, String> {
    let r = get(url)?;
    Ok(head_of(&r))
}

fn head_of(r: &ureq::Response) -> Head {
    let url = r.get_url().to_string();
    let disposition = r.header("content-disposition").and_then(disposition_name);
    Head {
        name: disposition.unwrap_or_else(|| name_from_url(&url)),
        mime: r.content_type().to_ascii_lowercase(),
        size: r
            .header("content-length")
            .and_then(|l| l.trim().parse().ok())
            .unwrap_or(-1),
        url,
    }
}

/// The file name a `Content-Disposition` header gives, made safe.
pub fn disposition_name(header: &str) -> Option<String> {
    let mut plain = None;
    for part in header.split(';').map(str::trim) {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        match key.trim().to_ascii_lowercase().as_str() {
            // RFC 5987: filename*=UTF-8''na%20me.pdf, preferred
            "filename*" => {
                let encoded = value.trim().splitn(3, '\'').nth(2)?;
                return safe_name(&percent_decode(encoded));
            }
            "filename" => plain = safe_name(value.trim().trim_matches('"')),
            _ => {}
        }
    }
    plain
}

/// The last part of a URL's path, decoded and made safe.
pub fn name_from_url(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or("");
    let rest = path.split_once("://").map_or(path, |(_, r)| r);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let last = path.rsplit('/').next().unwrap_or("");
    safe_name(&percent_decode(last)).unwrap_or_else(|| {
        let host = host.rsplit('@').next().unwrap_or(host);
        format!("{} download", host.split(':').next().unwrap_or("download"))
    })
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(n) = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                out.push(n);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// No folders, no hidden files, nothing empty.
fn safe_name(name: &str) -> Option<String> {
    let name: String = name
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | '\0') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = name.trim().trim_start_matches('.').trim();
    (!name.is_empty()).then(|| name.chars().take(200).collect())
}

/// One download in progress, shared with its thread.
#[derive(Default)]
pub struct Transfer {
    pub received: AtomicI64,
    /// -1: not known
    pub total: AtomicI64,
    pub cancel: AtomicBool,
    /// set once, when it ends: the file, or what went wrong
    pub result: Mutex<Option<Result<PathBuf, String>>>,
}

impl Transfer {
    pub fn new() -> Arc<Transfer> {
        let t = Transfer::default();
        t.total.store(-1, Ordering::Relaxed);
        Arc::new(t)
    }

    pub fn take_result(&self) -> Option<Result<PathBuf, String>> {
        self.result.lock().ok()?.take()
    }
}

/// Where a download is written until it is complete.
pub fn part_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

/// Download `url` to `path` in a thread; `t` tells how far it is.
pub fn start(url: &str, path: &Path, t: Arc<Transfer>) {
    let (url, path) = (url.to_string(), path.to_path_buf());
    std::thread::spawn(move || {
        let r = download(&url, &path, &t);
        if r.is_err() || t.cancel.load(Ordering::Relaxed) {
            let _ = std::fs::remove_file(part_path(&path));
        }
        if let Ok(mut slot) = t.result.lock() {
            *slot = Some(r.map(|_| path));
        }
    });
}

fn download(url: &str, path: &Path, t: &Transfer) -> Result<(), String> {
    let r = get(url)?;
    let head = head_of(&r);
    t.total.store(head.size, Ordering::Relaxed);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let part = part_path(path);
    let mut out = std::fs::File::create(&part)
        .map_err(|e| format!("Cannot write {}: {e}", part.display()))?;
    let mut body = r.into_reader();
    let mut buf = vec![0u8; 64 * 1024];
    let mut got: i64 = 0;
    loop {
        if t.cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        let n = body
            .read(&mut buf)
            .map_err(|e| format!("The connection broke: {e}"))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])
            .map_err(|e| format!("Cannot write {}: {e}", part.display()))?;
        got += n as i64;
        t.received.store(got, Ordering::Relaxed);
    }
    out.flush().map_err(|e| e.to_string())?;
    if head.size > 0 && got < head.size {
        return Err(format!("The server sent {got} of {} bytes", head.size));
    }
    std::fs::rename(&part, path).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;
    use std::net::TcpListener;

    #[test]
    fn names() {
        assert_eq!(
            disposition_name("attachment; filename=\"report 2026.pdf\"").as_deref(),
            Some("report 2026.pdf")
        );
        assert_eq!(
            disposition_name("attachment; filename=a.txt; filename*=UTF-8''%C3%A9t%C3%A9.txt")
                .as_deref(),
            Some("été.txt")
        );
        assert_eq!(
            disposition_name("attachment; filename=\"../../etc/passwd\"").as_deref(),
            Some("_.._etc_passwd")
        );
        assert_eq!(disposition_name("inline"), None);
        assert_eq!(
            name_from_url("https://example.com/files/My%20Song.mp3?x=1"),
            "My Song.mp3"
        );
        assert_eq!(
            name_from_url("https://example.com/"),
            "example.com download"
        );
        assert_eq!(
            name_from_url("https://user@example.com:8080"),
            "example.com download"
        );
        assert_eq!(part_path(Path::new("/d/a.zip")), Path::new("/d/a.zip.part"));
    }

    /// A one-request server: the headers, then `body`.
    fn serve(headers: &'static str, body: Vec<u8>) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut s, _)) = l.accept() else { return };
                let mut r = std::io::BufReader::new(s.try_clone().unwrap());
                let mut line = String::new();
                while r.read_line(&mut line).is_ok_and(|n| n > 2) {
                    line.clear();
                }
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(&body);
            }
        });
        format!("http://{addr}/get/thing")
    }

    #[test]
    fn probe_and_download() {
        let body: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let url = serve("Content-Type: application/zip\r\nContent-Disposition: attachment; filename=\"big.zip\"\r\n", body.clone());
        let head = probe(&url).unwrap();
        assert_eq!(
            (head.name.as_str(), head.mime.as_str(), head.size),
            ("big.zip", "application/zip", 200_000)
        );

        let dir = std::env::temp_dir().join(format!("splash-http-{}", std::process::id()));
        let path = dir.join("big.zip");
        let t = Transfer::new();
        start(&url, &path, t.clone());
        let end = std::time::Instant::now() + Duration::from_secs(10);
        let r = loop {
            if let Some(r) = t.take_result() {
                break r;
            }
            assert!(std::time::Instant::now() < end);
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(r.unwrap(), path);
        assert_eq!(std::fs::read(&path).unwrap(), body);
        assert_eq!(t.received.load(Ordering::Relaxed), 200_000);
        assert!(!part_path(&path).exists());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(probe("http://127.0.0.1:1/").is_err());
    }
}
