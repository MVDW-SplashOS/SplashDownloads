//! Downloads under Xvfb and a private session bus, driven like the browser
//! and a user would: the D-Bus interface from a second connection, the
//! window by its widgets. yt-dlp and the detector are stand-in scripts.
//!
//! GTK must own the main thread: `harness = false`, own main(). Run with
//! `dbus-run-session -- xvfb-run -a cargo test --test gui` (see README).

use adw::prelude::*;
use gtk::{gio, glib};
use splash_downloads::app::App;
use splash_downloads::gui::Window;
use splash_downloads::jobs::State;
use splash_downloads::manager::Config;
use splash_downloads::newdl::NewDownload;
use splash_downloads::rules::{Dirs, Quality};
use splash_downloads::ytdlp::Tool;
use splash_downloads::{testsupport, torrent};
use std::cell::RefCell;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

const ID: &str = "com.splashos.DownloadsTest";
const PATH: &str = "/com/splashos/DownloadsTest";
const IFACE: &str = "com.splashos.Downloads1";

/// yt-dlp stand-in: two streams of progress, then the file; "broken" URLs
/// fail, "slow" ones take long (and leave a .part file).
const YTDLP: &str = r#"tmpl=""; url=""
while [ $# -gt 0 ]; do case "$1" in -o) tmpl="$2"; shift;; --progress-template|--print|-f|-S|--merge-output-format) shift;; --) url="$2"; shift;; esac; shift; done
out=$(printf '%s' "$tmpl" | sed -e 's/%(ext)s/mp4/' -e 's/%(title)s/Fake Title/')
case "$url" in
  *broken*) echo "ERROR: [youtube] abc: Video unavailable" >&2; exit 1;;
  *slow*) : > "${out%.mp4}.f1.mp4.part"; while true; do echo "SPLASH-PROGRESS 10 1000 NA 5"; sleep 0.2; done;;
esac
echo "[youtube] Extracting URL"
echo "SPLASH-PROGRESS 500 1000 NA 100.0"
echo "SPLASH-PROGRESS 1000 1000 NA 100.0"
echo "SPLASH-PROGRESS 100 200 NA NA"
echo "SPLASH-PROGRESS 200 200 NA NA"
printf 'x%.0s' $(seq 1 1200) > "$out"
echo "SPLASH-FILE $out""#;

/// The detector stand-in: YouTube watch pages are videos.
const DETECT: &str = r#"echo '{"ready": true}'
while read -r url; do
  case "$url" in
    *youtube.com/watch*) echo "{\"url\": \"$url\", \"extractor\": \"Youtube\"}";;
    *) echo "{\"url\": \"$url\", \"extractor\": \"Generic\"}";;
  esac
done"#;

fn spin(what: &str, cond: impl Fn() -> bool) {
    let ctx = glib::MainContext::default();
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        while ctx.iteration(false) {}
        if cond() {
            return;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn settle() {
    let ctx = glib::MainContext::default();
    for _ in 0..10 {
        while ctx.iteration(false) {}
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn script(dir: &Path, name: &str, body: &str) -> String {
    let p = dir.join(name);
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p.display().to_string()
}

/// A call on the interface from another connection (as the browser makes it).
fn call(
    conn: &gio::DBusConnection,
    method: &str,
    args: glib::Variant,
) -> Result<glib::Variant, String> {
    let out: Rc<RefCell<Option<Result<glib::Variant, String>>>> = Rc::default();
    let o = out.clone();
    conn.call(
        Some(ID),
        PATH,
        IFACE,
        method,
        Some(&args),
        None,
        gio::DBusCallFlags::NONE,
        10_000,
        None::<&gio::Cancellable>,
        move |r| {
            *o.borrow_mut() = Some(r.map_err(|e| e.message().to_string()));
        },
    );
    spin(method, || out.borrow().is_some());
    let r = out.borrow_mut().take().unwrap();
    r
}

/// A magnet link and the files it has.
type Seeded = (String, Vec<(&'static str, Vec<u8>)>);

fn run(app: &App, root: &Path, seeded: &Seeded) {
    let m = app.manager();
    let home = root.join("home");
    let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
    // a connection of its own, like another process
    let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").expect("run under dbus-run-session");
    let client = gio::DBusConnection::for_address_sync(
        &address,
        gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
            | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
        None,
        None::<&gio::Cancellable>,
    )
    .unwrap();
    let _ = bus;

    // ---- Detect: what a page can be saved as
    let ids = |url: &str| -> Vec<String> {
        let v = call(&client, "Detect", (url,).to_variant()).unwrap();
        v.get::<(Vec<(String, String, String)>,)>()
            .unwrap()
            .0
            .into_iter()
            .map(|c| c.0)
            .collect()
    };
    assert_eq!(
        ids("https://www.youtube.com/watch?v=abc"),
        ["video", "audio", "page", "page-html"]
    );
    assert_eq!(ids("https://example.com/"), ["page", "page-html"]);
    assert_eq!(ids("https://example.com/paper.pdf"), ["file"]);

    // ---- Plan: the default rules
    let plan = |url: &str, name: &str| {
        call(&client, "Plan", (url, url, name, "").to_variant())
            .unwrap()
            .get::<(String, bool)>()
            .unwrap()
    };
    assert_eq!(
        plan("https://www.youtube.com/watch?v=abc", "a.mp4"),
        (home.join("Videos").display().to_string(), false)
    );
    assert_eq!(
        plan("https://example.com/a.zip", "a.zip"),
        (home.join("Downloads").display().to_string(), false)
    );

    // ---- the window, with nothing yet
    let w: Rc<Window> = splash_downloads::gui::show(app);
    w.window.present();
    settle();
    assert!(w.rows.borrow().is_empty());

    // ---- Fetch: yt-dlp, two streams
    let target = home.join("Videos/Rick.mp4");
    let id = call(
        &client,
        "Fetch",
        (
            "https://www.youtube.com/watch?v=abc",
            "video",
            target.display().to_string(),
        )
            .to_variant(),
    )
    .unwrap()
    .get::<(String,)>()
    .unwrap()
    .0;
    spin("the row", || w.rows.borrow().contains_key(&id));
    spin("done", || m.job(&id).unwrap().state == State::Done);
    let job = m.job(&id).unwrap();
    assert_eq!(job.path, target, "SPLASH-FILE names the file");
    assert_eq!((job.received, job.total), (1200, 1200));
    {
        let rows = w.rows.borrow();
        let r = &rows[&id];
        assert_eq!(r.status.text(), "Done — 1 kB");
        assert!(
            r.folder.is_visible()
                && r.row.is_activatable()
                && !r.cancel.is_visible()
                && !r.progress.is_visible()
        );
    }
    assert!(call(&client, "Fetch", ("u", "page", "/tmp/x").to_variant())
        .unwrap_err()
        .contains("not something Downloads fetches"));
    assert!(
        call(&client, "Fetch", ("u", "video", "relative").to_variant())
            .unwrap_err()
            .contains("absolute")
    );

    // ---- a failing one, then cancelling a slow one
    let broken = call(
        &client,
        "Fetch",
        (
            "https://y/broken",
            "video",
            home.join("Videos/B.mp4").display().to_string(),
        )
            .to_variant(),
    )
    .unwrap()
    .get::<(String,)>()
    .unwrap()
    .0;
    spin("failed", || m.job(&broken).unwrap().state == State::Failed);
    assert_eq!(m.job(&broken).unwrap().error, "Video unavailable");
    assert!(w.rows.borrow()[&broken].retry.is_visible());
    let slow = call(
        &client,
        "Fetch",
        (
            "https://y/slow",
            "audio",
            home.join("Music/S.m4a").display().to_string(),
        )
            .to_variant(),
    )
    .unwrap()
    .get::<(String,)>()
    .unwrap()
    .0;
    spin("running", || m.job(&slow).unwrap().received == 10);
    assert!(home.join("Music/S.f1.mp4.part").exists());
    w.rows.borrow()[&slow].cancel.emit_clicked();
    spin("cancelled", || {
        m.job(&slow).unwrap().state == State::Cancelled
    });
    assert!(
        !home.join("Music/S.f1.mp4.part").exists(),
        "yt-dlp's left-overs go"
    );

    // ---- Track: the browser downloads, the user cancels here, the
    // browser hears it
    let heard: Rc<RefCell<Vec<String>>> = Rc::default();
    let h = heard.clone();
    let sub = client.signal_subscribe(
        Some(ID),
        Some(IFACE),
        Some("Cancel"),
        Some(PATH),
        None,
        gio::DBusSignalFlags::NONE,
        move |_, _, _, _, _, args| {
            h.borrow_mut().push(args.get::<(String,)>().unwrap().0);
        },
    );
    let file = home.join("Downloads/big.iso");
    let tracked = call(
        &client,
        "Track",
        (
            "https://example.com/big.iso",
            "https://example.com/",
            file.display().to_string(),
            4000i64,
        )
            .to_variant(),
    )
    .unwrap()
    .get::<(String,)>()
    .unwrap()
    .0;
    call(
        &client,
        "Progress",
        (tracked.as_str(), 1000i64, 4000i64, 500i64, "running").to_variant(),
    )
    .unwrap();
    spin("progress", || {
        w.rows.borrow()[&tracked].status.text() == "1 kB of 4 kB — 500 bytes/s, 6 s left"
    });
    assert!((w.rows.borrow()[&tracked].progress.fraction() - 0.25).abs() < 1e-9);
    w.rows.borrow()[&tracked].cancel.emit_clicked();
    spin("the Cancel signal", || heard.borrow().contains(&tracked));
    call(
        &client,
        "Progress",
        (tracked.as_str(), 1000i64, 4000i64, 0i64, "cancelled").to_variant(),
    )
    .unwrap();
    assert_eq!(m.job(&tracked).unwrap().state, State::Cancelled);
    assert!(call(
        &client,
        "Progress",
        (tracked.as_str(), 0i64, 0i64, 0i64, "sideways").to_variant()
    )
    .is_err());
    client.signal_unsubscribe(sub);

    // ---- rules: a new one through the editor, then it decides
    let dialog = w.edit_rule(None);
    settle();
    fn find<T: IsA<gtk::Widget>>(root: &gtk::Widget, test: &dyn Fn(&T) -> bool) -> Option<T> {
        if let Some(t) = root.downcast_ref::<T>().filter(|t| test(t)) {
            return Some(t.clone());
        }
        let mut c = root.first_child();
        while let Some(x) = c {
            if let Some(f) = find(&x, test) {
                return Some(f);
            }
            c = x.next_sibling();
        }
        None
    }
    let root: gtk::Widget = dialog.clone().upcast();
    let entry = |title: &str| find::<adw::EntryRow>(&root, &|e| e.title() == title).unwrap();
    entry("Name").set_text("Talks");
    entry("Sites, separated by commas (empty: every site)").set_text("youtube.com, vimeo.com");
    find::<adw::SwitchRow>(&root, &|s| s.title() == "Videos")
        .unwrap()
        .set_active(true);
    find::<adw::ComboRow>(&root, &|c| c.title() == "Quality")
        .unwrap()
        .set_selected(2);
    find::<gtk::Button>(&root, &|b| b.label().as_deref() == Some("Save"))
        .unwrap()
        .emit_clicked();
    spin("the rule is saved", || m.rules.borrow().rules.len() == 3);
    let r = m.rules.borrow().rules[2].clone();
    assert_eq!(
        (r.name.as_str(), r.sites.clone(), r.quality),
        (
            "Talks",
            vec!["youtube.com".to_string(), "vimeo.com".to_string()],
            Quality::P720
        )
    );
    // it came last, after the default Videos and Music rules: move it to the top
    spin("rows", || w.rule_rows.borrow().len() == 3);
    for at in [2, 1] {
        let row = w.rule_rows.borrow()[at].clone();
        find::<gtk::Button>(&row.upcast(), &|b| {
            b.tooltip_text().as_deref() == Some("Earlier")
        })
        .unwrap()
        .emit_clicked();
        settle();
    }
    assert_eq!(m.rules.borrow().rules[0].name, "Talks");
    let saved = std::fs::read_to_string(root_rules(root_dir(&home))).unwrap();
    assert!(saved.contains("\"Talks\""));
    assert_eq!(
        m.plan("https://vimeo.com/1", "", "a.mp4", "")
            .rule
            .as_deref(),
        Some("Talks")
    );

    // ---- New Download: a video site
    w.manager.clear_finished();
    settle();
    let nd = w.new_download("www.youtube.com/watch?v=zoo");
    spin("the offers", || nd.inspection.borrow().is_some());
    let titles = |nd: &NewDownload| {
        nd.choices
            .borrow()
            .iter()
            .map(|(o, _)| o.title.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(titles(&nd), ["Video", "Audio Only"]);
    assert!(nd.download.is_sensitive());
    assert_eq!(nd.chosen().unwrap().id, "video");
    assert!(
        nd.folder.subtitle().unwrap().contains("rule “Talks”"),
        "{:?}",
        nd.folder.subtitle()
    );
    nd.choices.borrow()[1].1.set_active(true);
    assert_eq!(
        nd.target().unwrap().0,
        home.join("Music"),
        "audio goes where the Music rule says"
    );
    nd.download.emit_clicked();
    spin("the audio", || {
        w.manager
            .history
            .borrow()
            .jobs
            .first()
            .is_some_and(|j| j.state == State::Done)
    });
    assert_eq!(
        w.manager.history.borrow().jobs[0].path,
        home.join("Music/Fake Title.mp4"),
        "named after the video"
    );

    // ---- New Download: a file (a server of our own)
    let body: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 256) as u8).collect();
    let url = serve(body.clone());
    let nd = w.new_download("");
    nd.address.set_text(&url);
    spin("the file offer", || nd.inspection.borrow().is_some());
    assert_eq!(titles(&nd), ["Archive"]);
    assert_eq!(nd.choices.borrow()[0].0.detail, "Report 2026.zip — 300 kB");
    nd.download.emit_clicked();
    let file = home.join("Downloads/Report 2026.zip");
    spin("the file", || {
        w.manager
            .history
            .borrow()
            .jobs
            .first()
            .is_some_and(|j| j.state == State::Done && j.path == file)
    });
    assert_eq!(std::fs::read(&file).unwrap(), body);
    // again: a free name next to it
    let nd = w.new_download(&url);
    spin("the file offer", || nd.inspection.borrow().is_some());
    nd.start();
    let second = home.join("Downloads/Report 2026 (2).zip");
    spin("the second file", || {
        w.manager
            .history
            .borrow()
            .jobs
            .first()
            .is_some_and(|j| j.state == State::Done && j.path == second)
    });

    // ---- New Download: a big file from three mirrors at once: the one
    // typed, one its server names (Link: rel=duplicate), one added by hand
    let big: Vec<u8> = (0..6u32 << 20)
        .map(|i| (i.wrapping_mul(2654435761) >> 24) as u8)
        .collect();
    let big = std::sync::Arc::new(big);
    let named = testsupport::mirror(big.clone(), true, 20, None, vec![]);
    let typed = testsupport::mirror(big.clone(), true, 20, None, vec![named.clone()]);
    let other = testsupport::mirror(std::sync::Arc::new(vec![1; 100]), true, 0, None, vec![]);
    let added = testsupport::mirror(big.clone(), true, 20, None, vec![]);
    let nd = w.new_download(&typed);
    spin("the file offer", || nd.inspection.borrow().is_some());
    assert!(nd.mirrors.is_visible(), "a file: mirrors can be added");
    assert_eq!(
        nd.choices.borrow()[0].0.detail,
        "disk.img — 6.3 MB, from 2 places at once"
    );
    // added by hand: one with another file, one with this file
    nd.add_mirror.set_text(&format!("{other} {added}"));
    nd.add_mirror.emit_by_name::<()>("apply", &[]);
    spin("the mirrors checked", || {
        nd.inspection
            .borrow()
            .as_ref()
            .is_some_and(|i| i.mirrors.len() == 3)
    });
    let i = nd.inspection.borrow().clone().unwrap();
    assert_eq!(i.mirrors[0], (named.clone(), Ok(())));
    assert_eq!(
        i.mirrors[1],
        (other.clone(), Err("Another file: 100 bytes".into()))
    );
    assert_eq!(i.mirrors[2], (added.clone(), Ok(())));
    assert_eq!(
        nd.choices.borrow()[0].0.detail,
        "disk.img — 6.3 MB, from 3 places at once"
    );
    nd.start();
    let file = home.join("Downloads/disk.img");
    spin("the file from three mirrors", || {
        w.manager
            .history
            .borrow()
            .jobs
            .first()
            .is_some_and(|j| j.state == State::Done && j.path == file)
    });
    assert_eq!(std::fs::read(&file).unwrap(), *big);
    assert_eq!(w.manager.history.borrow().jobs[0].mirrors, [named, added]);

    // ---- New Download: a magnet link, from a seeder on this machine
    let nd = w.new_download(&seeded.0);
    spin("the torrent offer", || nd.inspection.borrow().is_some());
    assert_eq!(titles(&nd), ["Torrent"]);
    assert_eq!(
        nd.choices.borrow()[0].0.detail,
        "photos, from the people sharing it"
    );
    assert!(!nd.mirrors.is_visible());
    nd.start();
    let folder = home.join("Downloads/photos");
    spin("the torrent", || {
        w.manager
            .history
            .borrow()
            .jobs
            .first()
            .is_some_and(|j| j.state == State::Done && j.path == folder)
    });
    for (name, data) in &seeded.1 {
        assert_eq!(&std::fs::read(folder.join(name)).unwrap(), data, "{name}");
    }
    let j = w.manager.history.borrow().jobs[0].clone();
    assert_eq!(
        (j.total, j.status()),
        (450_000, "Done — 450 kB".to_string())
    );

    // ---- New Download: an NZB, from a news server on this machine
    let report: Vec<u8> = (0..700_000u32).map(|i| (i % 251) as u8).collect();
    let (articles, nzb) = testsupport::post(vec![("report.pdf".into(), report.clone())], 250_000);
    let (news, _) = testsupport::news_server(articles, Some(("me", "pw")));
    let base = root_dir(&home);
    let nzb_path = base.join("Quarterly Report.nzb");
    std::fs::write(&nzb_path, nzb).unwrap();
    // no news server yet: it says where to add one
    let nd = w.new_download(&nzb_path.display().to_string());
    spin("the NZB note", || nd.inspection.borrow().is_some());
    let i = nd.inspection.borrow().clone().unwrap();
    assert!(
        i.offers.is_empty() && i.note.unwrap().contains("Settings"),
        "no server: a note"
    );
    nd.dialog.close();
    let (host, port) = news.rsplit_once(':').unwrap();
    std::fs::create_dir_all(base.join("settings")).unwrap();
    std::fs::write(
        base.join("settings/com.splashos.Downloads.json"),
        format!(r#"{{"usenet-server": "{host}", "usenet-port": {port}, "usenet-tls": false, "usenet-user": "me", "usenet-password": "pw", "usenet-connections": 3}}"#),
    )
    .unwrap();
    let nd = w.new_download(&format!("file://{}", nzb_path.display()).replace(' ', "%20"));
    spin("the Usenet offer", || nd.inspection.borrow().is_some());
    assert_eq!(titles(&nd), ["Usenet"]);
    assert!(nd.choices.borrow()[0]
        .0
        .detail
        .starts_with("Quarterly Report — "));
    nd.start();
    let folder = home.join("Downloads/Quarterly Report");
    spin("the Usenet download", || {
        w.manager
            .history
            .borrow()
            .jobs
            .first()
            .is_some_and(|j| j.state == State::Done && j.path == folder)
    });
    assert_eq!(std::fs::read(folder.join("report.pdf")).unwrap(), report);
    assert_eq!(w.manager.history.borrow().jobs[0].total, 700_000);

    // ---- New Download: what it cannot fetch
    let nd = w.new_download("ftp://example.com/x");
    spin("the note", || nd.inspection.borrow().is_some());
    let i = nd.inspection.borrow().clone().unwrap();
    assert!(i.offers.is_empty() && i.note.unwrap().contains("cannot fetch"));
    assert!(!nd.download.is_sensitive());
    nd.address.set_text("not an address");
    settle();
    assert!(nd.inspection.borrow().is_none() && !nd.offers.is_visible());
    nd.dialog.close();

    // ---- clear what is finished
    w.manager.clear_finished();
    settle();
    assert!(w.rows.borrow().is_empty());
    w.window.close();
    settle();
}

/// An HTTP server for the file scenarios: every request gets `body` as
/// "Report 2026.zip".
fn serve(body: Vec<u8>) -> String {
    use std::io::{BufRead, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { return };
            let mut r = std::io::BufReader::new(s.try_clone().unwrap());
            let mut line = String::new();
            while r.read_line(&mut line).is_ok_and(|n| n > 2) {
                line.clear();
            }
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Disposition: attachment; filename*=UTF-8''Report%202026.zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = s.write_all(&body);
        }
    });
    format!("http://{addr}/download?id=7")
}

fn root_dir(home: &Path) -> PathBuf {
    home.parent().unwrap().to_path_buf()
}

fn root_rules(root: PathBuf) -> PathBuf {
    root.join("state/rules.json")
}

fn main() {
    // only ever the virtual display
    std::env::remove_var("WAYLAND_DISPLAY");
    std::env::set_var("GDK_BACKEND", "x11");
    gtk::init().expect("the GUI tests need a display: run them under xvfb-run -a");
    adw::init().unwrap();

    let root = std::env::temp_dir().join(format!("splash-downloads-gui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("home")).unwrap();
    let home = root.join("home");
    let ytdlp = script(&root, "yt-dlp", YTDLP);
    let detect = script(&root, "detect", DETECT);
    let state = root.join("state");
    let settings = root.join("settings");

    // a torrent shared on this machine only
    let photos = root.join("seed/photos");
    std::fs::create_dir_all(photos.join("day 2")).unwrap();
    let files: Vec<(&str, Vec<u8>)> = vec![
        (
            "one.jpg",
            (0..250_000u32).map(|i| (i % 253) as u8).collect(),
        ),
        (
            "day 2/two.jpg",
            (0..200_000u32).map(|i| (i % 249) as u8).collect(),
        ),
    ];
    for (name, data) in &files {
        std::fs::write(photos.join(name), data).unwrap();
    }
    let (_seeder_rt, seeder, magnet, _) = testsupport::seed(&photos);
    let seeded: Seeded = (format!("{magnet}&dn=photos"), files);

    let cfg = move || Config {
        ytdlp: Tool {
            cmd: vec!["sh".into(), ytdlp],
            zip: None,
        },
        detector: vec!["sh".into(), detect],
        rules_path: state.join("rules.json"),
        history_path: state.join("history.json"),
        dirs: Dirs {
            downloads: home.join("Downloads"),
            videos: home.join("Videos"),
            music: home.join("Music"),
            home,
        },
        torrent: torrent::Options {
            dht: false,
            trackers: false,
            local_discovery: false,
            peers: vec![seeder],
        },
        settings_path: settings.join("com.splashos.Downloads.json"),
        usenet: Default::default(),
    };
    let app = App::new(ID, gio::ApplicationFlags::empty(), cfg);
    let failed = Rc::new(std::cell::Cell::new(true));
    let f = failed.clone();
    let r = root.clone();
    app.connect_activate(move |app| {
        let hold = app.hold();
        let app = app.downcast_ref::<App>().unwrap();
        eprintln!("gui: service and window");
        run(app, &r, &seeded);
        f.set(false);
        drop(hold);
        app.quit();
    });
    app.run_with_args::<&str>(&[]);
    let _ = std::fs::remove_dir_all(&root);
    assert!(!failed.get(), "a scenario did not finish");
    eprintln!("gui: all scenarios passed");
}
