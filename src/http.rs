//! Files Downloads fetches itself (an address added with the + button):
//! plain HTTP(S) in a thread of its own. The main loop reads a
//! [`Transfer`]'s counters; nothing here touches GTK.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What the server says about an address, before downloading it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Head {
    /// after redirects
    pub url: String,
    pub name: String,
    pub mime: String,
    /// -1: not known
    pub size: i64,
    /// it answers range requests: the file can be fetched in pieces
    pub ranges: bool,
    /// other addresses of the same file (Metalink/HTTP `rel=duplicate`, or
    /// from a Metalink file), best first
    pub mirrors: Vec<String>,
    /// lowercase hex, from a `Digest` header or a Metalink file
    pub sha256: Option<String>,
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(60))
        .user_agent(concat!("SplashOS-Downloads/", env!("CARGO_PKG_VERSION")))
        .build()
}

pub(crate) fn get(url: &str) -> Result<ureq::Response, String> {
    call(agent().get(url))
}

fn call(req: ureq::Request) -> Result<ureq::Response, String> {
    match req.call() {
        Ok(r) => Ok(r),
        Err(ureq::Error::Status(code, r)) => {
            Err(format!("The server answered {code} {}", r.status_text()))
        }
        Err(ureq::Error::Transport(t)) => Err(t
            .message()
            .map_or_else(|| t.kind().to_string(), str::to_string)),
    }
}

/// Ask the server what `url` is: a GET for `bytes=0-` whose body is not
/// read (many servers answer HEAD badly). A 206 says it can be fetched in
/// pieces. Redirects are followed here, so the mirror headers of each step
/// are seen (MirrorBrain and mirrorbits send them on the redirect).
pub fn probe(url: &str) -> Result<Head, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(60))
        .redirects(0)
        .user_agent(concat!("SplashOS-Downloads/", env!("CARGO_PKG_VERSION")))
        .build();
    let mut url = url.to_string();
    let mut links: Vec<Link> = Vec::new();
    let mut sha256 = None;
    for _ in 0..10 {
        let r = call(
            agent
                .get(&url)
                .set("Range", "bytes=0-")
                .set("Want-Digest", "SHA-256"),
        )?;
        for h in r.all("link") {
            links.extend(parse_links(h, &url));
        }
        sha256 = sha256.or_else(|| r.header("digest").and_then(digest_sha256));
        if (300..400).contains(&r.status()) {
            let to = r
                .header("location")
                .ok_or("A redirect without a place to go")?;
            url = url::Url::parse(&url)
                .and_then(|b| b.join(to))
                .map_err(|e| e.to_string())?
                .to_string();
            continue;
        }
        let mut head = head_of(&r);
        head.sha256 = sha256;
        let me = head.url.clone();
        head.mirrors = links
            .iter()
            .filter(|l| l.rel == "duplicate" && l.url != me)
            .map(|l| l.url.clone())
            .collect();
        head.mirrors.dedup();
        // a Metalink describing the file: its mirrors and checksum
        if let Some(meta) = links
            .iter()
            .find(|l| l.rel == "describedby" && l.kind.contains("metalink"))
        {
            if let Ok(files) = fetch_metalink(&meta.url) {
                if let Some(f) = files
                    .into_iter()
                    .find(|f| f.size < 0 || f.size == head.size)
                {
                    head.sha256 = head.sha256.or(f.sha256);
                    for u in f.urls {
                        if u != me && !head.mirrors.contains(&u) {
                            head.mirrors.push(u);
                        }
                    }
                }
            }
        }
        return Ok(head);
    }
    Err("Too many redirects".into())
}

/// A Metalink file's contents (at most 4 MB).
pub fn fetch_metalink(url: &str) -> Result<Vec<crate::metalink::MetaFile>, String> {
    let r = get(url)?;
    let mut body = String::new();
    r.into_reader()
        .take(4 << 20)
        .read_to_string(&mut body)
        .map_err(|e| e.to_string())?;
    crate::metalink::parse(&body)
}

fn head_of(r: &ureq::Response) -> Head {
    let url = r.get_url().to_string();
    let disposition = r.header("content-disposition").and_then(disposition_name);
    let ranges = r.status() == 206;
    let size = if ranges {
        // Content-Range: bytes 0-999/1000
        r.header("content-range")
            .and_then(|c| c.rsplit_once('/'))
            .and_then(|(_, t)| t.trim().parse().ok())
    } else {
        r.header("content-length")
            .and_then(|l| l.trim().parse().ok())
    };
    Head {
        name: disposition.unwrap_or_else(|| name_from_url(&url)),
        mime: r.content_type().to_ascii_lowercase(),
        size: size.unwrap_or(-1),
        ranges: ranges && size.is_some(),
        url,
        ..Default::default()
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Link {
    url: String,
    rel: String,
    kind: String,
}

/// `Link: <https://m1/x.iso>; rel=duplicate; pri=1, <x.meta4>; rel=describedby; type="application/metalink4+xml"`
fn parse_links(header: &str, base: &str) -> Vec<Link> {
    let mut out = Vec::new();
    let mut rest = header;
    while let Some(start) = rest.find('<') {
        let Some(end) = rest[start..].find('>') else {
            break;
        };
        let target = &rest[start + 1..start + end];
        rest = &rest[start + end + 1..];
        let params_end = rest
            .find('<')
            .map_or(rest.len(), |n| rest[..n].rfind(',').unwrap_or(n));
        let (mut rel, mut kind) = (String::new(), String::new());
        for p in rest[..params_end].split(';') {
            if let Some((k, v)) = p.split_once('=') {
                let v = v.trim().trim_matches('"').to_ascii_lowercase();
                match k.trim().to_ascii_lowercase().as_str() {
                    "rel" => rel = v,
                    "type" => kind = v,
                    _ => {}
                }
            }
        }
        if let Ok(u) = url::Url::parse(base).and_then(|b| b.join(target)) {
            if matches!(u.scheme(), "http" | "https") {
                out.push(Link {
                    url: u.to_string(),
                    rel,
                    kind,
                });
            }
        }
        rest = &rest[params_end..];
    }
    out
}

/// `Digest: SHA-256=<base64>` (RFC 3230) as lowercase hex.
fn digest_sha256(header: &str) -> Option<String> {
    header.split(',').find_map(|part| {
        let (alg, value) = part.trim().split_once('=')?;
        if !alg.eq_ignore_ascii_case("sha-256") {
            return None;
        }
        let bytes = base64_decode(value.trim())?;
        (bytes.len() == 32).then(|| bytes.iter().map(|b| format!("{b:02x}")).collect())
    })
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.trim_end_matches('=').bytes() {
        acc = (acc << 6) | val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// The parts of a header between the `;`, without the quotes: a quoted value
/// may have a `;` in it, and `\"` is a quote.
fn parameters(header: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut quoted = false;
    let mut chars = header.chars().peekable();
    while let Some(c) = chars.next() {
        let part = parts.last_mut().expect("never empty");
        match c {
            '"' if quoted => quoted = false,
            '"' if part.trim_end().ends_with('=') => quoted = true,
            '\\' if quoted && matches!(chars.peek(), Some('"' | '\\')) => part.extend(chars.next()),
            ';' if !quoted => parts.push(String::new()),
            c => part.push(c),
        }
    }
    parts
}

/// The file name a `Content-Disposition` header gives, made safe.
pub fn disposition_name(header: &str) -> Option<String> {
    let mut plain = None;
    for part in parameters(header) {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        match key.trim().to_ascii_lowercase().as_str() {
            // RFC 5987: filename*=UTF-8''na%20me.pdf, preferred
            "filename*" => {
                let encoded = value.trim().splitn(3, '\'').nth(2);
                if let Some(n) = encoded.and_then(|e| safe_name(&percent_decode(e))) {
                    return Some(n);
                }
            }
            "filename" => plain = safe_name(value.trim()),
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

pub fn percent_decode(s: &str) -> String {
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
pub fn safe_name(name: &str) -> Option<String> {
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
    (!name.is_empty()).then(|| shorten(name))
}

/// Disks take 255 bytes, not characters: with room for " (2)" and ".part".
/// The extension stays.
fn shorten(name: &str) -> String {
    const LONGEST: usize = 240;
    if name.len() <= LONGEST {
        return name.into();
    }
    let dot = name.rfind('.').filter(|i| name.len() - i <= 16);
    let dot = dot.map_or(name.len(), |i| name[..i].strip_suffix(".tar").map_or(i, str::len));
    let (stem, ext) = name.split_at(dot);
    let mut cut = LONGEST - ext.len();
    while !stem.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}{ext}", stem[..cut].trim_end())
}

/// One download in progress, shared with its thread.
#[derive(Default)]
pub struct Transfer {
    pub received: AtomicI64,
    /// -1: not known
    pub total: AtomicI64,
    pub cancel: AtomicBool,
    /// mirrors in use (parallel downloads; 0 for one plain stream)
    pub sources: AtomicUsize,
    /// connections in use
    pub connections: AtomicUsize,
    /// checking the SHA-256 at the end
    pub verifying: AtomicBool,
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
/// `mirrors` are more addresses of the same file (the user's). A server
/// that sends pieces of a big file gets several connections, and with
/// mirrors (the user's, or ones the server names) the pieces come from all
/// of them: see parallel.rs. A Metalink address downloads the file it
/// describes, from its mirrors.
pub fn start(url: &str, mirrors: &[String], path: &Path, t: Arc<Transfer>) {
    let (url, mirrors, path) = (url.to_string(), mirrors.to_vec(), path.to_path_buf());
    std::thread::spawn(move || {
        let r = fetch(&url, &mirrors, &path, &t);
        if r.is_err() || t.cancel.load(Ordering::Relaxed) {
            let _ = std::fs::remove_file(part_path(&path));
        }
        if let Ok(mut slot) = t.result.lock() {
            *slot = Some(r.map(|_| path));
        }
    });
}

/// A mirror (the user's or the server's) and whether it can be used: it
/// has the same file and sends pieces of it.
pub type MirrorCheck = (String, Result<(), String>);

/// What an address is, looked at closely: its file, a torrent's contents,
/// the mirrors that have it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// the file (for a Metalink: the file it describes, at its best mirror)
    pub head: Head,
    /// it is a .torrent file with these contents
    pub torrent: Option<crate::torrent::Details>,
    /// it is an NZB file
    pub nzb: Option<crate::nzb::Nzb>,
    /// it is a Metalink file
    pub metalink: bool,
    pub mirrors: Vec<MirrorCheck>,
}

impl Found {
    /// The mirrors that can be used.
    pub fn usable(&self) -> Vec<String> {
        self.mirrors
            .iter()
            .filter(|(_, r)| r.is_ok())
            .map(|(u, _)| u.clone())
            .collect()
    }

    /// It downloads in pieces, from several connections or mirrors.
    pub fn parallel(&self) -> bool {
        self.head.ranges && self.head.size >= crate::parallel::MIN_SIZE
    }
}

/// Look at `url` closely; `extra` are mirrors the user named. `url` may
/// also be a Metalink file on this computer (an absolute path).
pub fn examine(url: &str, extra: &[String]) -> Result<Found, String> {
    let head = if url.starts_with('/') {
        Head {
            url: url.into(),
            name: name_from_url(&format!("file://{url}")),
            mime: "application/metalink4+xml".into(),
            size: -1,
            ..Default::default()
        }
    } else {
        probe(url)?
    };
    let mut found = Found::default();
    let mut candidates = Vec::new();
    if crate::metalink::is_metalink(&head.mime, &head.name) {
        let files = if url.starts_with('/') {
            let text =
                std::fs::read_to_string(url).map_err(|e| format!("Cannot read {url}: {e}"))?;
            crate::metalink::parse(&text)?
        } else {
            fetch_metalink(&head.url)?
        };
        let f = files
            .into_iter()
            .next()
            .ok_or("The Metalink file is empty")?;
        // the first mirror that answers is the main one
        let (i, mut first) = f
            .urls
            .iter()
            .enumerate()
            .find_map(|(i, u)| probe(u).ok().map(|h| (i, h)))
            .ok_or("None of the Metalink file’s mirrors answers")?;
        first.sha256 = first.sha256.or(f.sha256.clone());
        if let Some(name) = safe_name(&f.name) {
            first.name = name;
        }
        candidates.extend(f.urls[i + 1..].iter().cloned());
        candidates.extend(first.mirrors.iter().cloned());
        found.head = first;
        found.metalink = true;
    } else if is_torrent_file(&head.mime, &head.name) {
        let mut bytes = Vec::new();
        get(&head.url)?
            .into_reader()
            .take(16 << 20)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        found.torrent = crate::torrent::details_of_file(&bytes).ok();
        found.head = head;
    } else if crate::nzb::is_nzb(&head.mime, &head.name) {
        let mut bytes = Vec::new();
        get(&head.url)?
            .into_reader()
            .take(64 << 20)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        found.nzb = crate::nzb::parse(&String::from_utf8_lossy(&bytes)).ok();
        found.head = head;
    } else {
        candidates.extend(head.mirrors.iter().cloned());
        found.head = head;
    }
    candidates.extend(extra.iter().cloned());
    found.mirrors = if found.parallel() {
        check_mirrors(&found.head, &candidates)
    } else {
        // only the user's: the server's are not worth a word then
        extra
            .iter()
            .map(|u| {
                (
                    u.clone(),
                    Err("The main address does not send the file in pieces".to_string()),
                )
            })
            .collect()
    };
    Ok(found)
}

/// Is this a .torrent file, by its type or name?
pub fn is_torrent_file(mime: &str, name: &str) -> bool {
    mime == "application/x-bittorrent" || name.to_ascii_lowercase().ends_with(".torrent")
}

/// Ask each mirror (in parallel) whether it has `head`'s file: the same
/// size, sent in pieces.
pub fn check_mirrors(head: &Head, candidates: &[String]) -> Vec<MirrorCheck> {
    let mut seen = vec![head.url.clone()];
    let checks: Vec<_> = candidates
        .iter()
        .filter(|u| {
            let new = !seen.contains(u);
            seen.push((*u).clone());
            new
        })
        .take(crate::parallel::MAX_CONNECTIONS * 2)
        .map(|u| {
            let (url, size) = (u.clone(), head.size);
            let check = std::thread::spawn(move || {
                let h = probe(&url)?;
                if h.size != size {
                    let other = if h.size < 0 {
                        "a file of unknown size".into()
                    } else {
                        crate::jobs::size(h.size)
                    };
                    return Err(format!("Another file: {other}"));
                }
                if !h.ranges {
                    return Err("Does not send the file in pieces".into());
                }
                Ok(())
            });
            (u.clone(), check)
        })
        .collect();
    checks
        .into_iter()
        .map(|(u, c)| {
            (
                u,
                c.join().unwrap_or_else(|_| Err("The check stopped".into())),
            )
        })
        .collect()
}

fn fetch(url: &str, mirrors: &[String], path: &Path, t: &Arc<Transfer>) -> Result<(), String> {
    let found = examine(url, mirrors)?;
    let head = &found.head;
    if found.parallel() {
        let mut sources = vec![head.url.clone()];
        sources.extend(found.usable());
        crate::parallel::download(&sources, head.size as u64, path, t)?;
    } else {
        download(&head.url, path, t)?;
    }
    if let Some(want) = &head.sha256 {
        t.verifying.store(true, Ordering::Relaxed);
        let got = crate::parallel::sha256_of(path)?;
        t.verifying.store(false, Ordering::Relaxed);
        if &got != want {
            let _ = std::fs::remove_file(path);
            return Err(
                "The file is damaged: its SHA-256 checksum is not the one the server gave".into(),
            );
        }
    }
    Ok(())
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
        // a ; or a quote in the name
        assert_eq!(
            disposition_name(r#"attachment; filename="a; b.pdf"; size=3"#).as_deref(),
            Some("a; b.pdf")
        );
        assert_eq!(
            disposition_name(r#"attachment; filename="the \"best\".pdf""#).as_deref(),
            Some("the \"best\".pdf")
        );
        // a broken filename* leaves the other one
        assert_eq!(
            disposition_name("attachment; filename=a.txt; filename*=nonsense").as_deref(),
            Some("a.txt")
        );
        // disks count 255 bytes, .part included; what kind it is stays
        let long = safe_name(&format!("{}.tar.gz", "長".repeat(120))).unwrap();
        assert!(long.len() <= 240 && long.ends_with(".tar.gz"), "{long}");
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

    #[test]
    fn mirror_headers() {
        let links = parse_links(
            r#"<https://m1.example/x.iso>; rel=duplicate; pri=1; geo=de, </x.iso.meta4>; rel=describedby; type="application/metalink4+xml", <ftp://m3/x.iso>; rel=duplicate"#,
            "https://main.example/pub/x.iso",
        );
        assert_eq!(
            links,
            [
                Link {
                    url: "https://m1.example/x.iso".into(),
                    rel: "duplicate".into(),
                    kind: String::new()
                },
                Link {
                    url: "https://main.example/x.iso.meta4".into(),
                    rel: "describedby".into(),
                    kind: "application/metalink4+xml".into()
                },
            ]
        );
        // sha256("hello")
        assert_eq!(
            digest_sha256("MD5=abc, SHA-256=LPJNul+wow4m6DsqxbninhsWHlwfp0JecwQzYpOLmCQ=")
                .as_deref(),
            Some("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824")
        );
        assert_eq!(digest_sha256("SHA-256=short"), None);
        assert!(
            is_torrent_file("application/x-bittorrent", "x") && is_torrent_file("", "A.TORRENT")
        );
    }

    /// A server for a few requests: the headers, then `body`.
    fn serve(headers: &'static str, body: Vec<u8>) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for _ in 0..4 {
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
        start(&url, &[], &path, t.clone());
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
