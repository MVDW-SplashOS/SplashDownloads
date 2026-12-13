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

/// A test news server: `articles` are (message id, body lines), served
/// with BODY (dot-stuffed); with `login`, AUTHINFO must give it. Returns
/// its address and how many connections are open right now.
pub fn news_server(
    articles: Vec<Article>,
    login: Option<(&str, &str)>,
) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::atomic::AtomicUsize;
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let articles: Arc<std::collections::HashMap<String, Vec<Vec<u8>>>> =
        Arc::new(articles.into_iter().collect());
    let login = login.map(|(u, p)| (u.to_string(), p.to_string()));
    let open = Arc::new(AtomicUsize::new(0));
    let open2 = open.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { return };
            let (articles, login, open) = (articles.clone(), login.clone(), open2.clone());
            std::thread::spawn(move || {
                open.fetch_add(1, Ordering::SeqCst);
                let mut r = std::io::BufReader::new(s.try_clone().unwrap());
                let _ = s.write_all(b"200 test news server ready\r\n");
                let mut user = String::new();
                let mut in_ = login.is_none();
                let mut line = String::new();
                loop {
                    line.clear();
                    if r.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let l = line.trim_end();
                    let reply: Vec<u8> = if let Some(u) = l.strip_prefix("AUTHINFO USER ") {
                        user = u.to_string();
                        b"381 password please\r\n".to_vec()
                    } else if let Some(p) = l.strip_prefix("AUTHINFO PASS ") {
                        match &login {
                            Some((u, pw)) if *u == user && pw == p => {
                                in_ = true;
                                b"281 welcome\r\n".to_vec()
                            }
                            _ => b"481 no\r\n".to_vec(),
                        }
                    } else if l == "QUIT" {
                        let _ = s.write_all(b"205 bye\r\n");
                        break;
                    } else if !in_ {
                        b"480 log in first\r\n".to_vec()
                    } else if let Some(id) =
                        l.strip_prefix("BODY <").and_then(|x| x.strip_suffix('>'))
                    {
                        match articles.get(id) {
                            None => b"430 no such article\r\n".to_vec(),
                            Some(lines) => {
                                let mut out = format!("222 0 <{id}>\r\n").into_bytes();
                                for line in lines {
                                    if line.starts_with(b".") {
                                        out.push(b'.');
                                    }
                                    out.extend_from_slice(line);
                                    out.extend_from_slice(b"\r\n");
                                }
                                out.extend_from_slice(b".\r\n");
                                out
                            }
                        }
                    } else {
                        b"500 what?\r\n".to_vec()
                    };
                    if s.write_all(&reply).is_err() {
                        break;
                    }
                }
                open.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    (addr, open)
}

/// A news article: its message id and body lines.
pub type Article = (String, Vec<Vec<u8>>);

/// Post `files` (name, contents) as yEnc articles of `seg` bytes: the
/// articles (for [`news_server`]), and the NZB that lists them.
pub fn post(files: Vec<(String, Vec<u8>)>, seg: usize) -> (Vec<Article>, String) {
    let mut articles = Vec::new();
    let mut nzb = String::from(
        "<?xml version=\"1.0\"?>\n<nzb xmlns=\"http://www.newzbin.com/DTD/2003/nzb\">\n",
    );
    for (fi, (name, data)) in files.iter().enumerate() {
        let parts: Vec<&[u8]> = data.chunks(seg).collect();
        nzb.push_str(&format!(
            "<file poster=\"t\" date=\"1\" subject=\"[{}] - &quot;{name}&quot; yEnc (1/{})\"><groups><group>alt.binaries.test</group></groups><segments>\n",
            fi + 1,
            parts.len()
        ));
        for (j, part) in parts.iter().enumerate() {
            let id = format!("f{fi}s{j}@test");
            let place = Some((j as u32 + 1, parts.len() as u32, (j * seg) as u64));
            let lines = crate::yenc::encode(name, data.len() as u64, place, part);
            let bytes: usize = lines.iter().map(|l| l.len() + 2).sum();
            nzb.push_str(&format!(
                "<segment bytes=\"{bytes}\" number=\"{}\">{id}</segment>\n",
                j + 1
            ));
            articles.push((id, lines));
        }
        nzb.push_str("</segments></file>\n");
    }
    nzb.push_str("</nzb>\n");
    (articles, nzb)
}
