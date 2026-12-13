//! Torrents: magnet links and .torrent files, downloaded by librqbit (a
//! BitTorrent client in Rust) inside Downloads. No other program, no
//! daemon.
//!
//! The session (a tokio runtime in threads of its own, DHT, peer
//! connections) starts with the first torrent and stays until Downloads
//! quits. Each torrent first gets its details (for a magnet link: from the
//! swarm), then downloads into the folder the rules chose: a file, or a
//! folder named after the torrent when it has several files. When it is
//! complete it leaves the session, so it is not shared any more, and the
//! files stay. Like [`crate::http`], the main loop reads a [`Progress`];
//! nothing here touches GTK.

use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, ListenerMode, ListenerOptions, Session,
    SessionOptions,
};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How the session finds peers. Tests turn the internet off and name their
/// own seeder.
#[derive(Clone, Debug)]
pub struct Options {
    /// the DHT (magnet links without trackers need it)
    pub dht: bool,
    pub trackers: bool,
    /// local peer discovery and UPnP
    pub local_discovery: bool,
    /// peers to try first (tests)
    pub peers: Vec<SocketAddr>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            dht: true,
            trackers: true,
            local_discovery: true,
            peers: Vec::new(),
        }
    }
}

/// What is known about a torrent before downloading it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Details {
    pub name: String,
    pub size: i64,
    pub files: usize,
}

/// How far one torrent is. The thread writes, the main loop reads.
#[derive(Default)]
pub struct Progress {
    pub cancel: AtomicBool,
    pub state: Mutex<Snapshot>,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// None until the details came
    pub details: Option<Details>,
    /// where it goes (known with the details)
    pub path: Option<PathBuf>,
    pub received: i64,
    pub speed: i64,
    pub peers: usize,
    /// set once, at the end
    pub result: Option<Result<PathBuf, String>>,
}

impl Progress {
    pub fn snapshot(&self) -> Snapshot {
        self.state.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn update(&self, f: impl FnOnce(&mut Snapshot)) {
        if let Ok(mut s) = self.state.lock() {
            f(&mut s);
        }
    }
}

/// Where a torrent goes.
#[derive(Clone, Debug)]
pub enum Place {
    /// into this folder, under a name nothing there has yet
    New(PathBuf),
    /// where it went before (Retry): what is there is checked and kept
    Resume(PathBuf),
}

/// The torrent session, started on first use.
pub struct Torrents {
    opts: Options,
    engine: Mutex<Option<Arc<Engine>>>,
}

struct Engine {
    rt: tokio::runtime::Runtime,
    session: Arc<Session>,
}

/// A torrent: a magnet link, an http(s) address of a .torrent file, or a
/// local .torrent file.
pub fn is_torrent_address(s: &str) -> bool {
    let l = s.trim().to_ascii_lowercase();
    l.starts_with("magnet:?")
}

/// The name a magnet link gives (`dn=`), if any.
pub fn magnet_name(magnet: &str) -> Option<String> {
    librqbit::Magnet::parse(magnet)
        .ok()?
        .name
        .filter(|n| !n.trim().is_empty())
}

/// The details of a .torrent file's bytes.
pub fn details_of_file(bytes: &[u8]) -> Result<Details, String> {
    let t = librqbit::torrent_from_bytes(bytes).map_err(|e| format!("Not a torrent file: {e}"))?;
    let info = &t.info.data;
    let name = info
        .name
        .as_ref()
        .map(|n| String::from_utf8_lossy(n.as_ref()).into_owned())
        .unwrap_or_else(|| "torrent".into());
    let (size, files) = match (&info.length, &info.files) {
        (Some(len), _) => (*len as i64, 1),
        (None, Some(files)) => (files.iter().map(|f| f.length as i64).sum(), files.len()),
        (None, None) => (-1, 0),
    };
    Ok(Details { name, size, files })
}

/// Where a torrent with these details goes in `folder`: one file goes
/// straight in, several get a folder of their own (as every client does).
pub fn target(folder: &Path, details: &Details) -> PathBuf {
    let name: String = details
        .name
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | '\0') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = name.trim().trim_start_matches('.');
    folder.join(if name.is_empty() { "torrent" } else { name })
}

impl Torrents {
    pub fn new(opts: Options) -> Torrents {
        Torrents {
            opts,
            engine: Mutex::new(None),
        }
    }

    fn engine(&self, folder: &Path) -> Result<Arc<Engine>, String> {
        let mut e = self
            .engine
            .lock()
            .map_err(|_| "the torrent session broke")?;
        if let Some(e) = e.as_ref() {
            return Ok(e.clone());
        }
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("torrents")
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let o = &self.opts;
        let session = rt
            .block_on(Session::new_with_opts(
                folder.to_path_buf(),
                SessionOptions {
                    dht: if o.dht {
                        Some(Default::default())
                    } else {
                        None
                    },
                    disable_trackers: !o.trackers,
                    disable_local_service_discovery: !o.local_discovery,
                    // others can connect to us too: faster, and fair
                    listen: Some(ListenerOptions {
                        mode: ListenerMode::TcpAndUtp,
                        listen_addr: (std::net::Ipv6Addr::UNSPECIFIED, 0).into(),
                        enable_upnp_port_forwarding: o.local_discovery,
                        ..Default::default()
                    }),
                    fastresume: false,
                    persistence: None,
                    client_name_and_version: Some(
                        concat!("SplashOS-Downloads/", env!("CARGO_PKG_VERSION")).into(),
                    ),
                    ..Default::default()
                },
            ))
            .map_err(|e| format!("Cannot start torrents: {e:#}"))?;
        let engine = Arc::new(Engine { rt, session });
        *e = Some(engine.clone());
        Ok(engine)
    }

    /// Download `source`; read the returned [`Progress`].
    pub fn start(&self, source: &str, place: Place) -> Arc<Progress> {
        let p = Arc::new(Progress::default());
        let folder = match &place {
            Place::New(f) => f.clone(),
            Place::Resume(path) => path.parent().map(Path::to_path_buf).unwrap_or_default(),
        };
        let engine = match self.engine(&folder) {
            Ok(e) => e,
            Err(e) => {
                p.update(|s| s.result = Some(Err(e)));
                return p;
            }
        };
        let (source, opts, p2) = (source.to_string(), self.opts.clone(), p.clone());
        let session = engine.session.clone();
        engine.rt.spawn(async move {
            let r = run(&session, &source, &place, &opts, &p2).await;
            p2.update(|s| s.result = Some(r));
        });
        p
    }

    /// Stop the session (Downloads quits). Partial files stay.
    pub fn shutdown(&self) {
        if let Some(e) = self.engine.lock().ok().and_then(|mut e| e.take()) {
            if let Ok(e) = Arc::try_unwrap(e) {
                e.rt.block_on(e.session.stop());
                e.rt.shutdown_timeout(Duration::from_secs(2));
            }
        }
    }
}

fn add_source(source: &str) -> Result<AddTorrent<'static>, String> {
    if source.starts_with('/') {
        return std::fs::read(source)
            .map(AddTorrent::from_bytes)
            .map_err(|e| format!("Cannot read {source}: {e}"));
    }
    if let Some(path) = source.strip_prefix("file://") {
        let path = crate::http::percent_decode(path);
        return std::fs::read(&path)
            .map(AddTorrent::from_bytes)
            .map_err(|e| format!("Cannot read {path}: {e}"));
    }
    Ok(AddTorrent::from_url(source.to_string()))
}

async fn run(
    session: &Arc<Session>,
    source: &str,
    place: &Place,
    opts: &Options,
    p: &Progress,
) -> Result<PathBuf, String> {
    let peers = (!opts.peers.is_empty()).then(|| opts.peers.clone());
    // 1. the details (a magnet link asks the swarm), without downloading
    let list = AddTorrentOptions {
        list_only: true,
        disable_trackers: !opts.trackers,
        initial_peers: peers.clone(),
        ..Default::default()
    };
    let resolve = session.add_torrent(add_source(source)?, Some(list));
    let listed = tokio::select! {
        r = resolve => r.map_err(|e| format!("Cannot get the torrent: {e:#}"))?,
        _ = wait_cancel(p) => return Err("Cancelled".into()),
    };
    let AddTorrentResponse::ListOnly(listed) = listed else {
        return Err("The torrent is downloading already".into());
    };
    let details = Details {
        name: listed
            .info
            .name()
            .map(|n| n.into_owned())
            .unwrap_or_else(|| "torrent".into()),
        size: listed.info.iter_file_lengths().sum::<u64>() as i64,
        files: listed.info.iter_file_details().count(),
    };
    let path = match place {
        Place::Resume(path) => path.clone(),
        Place::New(folder) => {
            let path = target(folder, &details);
            match (path.exists(), details.files) {
                (false, _) => path,
                // something of that name is there: never write over it
                (true, 0 | 1) => {
                    let stem = Path::new(&details.name)
                        .file_stem()
                        .map_or_else(|| "torrent".into(), |s| s.to_string_lossy().into_owned());
                    crate::manager::free_path(folder, &stem)
                        .join(path.file_name().unwrap_or_default())
                }
                (true, _) => crate::manager::free_path(
                    folder,
                    &path.file_name().unwrap_or_default().to_string_lossy(),
                ),
            }
        }
    };
    let output = if details.files > 1 {
        path.clone()
    } else {
        path.parent().map(Path::to_path_buf).unwrap_or_default()
    };
    p.update(|s| {
        s.details = Some(details.clone());
        s.path = Some(path.clone());
    });

    // 2. the download, into the folder the rules chose
    let add = AddTorrentOptions {
        output_folder: Some(output.display().to_string()),
        // what is there already is checked, not thrown away: a retry resumes
        overwrite: true,
        disable_trackers: !opts.trackers,
        initial_peers: Some(listed.seen_peers.clone())
            .filter(|p| !p.is_empty())
            .or(peers),
        ..Default::default()
    };
    let handle = session
        .add_torrent(
            AddTorrent::from_bytes(listed.torrent_bytes.clone()),
            Some(add),
        )
        .await
        .map_err(|e| format!("Cannot start the torrent: {e:#}"))?
        .into_handle()
        .ok_or("The torrent did not start")?;
    let id = handle.id();
    loop {
        if p.cancel.load(Ordering::Relaxed) {
            // the partial files go too
            let _ = session.delete(id.into(), true).await;
            return Err("Cancelled".into());
        }
        let st = handle.stats();
        if let Some(e) = st.error {
            let _ = session.delete(id.into(), false).await;
            return Err(e);
        }
        p.update(|s| {
            s.received = st.progress_bytes as i64;
            s.speed = st
                .live
                .as_ref()
                .map_or(0, |l| (l.download_speed.mbps * 1024.0 * 1024.0) as i64);
            s.peers = st
                .live
                .as_ref()
                .map_or(0, |l| l.snapshot.peer_stats.live as usize);
        });
        if st.finished {
            // complete: stop sharing it, keep the files
            let _ = session.delete(id.into(), false).await;
            return Ok(path);
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

async fn wait_cancel(p: &Progress) {
    while !p.cancel.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_places() {
        assert_eq!(
            magnet_name(
                "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=debian.iso"
            )
            .as_deref(),
            Some("debian.iso")
        );
        assert_eq!(
            magnet_name("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"),
            None
        );
        assert!(is_torrent_address(" MAGNET:?xt=x"));
        let one = Details {
            name: "a.iso".into(),
            size: 1,
            files: 1,
        };
        assert_eq!(target(Path::new("/d"), &one), Path::new("/d/a.iso"));
        let bad = Details {
            name: "../../x".into(),
            size: 1,
            files: 2,
        };
        assert_eq!(target(Path::new("/d"), &bad), Path::new("/d/_.._x"));
        assert!(details_of_file(b"not bencode").is_err());
    }

    fn wait(p: &Progress) -> Result<PathBuf, String> {
        let end = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(r) = p.snapshot().result {
                return r;
            }
            assert!(
                std::time::Instant::now() < end,
                "the torrent did not finish: {:?}",
                p.snapshot()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn download_from_a_seeder() {
        use crate::testsupport::seed;
        let root = std::env::temp_dir().join(format!("splash-torrent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src = root.join("seed/photos");
        std::fs::create_dir_all(src.join("day 2")).unwrap();
        let a: Vec<u8> = (0..700_000u32).map(|i| (i * 31 % 251) as u8).collect();
        let b: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 241) as u8).collect();
        std::fs::write(src.join("one.jpg"), &a).unwrap();
        std::fs::write(src.join("day 2/two.jpg"), &b).unwrap();
        let (_rt, seeder, magnet, bytes) = seed(&src);

        let d = details_of_file(&bytes).unwrap();
        assert_eq!(
            d,
            Details {
                name: "photos".into(),
                size: 1_000_000,
                files: 2
            }
        );

        let opts = Options {
            dht: false,
            trackers: false,
            local_discovery: false,
            peers: vec![seeder],
        };
        let t = Torrents::new(opts);
        let dest = root.join("Downloads");
        std::fs::create_dir_all(&dest).unwrap();
        // a magnet link: the details come from the seeder
        let p = t.start(&magnet, Place::New(dest.clone()));
        let path = wait(&p).unwrap();
        assert_eq!(
            path,
            dest.join("photos"),
            "several files: a folder of their own"
        );
        assert_eq!(std::fs::read(path.join("one.jpg")).unwrap(), a);
        assert_eq!(std::fs::read(path.join("day 2/two.jpg")).unwrap(), b);
        let s = p.snapshot();
        assert_eq!((s.received, s.details.unwrap().files), (1_000_000, 2));

        // again: what is there is not written over
        let p = t.start(&magnet, Place::New(dest.clone()));
        assert_eq!(wait(&p).unwrap(), dest.join("photos (2)"));
        assert_eq!(std::fs::read(dest.join("photos (2)/one.jpg")).unwrap(), a);
        // Retry: into the same place, what is there is checked and kept
        std::fs::remove_file(dest.join("photos/day 2/two.jpg")).unwrap();
        let p = t.start(&magnet, Place::Resume(dest.join("photos")));
        assert_eq!(wait(&p).unwrap(), dest.join("photos"));
        assert_eq!(std::fs::read(dest.join("photos/day 2/two.jpg")).unwrap(), b);

        // a .torrent file, then cancelled straight away
        let file = root.join("photos.torrent");
        std::fs::write(&file, &bytes).unwrap();
        let other = root.join("Other");
        std::fs::create_dir_all(&other).unwrap();
        let p = t.start(&file.display().to_string(), Place::New(other));
        p.cancel.store(true, Ordering::Relaxed);
        assert_eq!(wait(&p).unwrap_err(), "Cancelled");
        t.shutdown();
        std::fs::remove_dir_all(&root).unwrap();
    }
}
