//! Servers for the tests (here and in tests/gui.rs): a mirror that sends
//! pieces of a file, and a torrent seeder. Everything on 127.0.0.1.
#![doc(hidden)]

use librqbit::{ListenerMode, ListenerOptions, Session, SessionOptions};
use std::io::{BufRead, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

/// A test mirror of `body`: ranges (or not), a delay per 64 KiB to be
/// slow, failing after `fail_after` requests, `links` sent as Link
/// headers. Returns its address.
pub fn mirror(
    body: Arc<Vec<u8>>,
    ranges: bool,
    delay_ms: u64,
    fail_after: Option<usize>,
    links: Vec<String>,
) -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let served = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { return };
            let (body, links, served) = (body.clone(), links.clone(), served.clone());
            std::thread::spawn(move || {
                let mut r = std::io::BufReader::new(s.try_clone().unwrap());
                let mut line = String::new();
                let mut range = None;
                while r.read_line(&mut line).is_ok_and(|n| n > 2) {
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                        let (a, b) = v.trim().split_once('-').unwrap();
                        let a: usize = a.parse().unwrap();
                        let b: usize = b.parse().unwrap_or(body.len() - 1);
                        range = Some((a, b.min(body.len() - 1)));
                    }
                    line.clear();
                }
                let n = served.fetch_add(1, Ordering::Relaxed);
                if fail_after.is_some_and(|f| n >= f) {
                    let _ = write!(
                        s,
                        "HTTP/1.1 503 Busy\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    return;
                }
                let link: String = links
                    .iter()
                    .map(|l| format!("Link: <{l}>; rel=duplicate\r\n"))
                    .collect();
                let (status, part) = match range.filter(|_| ranges) {
                    Some((a, b)) => (
                        format!(
                            "206 Partial Content\r\nContent-Range: bytes {a}-{b}/{}",
                            body.len()
                        ),
                        &body[a..=b],
                    ),
                    None => ("200 OK".to_string(), &body[..]),
                };
                let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\n{link}Connection: close\r\n\r\n", part.len());
                for c in part.chunks(64 * 1024) {
                    if s.write_all(c).is_err() {
                        return;
                    }
                    if delay_ms > 0 {
                        std::thread::sleep(Duration::from_millis(delay_ms));
                    }
                }
            });
        }
    });
    format!("http://{addr}/files/disk.img")
}

/// A seeder on this machine: (its address, a magnet link, the
/// .torrent's bytes). Keep the runtime alive while it seeds.
pub fn seed(dir: &Path) -> (tokio::runtime::Runtime, SocketAddr, String, Vec<u8>) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (addr, magnet, bytes) = rt.block_on(async {
        let session = Session::new_with_opts(
            dir.parent().unwrap().to_path_buf(),
            SessionOptions {
                dht: None,
                disable_trackers: true,
                disable_local_service_discovery: true,
                listen: Some(ListenerOptions {
                    mode: ListenerMode::TcpOnly,
                    listen_addr: (std::net::Ipv4Addr::LOCALHOST, 0).into(),
                    ..Default::default()
                }),
                persistence: None,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let (t, h) = session
            .create_and_serve_torrent(
                dir,
                librqbit::CreateTorrentOptions {
                    name: Some("photos"),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        h.wait_until_initialized().await.unwrap();
        let addr = session.listen_addr().unwrap();
        std::mem::forget(session);
        (
            addr,
            t.as_magnet().to_string(),
            t.as_bytes().unwrap().to_vec(),
        )
    });
    (
        rt,
        (std::net::Ipv4Addr::LOCALHOST, addr.port()).into(),
        magnet,
        bytes,
    )
}
