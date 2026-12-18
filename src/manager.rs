//! The download manager without its window: the list, the rules, yt-dlp
//! downloads, the detector, and what the browser reports. The D-Bus service
//! (service.rs) and the window (gui.rs) both work on one [`Manager`].
//!
//! Everything runs on the main loop: yt-dlp and the detector are
//! `gio::Subprocess`es whose output is read asynchronously; files fetched
//! over HTTP download in threads (http.rs, parallel.rs), torrents in the
//! torrent session (torrent.rs) and NZBs from the news server in threads
//! (usenet.rs), whose counters are read here.
//!
//! SplashOS has yt-dlp, ffmpeg and QuickJS: they are assumed, not checked.

use crate::address::{self, Address, Inspection, Offer};
use crate::http::{self, Transfer};
use crate::jobs::{History, Job, Source, State};
use crate::kind::Kind;
use crate::rules::{Decision, Dirs, Rules};
use crate::torrent::{self, Torrents};
use crate::usenet;
use crate::ytdlp::{self, Choice, Line, Tool};
use gtk::{gio, glib, prelude::*};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// The detector stops after this long without questions.
const DETECTOR_IDLE_SECS: u32 = 600;

pub struct Config {
    pub ytdlp: Tool,
    /// the detector's command
    pub detector: Vec<String>,
    pub rules_path: PathBuf,
    pub history_path: PathBuf,
    pub dirs: Dirs,
    /// how torrents find peers
    pub torrent: torrent::Options,
    /// Downloads' app settings, as Settings writes them (the news server)
    pub settings_path: PathBuf,
    /// what repairs and unpacks Usenet downloads
    pub usenet: usenet::Tools,
}

impl Config {
    /// The session's configuration. `SPLASH_YTDLP` names a yt-dlp zipapp
    /// (development); `SPLASH_DOWNLOADS_DIR` keeps rules and history
    /// somewhere else (tests).
    pub fn from_env() -> Config {
        let ytdlp = ytdlp::locate(
            std::env::var("SPLASH_YTDLP").ok().as_deref(),
            &ytdlp::user_copy(),
            Path::new(ytdlp::SYSTEM),
        )
        .unwrap_or_else(|| Tool::zipapp(Path::new(ytdlp::SYSTEM)));
        let state = std::env::var_os("SPLASH_DOWNLOADS_DIR").map(PathBuf::from);
        Config {
            detector: ytdlp.detector(),
            ytdlp,
            rules_path: state
                .clone()
                .unwrap_or_else(|| glib::user_config_dir().join("splash-downloads"))
                .join("rules.json"),
            history_path: state
                .unwrap_or_else(|| glib::user_data_dir().join("splash-downloads"))
                .join("history.json"),
            dirs: Dirs::user(),
            torrent: torrent::Options::default(),
            settings_path: glib::user_config_dir()
                .join("splashos/settings/com.splashos.Downloads.json"),
            usenet: usenet::Tools::default(),
        }
    }
}

/// What changed, for the window.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Added(String),
    Changed(String),
    /// many at once (cleared)
    Reset,
    Rules,
}

type Listener = Rc<dyn Fn(&Event)>;
type Answer = Box<dyn FnOnce(Option<String>)>;

/// The running detector: questions go in a line at a time, answers come in
/// the same order.
struct Detector {
    process: gio::Subprocess,
    stdin: gio::OutputStream,
    waiting: Rc<RefCell<VecDeque<Answer>>>,
}

/// A file download in progress (http.rs), and what the speed is made of.
struct Fetching {
    transfer: Arc<Transfer>,
    last: (i64, std::time::Instant),
}

/// A Usenet download in progress, and its last count (for the speed).
type Usenetting = (Arc<usenet::Progress>, (i64, std::time::Instant));

/// A yt-dlp download in progress.
struct Run {
    process: gio::Subprocess,
    /// bytes of the streams before this one (video, then audio)
    before: i64,
    last: (i64, i64),
    cancelled: bool,
}

/// What to tell the app that downloads a tracked file (the D-Bus signals).
pub enum BrowserSignal<'a> {
    Cancel(&'a str),
    Pause(&'a str),
    Resume(&'a Job),
}

pub type CancelHook = Box<dyn Fn(BrowserSignal)>;

pub struct Manager {
    pub cfg: Config,
    pub rules: RefCell<Rules>,
    pub history: RefCell<History>,
    listeners: RefCell<Vec<Listener>>,
    runs: RefCell<HashMap<String, Run>>,
    fetching: RefCell<HashMap<String, Fetching>>,
    torrents: Torrents,
    torrenting: RefCell<HashMap<String, Arc<torrent::Progress>>>,
    /// Usenet downloads, and their last count for the speed
    usenetting: RefCell<HashMap<String, Usenetting>>,
    detector: RefCell<Option<Detector>>,
    detector_timeout: RefCell<Option<glib::SourceId>>,
    next: Cell<u64>,
    app: RefCell<Option<gio::Application>>,
    holds: RefCell<HashMap<String, gio::ApplicationHoldGuard>>,
    /// tells the browser to stop, pause or go on with one of its downloads
    pub on_cancel: RefCell<Option<CancelHook>>,
    me: RefCell<Weak<Manager>>,
}

impl Manager {
    pub fn new(cfg: Config) -> Rc<Manager> {
        let rules = Rules::load(&cfg.rules_path, &cfg.dirs);
        let history = History::load(&cfg.history_path);
        let torrents = Torrents::new(cfg.torrent.clone());
        let m = Rc::new(Manager {
            cfg,
            rules: RefCell::new(rules),
            history: RefCell::new(history),
            listeners: RefCell::default(),
            runs: RefCell::default(),
            fetching: RefCell::default(),
            torrents,
            torrenting: RefCell::default(),
            usenetting: RefCell::default(),
            detector: RefCell::default(),
            detector_timeout: RefCell::default(),
            next: Cell::new(1),
            app: RefCell::default(),
            holds: RefCell::default(),
            on_cancel: RefCell::default(),
            me: RefCell::default(),
        });
        *m.me.borrow_mut() = Rc::downgrade(&m);
        m
    }

    /// The application, kept running while something downloads.
    pub fn set_app(&self, app: &impl IsA<gio::Application>) {
        *self.app.borrow_mut() = Some(app.clone().upcast());
    }

    pub fn connect(&self, f: impl Fn(&Event) + 'static) {
        self.listeners.borrow_mut().push(Rc::new(f));
    }

    fn emit(&self, e: Event) {
        let ls: Vec<Listener> = self.listeners.borrow().clone();
        for l in ls {
            l(&e);
        }
    }

    fn weak(&self) -> Weak<Manager> {
        self.me.borrow().clone()
    }

    fn new_id(&self) -> String {
        let n = self.next.get();
        self.next.set(n + 1);
        format!("{}-{n}", glib::real_time() / 1000)
    }

    pub fn job(&self, id: &str) -> Option<Job> {
        self.history.borrow().get(id).cloned()
    }

    fn add(&self, job: Job) -> String {
        let id = job.id.clone();
        if let Some(app) = self.app.borrow().as_ref() {
            self.holds.borrow_mut().insert(id.clone(), app.hold());
        }
        self.history.borrow_mut().add(job);
        self.history.borrow().save();
        self.emit(Event::Added(id.clone()));
        id
    }

    fn change(&self, id: &str, f: impl FnOnce(&mut Job)) {
        let finished = {
            let mut h = self.history.borrow_mut();
            let Some(job) = h.get_mut(id) else { return };
            let was = job.state;
            f(job);
            (was == State::Running && job.state != State::Running).then(|| job.clone())
        };
        if let Some(job) = finished {
            self.history.borrow().save();
            self.holds.borrow_mut().remove(id);
            self.finished(&job);
        }
        self.emit(Event::Changed(id.to_string()));
    }

    /// A download ended: tell the user, open it if a rule says so.
    fn finished(&self, job: &Job) {
        if job.state == State::Done && job.open_when_done {
            open_path(&job.path);
        }
        let Some(app) = self.app.borrow().clone() else {
            return;
        };
        let (title, body) = match job.state {
            State::Done => ("Download Finished", job.name()),
            State::Failed => ("Download Failed", format!("{}: {}", job.name(), job.error)),
            _ => return,
        };
        let n = gio::Notification::new(title);
        n.set_body(Some(&body));
        if job.state == State::Done {
            n.add_button_with_target_value("Open", "app.open-download", Some(&job.id.to_variant()));
            n.add_button_with_target_value(
                "Show in Folder",
                "app.show-download",
                Some(&job.id.to_variant()),
            );
        }
        n.set_default_action("app.activate");
        app.send_notification(Some(&format!("download-{}", job.id)), &n);
    }

    // -----------------------------------------------------------------------
    // What the browser asks

    /// What `url` can be saved as. Asks the detector (yt-dlp) when the page
    /// could be a video.
    pub fn detect(&self, url: &str, done: impl FnOnce(Vec<Choice>) + 'static) {
        let first = ytdlp::choices(url, None);
        // only pages can be videos; files and other schemes need no yt-dlp
        if first.iter().any(|c| c.id == "file") || first.is_empty() || !url.starts_with("http") {
            return done(first);
        }
        let url2 = url.to_string();
        self.ask_detector(
            url,
            Box::new(move |extractor| done(ytdlp::choices(&url2, extractor.as_deref()))),
        );
    }

    /// Where a download goes and whether to ask, by the rules.
    pub fn plan(&self, url: &str, page_url: &str, file_name: &str, mime: &str) -> Decision {
        self.rules
            .borrow()
            .decide(url, page_url, Kind::of(file_name, mime), &self.cfg.dirs)
    }

    /// The browser downloads something itself and will report progress.
    pub fn track(&self, url: &str, page_url: &str, path: &Path, total: i64) -> String {
        let mut job = Job::new(
            self.new_id(),
            Source::Browser,
            url,
            page_url,
            path.to_path_buf(),
        );
        job.total = total;
        job.open_when_done = self.plan(url, page_url, &job.name(), "").open;
        self.add(job)
    }

    pub fn progress(&self, id: &str, received: i64, total: i64, speed: i64, state: State) {
        self.change(id, |j| {
            j.received = received;
            j.total = total;
            j.speed = speed;
            j.state = state;
            if state == State::Failed && j.error.is_empty() {
                j.error = "The browser stopped it".into();
            }
            if state == State::Running {
                j.error.clear();
            }
        });
    }

    /// Download `url` into `path`: its video or audio with yt-dlp
    /// (`choice` video, audio), the file itself (file), or a torrent
    /// (torrent: a magnet link, or a .torrent file's address or path; it
    /// goes into `path`'s folder), or an NZB (usenet: its address or path;
    /// into the folder `path`).
    pub fn fetch(&self, url: &str, choice: &str, path: &Path) -> Result<String, String> {
        self.fetch_from(url, &[], choice, path)
    }

    /// [`Manager::fetch`], with more addresses of the same file to download
    /// it from at the same time.
    pub fn fetch_from(
        &self,
        url: &str,
        mirrors: &[String],
        choice: &str,
        path: &Path,
    ) -> Result<String, String> {
        let web = url.starts_with("http://") || url.starts_with("https://");
        let source = match choice {
            "video" => Source::Video,
            "audio" => Source::Audio,
            "file" if web || url.starts_with('/') => Source::File,
            "torrent"
                if web
                    || url.starts_with("magnet:")
                    || url.starts_with('/')
                    || url.starts_with("file://") =>
            {
                Source::Torrent
            }
            "usenet" if web || url.starts_with('/') || url.starts_with("file://") => Source::Usenet,
            other => {
                return Err(format!(
                    "\"{other}\" is not something Downloads fetches itself"
                ))
            }
        };
        let mut job = Job::new(self.new_id(), source, url, url, path.to_path_buf());
        job.mirrors = mirrors.to_vec();
        job.open_when_done = self.plan(url, url, &job.name(), "").open;
        let id = self.add(job);
        self.start(&id);
        Ok(id)
    }

    // -----------------------------------------------------------------------
    // New Download: what an address can be saved as

    /// What the user typed can be saved as. Video sites are asked of yt-dlp;
    /// other web addresses of the server.
    /// Several addresses (separated by spaces or lines) are one file's
    /// mirrors, as are `mirrors`.
    pub fn inspect(
        &self,
        input: &str,
        mirrors: &[String],
        done: impl FnOnce(Inspection) + 'static,
    ) {
        // an NZB needs a news server
        let ready = self.news_server().is_some();
        let done = move |mut i: Inspection| {
            if !ready && i.offers.iter().any(|o| o.id == "usenet") {
                i.offers.retain(|o| o.id != "usenet");
                i.note = Some(
                    "This is a Usenet download. Add your news server in Settings → Apps → Downloads first."
                        .into(),
                );
            }
            done(i)
        };
        let Some((addr, mut extra)) = address::parse_many(input) else {
            return done(Inspection {
                url: input.trim().to_string(),
                ..Default::default()
            });
        };
        extra.extend(
            mirrors
                .iter()
                .filter(|m| !extra.contains(m))
                .cloned()
                .collect::<Vec<_>>(),
        );
        if let Some(i) = address::other_offers(&addr) {
            return done(i);
        }
        let url = addr.url().to_string();
        if let Address::MetalinkFile(_) = addr {
            glib::spawn_future_local(async move {
                let u = url.clone();
                let found = gio::spawn_blocking(move || http::examine(&u, &extra))
                    .await
                    .unwrap_or_else(|_| Err("the check stopped".into()));
                done(address::web_offers(&url, None, Some(found)));
            });
            return;
        }
        self.ask_detector(
            &url.clone(),
            Box::new(move |extractor| {
                if address::is_video_site(extractor.as_deref()) {
                    return done(address::web_offers(&url, extractor.as_deref(), None));
                }
                glib::spawn_future_local(async move {
                    let u = url.clone();
                    let found = gio::spawn_blocking(move || http::examine(&u, &extra))
                        .await
                        .unwrap_or_else(|_| Err("the check stopped".into()));
                    done(address::web_offers(&url, extractor.as_deref(), Some(found)));
                });
            }),
        );
    }

    /// Start what the user chose in New Download, into `folder`, with the
    /// usable `mirrors` it found.
    pub fn start_offer(
        &self,
        url: &str,
        mirrors: &[String],
        offer: &Offer,
        folder: &Path,
    ) -> Result<String, String> {
        let path = match offer.id.as_str() {
            "file" => free_path(folder, &offer.name),
            // the torrent's own name, once its details come
            "torrent" => torrent::target(
                folder,
                &torrent::Details {
                    name: offer.name.clone(),
                    size: -1,
                    files: 0,
                },
            ),
            // a folder of its own, for its files
            "usenet" => free_path(folder, &offer.name),
            _ => folder.join(&offer.name),
        };
        let mirrors = if offer.id == "file" { mirrors } else { &[] };
        self.fetch_from(url, mirrors, &offer.id, &path)
    }

    // -----------------------------------------------------------------------
    // Files over HTTP

    fn start_file(&self, id: &str) {
        let Some(job) = self.job(id) else { return };
        let transfer = Transfer::new();
        http::start(&job.url, &job.mirrors, &job.path, transfer.clone());
        self.fetching.borrow_mut().insert(
            id.to_string(),
            Fetching {
                transfer,
                last: (0, std::time::Instant::now()),
            },
        );
        let (weak, id) = (self.weak(), id.to_string());
        glib::timeout_add_local(std::time::Duration::from_millis(250), move || {
            match weak.upgrade() {
                Some(m) if m.file_tick(&id) => glib::ControlFlow::Continue,
                _ => glib::ControlFlow::Break,
            }
        });
    }

    /// Read a file download's counters; false when it is over.
    fn file_tick(&self, id: &str) -> bool {
        let (received, total, speed, result, sources, verifying) = {
            let mut f = self.fetching.borrow_mut();
            let Some(f) = f.get_mut(id) else { return false };
            let t = &f.transfer;
            let received = t.received.load(Ordering::Relaxed);
            let now = std::time::Instant::now();
            let dt = now.duration_since(f.last.1).as_secs_f64();
            let speed = if dt > 0.0 {
                ((received - f.last.0) as f64 / dt) as i64
            } else {
                0
            };
            f.last = (received, now);
            (
                received,
                t.total.load(Ordering::Relaxed),
                speed,
                t.take_result(),
                t.sources.load(Ordering::Relaxed),
                t.verifying.load(Ordering::Relaxed),
            )
        };
        let Some(result) = result else {
            self.change(id, |j| {
                j.received = received;
                j.total = total;
                j.sources = sources;
                j.preparing = verifying;
                // smoothed: a jumpy speed makes a jumpy "time left"
                j.speed = if j.speed > 0 {
                    (j.speed * 3 + speed) / 4
                } else {
                    speed
                };
            });
            return true;
        };
        let cancelled = self
            .fetching
            .borrow_mut()
            .remove(id)
            .is_some_and(|f| f.transfer.cancel.load(Ordering::Relaxed));
        self.change(id, |j| {
            j.speed = 0;
            j.received = received;
            match result {
                _ if cancelled => j.state = State::Cancelled,
                Ok(path) => {
                    j.path = path;
                    j.total = received;
                    j.state = State::Done;
                }
                Err(e) => fail(j, &e),
            }
        });
        false
    }

    // -----------------------------------------------------------------------
    // Torrents

    /// `resume`: Retry, into where it went before.
    fn start_torrent(&self, id: &str, resume: bool) {
        let Some(job) = self.job(id) else { return };
        let folder = job
            .path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.cfg.dirs.downloads.clone());
        let _ = std::fs::create_dir_all(&folder);
        let place = match resume {
            true => torrent::Place::Resume(job.path.clone()),
            false => torrent::Place::New(folder),
        };
        let progress = self.torrents.start(&job.url, place);
        self.torrenting
            .borrow_mut()
            .insert(id.to_string(), progress);
        self.change(id, |j| j.preparing = true);
        let (weak, id) = (self.weak(), id.to_string());
        glib::timeout_add_local(std::time::Duration::from_millis(300), move || {
            match weak.upgrade() {
                Some(m) if m.torrent_tick(&id) => glib::ControlFlow::Continue,
                _ => glib::ControlFlow::Break,
            }
        });
    }

    /// Read a torrent's progress; false when it is over.
    fn torrent_tick(&self, id: &str) -> bool {
        let Some(p) = self.torrenting.borrow().get(id).cloned() else {
            return false;
        };
        let s = p.snapshot();
        let over = s.result.is_some();
        if over {
            self.torrenting.borrow_mut().remove(id);
        }
        let cancelled = p.cancel.load(Ordering::Relaxed);
        self.change(id, |j| {
            j.preparing = s.details.is_none() && !over;
            if let Some(d) = &s.details {
                j.total = d.size;
            }
            if let Some(path) = &s.path {
                j.path = path.clone();
            }
            j.received = s.received;
            j.speed = s.speed;
            j.sources = s.peers;
            match s.result {
                None => {}
                Some(_) if cancelled => j.state = State::Cancelled,
                Some(Ok(path)) => {
                    j.speed = 0;
                    j.path = path;
                    j.state = State::Done;
                }
                Some(Err(e)) => {
                    j.speed = 0;
                    fail(j, &e)
                }
            }
        });
        !over
    }

    // -----------------------------------------------------------------------
    // Usenet

    /// Is a news server set up in Settings?
    pub fn news_server(&self) -> Option<crate::nntp::Server> {
        crate::nntp::Server::load(&self.cfg.settings_path)
    }

    fn start_usenet(&self, id: &str) {
        let Some(job) = self.job(id) else { return };
        let Some(server) = self.news_server() else {
            return self.change(id, |j| {
                fail(
                    j,
                    "No news server is set up: add yours in Settings → Downloads",
                )
            });
        };
        let progress = usenet::start(&job.url, &job.path, server, self.cfg.usenet.clone());
        self.usenetting
            .borrow_mut()
            .insert(id.to_string(), (progress, (0, std::time::Instant::now())));
        self.change(id, |j| j.preparing = true);
        let (weak, id) = (self.weak(), id.to_string());
        glib::timeout_add_local(std::time::Duration::from_millis(300), move || {
            match weak.upgrade() {
                Some(m) if m.usenet_tick(&id) => glib::ControlFlow::Continue,
                _ => glib::ControlFlow::Break,
            }
        });
    }

    /// Read a Usenet download's progress; false when it is over.
    fn usenet_tick(&self, id: &str) -> bool {
        let (p, speed) = {
            let mut u = self.usenetting.borrow_mut();
            let Some((p, last)) = u.get_mut(id) else {
                return false;
            };
            let received = p.received.load(Ordering::Relaxed);
            let now = std::time::Instant::now();
            let dt = now.duration_since(last.1).as_secs_f64();
            let speed = if dt > 0.0 {
                ((received - last.0) as f64 / dt) as i64
            } else {
                0
            };
            *last = (received, now);
            (p.clone(), speed)
        };
        let result = p.take_result();
        let over = result.is_some();
        if over {
            self.usenetting.borrow_mut().remove(id);
        }
        let cancelled = p.cancel.load(Ordering::Relaxed);
        let received = p.received.load(Ordering::Relaxed);
        let total = p.total.load(Ordering::Relaxed);
        let stage = match p.stage() {
            usenet::Stage::Downloading => "",
            usenet::Stage::Repairing => "Repairing…",
            usenet::Stage::Unpacking => "Unpacking…",
        };
        self.change(id, |j| {
            j.preparing = p.title().is_none() && !over;
            j.received = received;
            if total > 0 {
                j.total = total.max(received);
            }
            j.sources = p.connections.load(Ordering::Relaxed);
            j.speed = if j.speed > 0 {
                (j.speed * 3 + speed) / 4
            } else {
                speed
            };
            j.stage = if over {
                String::new()
            } else {
                stage.to_string()
            };
            match result {
                None => {}
                Some(_) if cancelled => {
                    j.speed = 0;
                    j.state = State::Cancelled
                }
                Some(Ok(path)) => {
                    j.speed = 0;
                    j.total = received;
                    j.path = path;
                    j.state = State::Done;
                }
                Some(Err(e)) => {
                    j.speed = 0;
                    fail(j, &e)
                }
            }
        });
        !over
    }

    // -----------------------------------------------------------------------
    // yt-dlp

    fn start(&self, id: &str) {
        let Some(job) = self.job(id) else { return };
        match job.source {
            Source::File => return self.start_file(id),
            Source::Torrent => return self.start_torrent(id, false),
            Source::Usenet => return self.start_usenet(id),
            _ => {}
        }
        let tool = self.cfg.ytdlp.clone();
        let decision = self.plan(&job.url, &job.page_url, &job.name(), "");
        if let Some(dir) = job.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut argv = tool.cmd.clone();
        argv.extend(ytdlp::download_args(
            job.source == Source::Audio,
            decision.quality,
            true,
            &job.url,
            &job.path,
        ));
        let argv: Vec<&std::ffi::OsStr> = argv.iter().map(std::ffi::OsStr::new).collect();
        let process = match gio::Subprocess::newv(
            &argv,
            gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_PIPE,
        ) {
            Ok(p) => p,
            Err(e) => return self.change(id, |j| fail(j, &format!("cannot start yt-dlp: {e}"))),
        };
        self.runs.borrow_mut().insert(
            id.to_string(),
            Run {
                process: process.clone(),
                before: 0,
                last: (0, -1),
                cancelled: false,
            },
        );
        for (stream, is_err) in [
            (process.stdout_pipe(), false),
            (process.stderr_pipe(), true),
        ] {
            let Some(stream) = stream else { continue };
            let (weak, id) = (self.weak(), id.to_string());
            read_lines(stream, move |line| {
                if let Some(m) = weak.upgrade() {
                    m.ytdlp_line(&id, line, is_err);
                }
            });
        }
        let (weak, id) = (self.weak(), id.to_string());
        process.wait_async(None::<&gio::Cancellable>, move |_| {
            if let Some(m) = weak.upgrade() {
                m.ytdlp_ended(&id);
            }
        });
    }

    fn ytdlp_line(&self, id: &str, line: &str, is_err: bool) {
        match ytdlp::parse_line(line) {
            Line::Progress(got, total, speed) => {
                let (before, now) = {
                    let mut runs = self.runs.borrow_mut();
                    let Some(run) = runs.get_mut(id) else { return };
                    // a new stream starts from 0: count the last one as done
                    if got < run.last.0 / 2 {
                        run.before += run.last.1.max(run.last.0);
                    }
                    run.last = (got, total);
                    (run.before, got)
                };
                self.change(id, |j| {
                    j.received = before + now;
                    j.total = if total > 0 { before + total } else { -1 };
                    j.speed = speed.max(0);
                });
            }
            Line::File(path) => self.change(id, |j| j.path = path),
            Line::Error(msg) => self.change(id, |j| j.error = msg),
            Line::Other if is_err && !line.starts_with("WARNING") && !line.trim().is_empty() => {
                eprintln!("splash-downloads: yt-dlp: {line}");
            }
            Line::Other => {}
        }
    }

    fn ytdlp_ended(&self, id: &str) {
        let Some(run) = self.runs.borrow_mut().remove(id) else {
            return;
        };
        let ok = run.process.is_successful();
        let path = self.job(id).map(|j| j.path).unwrap_or_default();
        if run.cancelled {
            for p in ytdlp::partials(&path) {
                let _ = std::fs::remove_file(p);
            }
        }
        self.change(id, |j| {
            j.speed = 0;
            if run.cancelled {
                j.state = State::Cancelled;
            } else if ok {
                j.state = State::Done;
                if let Ok(m) = std::fs::metadata(&j.path) {
                    j.received = m.len() as i64;
                    j.total = j.received;
                }
            } else {
                fail(j, "yt-dlp stopped");
            }
        });
    }

    // -----------------------------------------------------------------------
    // The detector

    fn ask_detector(&self, url: &str, answer: Answer) {
        if self.detector.borrow().is_none() {
            match self.start_detector() {
                Ok(d) => *self.detector.borrow_mut() = Some(d),
                Err(e) => {
                    eprintln!("splash-downloads: the detector does not start: {e}");
                    return answer(None);
                }
            }
        }
        self.detector_idle();
        let d = self.detector.borrow();
        let d = d.as_ref().expect("started above");
        d.waiting.borrow_mut().push_back(answer);
        let line = format!("{}\n", url.replace(['\n', '\r'], ""));
        let (weak, stdin) = (self.weak(), d.stdin.clone());
        stdin.write_all_async(
            line.into_bytes(),
            glib::Priority::DEFAULT,
            None::<&gio::Cancellable>,
            move |r| {
                if r.is_err() {
                    if let Some(m) = weak.upgrade() {
                        m.stop_detector();
                    }
                }
            },
        );
    }

    fn start_detector(&self) -> Result<Detector, String> {
        let argv = self.cfg.detector.clone();
        let argv: Vec<&std::ffi::OsStr> = argv.iter().map(std::ffi::OsStr::new).collect();
        let process = gio::Subprocess::newv(
            &argv,
            gio::SubprocessFlags::STDIN_PIPE | gio::SubprocessFlags::STDOUT_PIPE,
        )
        .map_err(|e| e.to_string())?;
        let stdin = process.stdin_pipe().ok_or("no stdin")?;
        let waiting: Rc<RefCell<VecDeque<Answer>>> = Rc::default();
        let w = waiting.clone();
        let weak = self.weak();
        read_lines(process.stdout_pipe().ok_or("no stdout")?, move |line| {
            let v: serde_json::Value = serde_json::from_str(line).unwrap_or_default();
            if v.get("ready").is_some() {
                return;
            }
            let extractor = v
                .get("extractor")
                .and_then(|e| e.as_str())
                .map(String::from);
            let next = w.borrow_mut().pop_front();
            if let Some(answer) = next {
                answer(extractor);
            }
        });
        // when it dies, the questions get "no idea"
        let w = waiting.clone();
        process.wait_async(None::<&gio::Cancellable>, move |_| {
            let pending: Vec<Answer> = w.borrow_mut().drain(..).collect();
            for answer in pending {
                answer(None);
            }
            if let Some(m) = weak.upgrade() {
                m.detector.borrow_mut().take();
            }
        });
        Ok(Detector {
            process,
            stdin,
            waiting,
        })
    }

    fn detector_idle(&self) {
        if let Some(old) = self.detector_timeout.borrow_mut().take() {
            old.remove();
        }
        let weak = self.weak();
        let id = glib::timeout_add_seconds_local_once(DETECTOR_IDLE_SECS, move || {
            if let Some(m) = weak.upgrade() {
                m.detector_timeout.borrow_mut().take();
                m.stop_detector();
            }
        });
        *self.detector_timeout.borrow_mut() = Some(id);
    }

    pub fn stop_detector(&self) {
        if let Some(d) = self.detector.borrow_mut().take() {
            d.process.force_exit();
        }
    }

    // -----------------------------------------------------------------------
    // What the user does

    /// Whether it can be paused now (the browser's downloads can).
    pub fn can_pause(job: &Job) -> bool {
        job.source == Source::Browser && job.state == State::Running
    }

    /// Pause a browser download (it confirms with a progress report).
    pub fn pause(&self, id: &str) {
        let Some(job) = self.job(id) else { return };
        if !Self::can_pause(&job) {
            return;
        }
        if let Some(f) = self.on_cancel.borrow().as_ref() {
            f(BrowserSignal::Pause(id));
        }
    }

    /// Go on with a paused or failed browser download, from where it
    /// stopped: the browser does it (it reports progress), so it must run.
    pub fn resume(&self, id: &str) {
        let Some(job) = self.job(id) else { return };
        if job.source != Source::Browser || !matches!(job.state, State::Paused | State::Failed) {
            return;
        }
        if !browser_running() {
            self.change(id, |j| {
                j.state = State::Failed;
                j.error = "Open the browser to go on with it".into();
            });
            return;
        }
        if let Some(f) = self.on_cancel.borrow().as_ref() {
            f(BrowserSignal::Resume(&job));
        }
    }

    pub fn cancel(&self, id: &str) {
        let Some(job) = self.job(id) else { return };
        if job.state != State::Running
            && !(job.state == State::Paused && job.source == Source::Browser)
        {
            return;
        }
        match job.source {
            Source::Browser => {
                if let Some(f) = self.on_cancel.borrow().as_ref() {
                    f(BrowserSignal::Cancel(id));
                }
                // the browser confirms with a progress report; without a
                // browser it is over anyway
                if self.on_cancel.borrow().is_none() {
                    self.change(id, |j| j.state = State::Cancelled);
                }
            }
            Source::File => {
                if let Some(f) = self.fetching.borrow().get(id) {
                    f.transfer.cancel.store(true, Ordering::Relaxed);
                }
            }
            Source::Torrent => {
                if let Some(p) = self.torrenting.borrow().get(id) {
                    p.cancel.store(true, Ordering::Relaxed);
                }
            }
            Source::Usenet => {
                if let Some((p, _)) = self.usenetting.borrow().get(id) {
                    p.cancel.store(true, Ordering::Relaxed);
                }
            }
            Source::Video | Source::Audio => {
                if let Some(run) = self.runs.borrow_mut().get_mut(id) {
                    run.cancelled = true;
                    run.process.send_signal(libc::SIGTERM);
                }
            }
        }
    }

    /// Start a failed or cancelled download of our own again.
    pub fn retry(&self, id: &str) {
        let Some(job) = self.job(id) else { return };
        if job.source == Source::Browser {
            // the browser goes on from where it stopped
            return self.resume(id);
        }
        if job.state == State::Running {
            return;
        }
        if let Some(app) = self.app.borrow().as_ref() {
            self.holds.borrow_mut().insert(id.to_string(), app.hold());
        }
        self.change(id, |j| {
            j.state = State::Running;
            j.error.clear();
            j.received = 0;
            j.total = -1;
        });
        match job.source {
            // its details came: it knows where it went
            Source::Torrent if job.total >= 0 => self.start_torrent(id, true),
            _ => self.start(id),
        }
    }

    pub fn clear_finished(&self) {
        self.history.borrow_mut().clear_finished();
        self.history.borrow().save();
        self.emit(Event::Reset);
    }

    pub fn set_rules(&self, rules: Rules) -> Result<(), String> {
        rules.save(&self.cfg.rules_path)?;
        *self.rules.borrow_mut() = rules;
        self.emit(Event::Rules);
        Ok(())
    }

    /// Stop everything (the app quits).
    pub fn shutdown(&self) {
        self.stop_detector();
        let ids: Vec<String> = self
            .runs
            .borrow()
            .keys()
            .chain(self.fetching.borrow().keys())
            .chain(self.usenetting.borrow().keys())
            .cloned()
            .collect();
        for id in ids {
            self.cancel(&id);
        }
        // torrents stop where they are: Retry carries on from there
        self.torrents.shutdown();
    }

    /// Bring the user's copy of yt-dlp up to date; `done` gets the last line
    /// yt-dlp printed, or the error.
    pub fn update_ytdlp(&self, done: impl FnOnce(Result<String, String>) + 'static) {
        let user = ytdlp::user_copy();
        let Some(source) = self.cfg.ytdlp.zip.clone() else {
            return done(Err(
                "this yt-dlp is not a zipapp: update it with the system".into(),
            ));
        };
        if source != user {
            if let Err(e) = user
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|_| std::fs::copy(&source, &user).map(|_| ()))
            {
                return done(Err(format!("cannot copy yt-dlp: {e}")));
            }
        }
        let argv = [
            "python3".to_string(),
            user.display().to_string(),
            "-U".into(),
        ];
        let argv: Vec<&std::ffi::OsStr> = argv.iter().map(std::ffi::OsStr::new).collect();
        let p = match gio::Subprocess::newv(
            &argv,
            gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_MERGE,
        ) {
            Ok(p) => p,
            Err(e) => return done(Err(e.to_string())),
        };
        let weak = self.weak();
        p.communicate_utf8_async(None, None::<&gio::Cancellable>, move |r| {
            // the next detector runs the new copy
            if let Some(m) = weak.upgrade() {
                m.stop_detector();
            }
            match r {
                Ok((out, _)) => {
                    let last = out
                        .as_deref()
                        .unwrap_or("")
                        .lines()
                        .rev()
                        .find(|l| !l.trim().is_empty())
                        .unwrap_or("")
                        .to_string();
                    done(Ok(last))
                }
                Err(e) => done(Err(e.to_string())),
            }
        });
    }
}

/// `dir/name`, or `dir/name (2).ext` when that is taken.
pub fn free_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() && !http::part_path(&first).exists() {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    (2..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists() && !http::part_path(p).exists())
        .expect("some number is free")
}

fn fail(j: &mut Job, why: &str) {
    j.state = State::Failed;
    if j.error.is_empty() {
        j.error = why.into();
    }
}

/// Hand every line of `stream` to `f`, until it ends.
fn read_lines(stream: impl IsA<gio::InputStream>, f: impl Fn(&str) + 'static) {
    let data = gio::DataInputStream::new(&stream);
    glib::spawn_future_local(async move {
        while let Ok(Some(line)) = data.read_line_utf8_future(glib::Priority::DEFAULT).await {
            f(&line);
        }
    });
}

pub fn open_path(path: &Path) {
    let uri = gio::File::for_path(path).uri();
    if let Err(e) = gio::AppInfo::launch_default_for_uri(&uri, None::<&gio::AppLaunchContext>) {
        eprintln!("splash-downloads: cannot open {}: {e}", path.display());
    }
}

/// Show a file in the file manager (org.freedesktop.FileManager1), or open
/// its folder.
pub fn show_in_folder(path: &Path) {
    let uri = gio::File::for_path(path).uri().to_string();
    let folder = path.parent().map(Path::to_path_buf).unwrap_or_default();
    gio::bus_get(
        gio::BusType::Session,
        None::<&gio::Cancellable>,
        move |conn| {
            let Ok(conn) = conn else {
                return open_path(&folder);
            };
            conn.call(
                Some("org.freedesktop.FileManager1"),
                "/org/freedesktop/FileManager1",
                "org.freedesktop.FileManager1",
                "ShowItems",
                Some(&(vec![uri], "").to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                5000,
                None::<&gio::Cancellable>,
                move |r| {
                    if r.is_err() {
                        open_path(&folder);
                    }
                },
            );
        },
    );
}

/// Whether Surf (the browser) runs (it does its own downloads).
fn browser_running() -> bool {
    let Ok(conn) = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>) else {
        return false;
    };
    conn.call_sync(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "NameHasOwner",
        Some(&("com.splashos.Surf",).to_variant()),
        Some(glib::VariantTy::new("(b)").expect("a type")),
        gio::DBusCallFlags::NONE,
        2000,
        None::<&gio::Cancellable>,
    )
    .ok()
    .and_then(|v| v.get::<(bool,)>())
    .is_some_and(|(b,)| b)
}
