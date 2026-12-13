//! Usenet downloads from an NZB file: its articles come from the news
//! server (several connections at once), are decoded (yEnc) into the files
//! they belong to, repaired with par2 when articles are missing, and
//! unpacked (RAR, 7z, ZIP) with 7-Zip. All in a thread of its own; the
//! manager reads [`Progress`].
//!
//! Only what is needed is downloaded: the files and the small par2 index.
//! The par2 recovery volumes come only when par2 says it needs them, and
//! only as many as it needs.

use crate::nntp::{Connection, Error, Server};
use crate::nzb::{Nzb, NzbFile};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// The programs that repair and unpack.
#[derive(Clone, Debug)]
pub struct Tools {
    pub par2: String,
    pub sevenzip: String,
}

impl Default for Tools {
    fn default() -> Tools {
        let found = |p: &str| gtk::glib::find_program_in_path(p).is_some();
        Tools {
            par2: "par2".into(),
            sevenzip: if found("7zz") { "7zz" } else { "7z" }.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stage {
    #[default]
    Downloading,
    /// par2 checks and repairs
    Repairing,
    Unpacking,
}

#[derive(Default)]
pub struct Progress {
    pub cancel: AtomicBool,
    pub received: AtomicI64,
    pub total: AtomicI64,
    pub connections: AtomicUsize,
    stage: Mutex<Stage>,
    /// the name, once the NZB is read
    title: Mutex<Option<String>>,
    result: Mutex<Option<Result<PathBuf, String>>>,
}

impl Progress {
    pub fn stage(&self) -> Stage {
        *self.stage.lock().unwrap()
    }
    pub fn title(&self) -> Option<String> {
        self.title.lock().unwrap().clone()
    }
    pub fn take_result(&self) -> Option<Result<PathBuf, String>> {
        self.result.lock().unwrap().take()
    }
    fn set_stage(&self, s: Stage) {
        *self.stage.lock().unwrap() = s;
    }
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

/// Read an NZB: from the web, or a path on this computer.
pub fn read_nzb(source: &str) -> Result<(Nzb, String), String> {
    let (bytes, name) = if source.starts_with("http://") || source.starts_with("https://") {
        let r = crate::http::get(source)?;
        let name = crate::http::percent_decode(
            source
                .split(['?', '#'])
                .next()
                .unwrap_or("")
                .rsplit('/')
                .next()
                .unwrap_or(""),
        );
        let mut b = Vec::new();
        r.into_reader()
            .take(64 << 20)
            .read_to_end(&mut b)
            .map_err(|e| e.to_string())?;
        (b, name)
    } else {
        let path = source
            .strip_prefix("file://")
            .map(crate::http::percent_decode)
            .unwrap_or_else(|| source.to_string());
        let b = std::fs::read(&path).map_err(|e| format!("Cannot read the NZB file: {e}"))?;
        (
            b,
            Path::new(&path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        )
    };
    let nzb = crate::nzb::parse(&String::from_utf8_lossy(&bytes))?;
    Ok((nzb, name))
}

/// Download `source` (an NZB) into `folder` (made if it is not there).
pub fn start(source: &str, folder: &Path, server: Server, tools: Tools) -> Arc<Progress> {
    let p = Arc::new(Progress::default());
    let (source, folder, p2) = (source.to_string(), folder.to_path_buf(), p.clone());
    std::thread::spawn(move || {
        let r = run(&source, &folder, &server, &tools, &p2);
        p2.connections.store(0, Ordering::Relaxed);
        *p2.result.lock().unwrap() = Some(if p2.cancelled() {
            Err("Cancelled".into())
        } else {
            r
        });
    });
    p
}

fn run(
    source: &str,
    folder: &Path,
    server: &Server,
    tools: &Tools,
    p: &Progress,
) -> Result<PathBuf, String> {
    let (nzb, file_name) = read_nzb(source)?;
    let (title, password) = crate::nzb::title_and_password(&nzb, &file_name);
    *p.title.lock().unwrap() = Some(title);
    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;

    let (par2, files): (Vec<NzbFile>, Vec<NzbFile>) =
        nzb.files.into_iter().partition(NzbFile::is_par2);
    let (vols, index): (Vec<NzbFile>, Vec<NzbFile>) = par2
        .into_iter()
        .partition(|f| recovery_blocks(&f.name()).is_some());
    // the index: the smallest par2 that is not a recovery volume
    let index: Vec<NzbFile> = index
        .into_iter()
        .min_by_key(|f| f.segments.len())
        .into_iter()
        .collect();
    let first: Vec<NzbFile> = files.iter().chain(&index).cloned().collect();
    p.total.store(estimate(&first), Ordering::Relaxed);

    let missing = download(&first, folder, server, p)?;
    if p.cancelled() {
        return Err("Cancelled".into());
    }

    if missing > 0 {
        if index.is_empty() && vols.is_empty() {
            return Err(format!(
                "{missing} parts are missing from the news server, and there are no par2 files to repair them with"
            ));
        }
        p.set_stage(Stage::Repairing);
        repair(folder, &vols, server, tools, p, missing)?;
    }
    if p.cancelled() {
        return Err("Cancelled".into());
    }

    p.set_stage(Stage::Unpacking);
    unpack(folder, password.as_deref(), tools)?;
    // repaired and unpacked: the par2 files have done their work
    for f in list(folder) {
        if f.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("par2"))
        {
            let _ = std::fs::remove_file(f);
        }
    }
    Ok(folder.to_path_buf())
}

fn estimate(files: &[NzbFile]) -> i64 {
    files
        .iter()
        .flat_map(|f| &f.segments)
        .map(|s| s.bytes as i64)
        .sum::<i64>()
        * 100
        / 102
}

/// `name.vol003+04.par2` holds 4 recovery blocks.
pub fn recovery_blocks(name: &str) -> Option<u32> {
    let l = name.to_ascii_lowercase();
    let stem = l.strip_suffix(".par2")?;
    let vol = &stem[stem.rfind(".vol")? + 4..];
    vol.split_once('+')?.1.parse().ok()
}

// ---------------------------------------------------------------------------
// Downloading

/// A file being written: where, and its handle.
struct Out {
    file: File,
}

struct Shared<'a> {
    files: &'a [NzbFile],
    folder: &'a Path,
    queue: Mutex<VecDeque<(usize, usize)>>,
    outs: Mutex<HashMap<usize, Arc<Out>>>,
    names: Mutex<HashSet<String>>,
    missing: AtomicUsize,
    fatal: Mutex<Option<String>>,
    p: &'a Progress,
}

/// Download `files` into `folder`; how many articles did not come.
fn download(
    files: &[NzbFile],
    folder: &Path,
    server: &Server,
    p: &Progress,
) -> Result<usize, String> {
    let queue: VecDeque<(usize, usize)> = files
        .iter()
        .enumerate()
        .flat_map(|(i, f)| (0..f.segments.len()).map(move |s| (i, s)))
        .collect();
    if queue.is_empty() {
        return Ok(0);
    }
    let n = server.connections.clamp(1, queue.len());
    // the first connection says whether the server and account work at all
    let first = Connection::open(server).map_err(|e| e.to_string())?;
    let shared = Shared {
        files,
        folder,
        queue: Mutex::new(queue),
        outs: Mutex::default(),
        names: Mutex::default(),
        missing: AtomicUsize::new(0),
        fatal: Mutex::default(),
        p,
    };
    std::thread::scope(|scope| {
        let shared = &shared;
        let mut first = Some(first);
        for _ in 0..n {
            let conn = first.take();
            scope.spawn(move || worker(shared, server, conn));
        }
    });
    if let Some(e) = shared.fatal.into_inner().unwrap() {
        return Err(e);
    }
    Ok(shared.missing.load(Ordering::Relaxed))
}

fn worker(s: &Shared, server: &Server, mut conn: Option<Connection>) {
    let mut opened = conn.is_some();
    if opened {
        s.p.connections.fetch_add(1, Ordering::Relaxed);
    }
    let mut failures = 0;
    'work: loop {
        if s.p.cancelled() || s.fatal.lock().unwrap().is_some() {
            break;
        }
        let Some((fi, si)) = s.queue.lock().unwrap().pop_front() else {
            break;
        };
        let seg = &s.files[fi].segments[si];
        let mut tries = 0;
        let body = loop {
            if conn.is_none() {
                match Connection::open(server) {
                    Ok(c) => {
                        conn = Some(c);
                        if !opened {
                            opened = true;
                            s.p.connections.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    // too many connections for the account: the others go on
                    Err(Error::Login(_)) if !opened => {
                        s.queue.lock().unwrap().push_front((fi, si));
                        return;
                    }
                    Err(e) => {
                        failures += 1;
                        if failures >= 5 {
                            s.queue.lock().unwrap().push_front((fi, si));
                            s.fatal.lock().unwrap().get_or_insert(e.to_string());
                            break 'work;
                        }
                        std::thread::sleep(std::time::Duration::from_secs(failures));
                        continue;
                    }
                }
            }
            match conn.as_mut().unwrap().body(&seg.message_id) {
                Ok(lines) => break Some(lines),
                Err(Error::Missing) => break None,
                Err(Error::Login(e)) => {
                    s.fatal.lock().unwrap().get_or_insert(e);
                    break 'work;
                }
                Err(Error::Connection(_)) => {
                    conn = None;
                    tries += 1;
                    if tries >= 3 {
                        break None;
                    }
                }
            }
        };
        failures = 0;
        let part = body.and_then(|b| crate::yenc::decode(&b).ok());
        let Some(part) = part else {
            s.missing.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        match out(s, fi, &part) {
            Ok(o) => {
                if let Err(e) = o.file.write_all_at(&part.data, part.offset) {
                    s.fatal
                        .lock()
                        .unwrap()
                        .get_or_insert(format!("Cannot write: {e}"));
                    break;
                }
                s.p.received
                    .fetch_add(part.data.len() as i64, Ordering::Relaxed);
            }
            Err(e) => {
                s.fatal.lock().unwrap().get_or_insert(e);
                break;
            }
        }
    }
    if let Some(c) = conn {
        c.quit();
    }
    if opened {
        s.p.connections.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The file a part goes into, made (at its full size) by the first part.
fn out(s: &Shared, fi: usize, part: &crate::yenc::Part) -> Result<Arc<Out>, String> {
    let mut outs = s.outs.lock().unwrap();
    if let Some(o) = outs.get(&fi) {
        return Ok(o.clone());
    }
    // the name yEnc gives, else the one in the subject
    let name = crate::http::safe_name(&part.name)
        .or_else(|| crate::http::safe_name(&s.files[fi].name()))
        .unwrap_or_else(|| format!("file {}", fi + 1));
    let mut names = s.names.lock().unwrap();
    let name = if names.contains(&name) {
        (2..)
            .map(|n| format!("{n} {name}"))
            .find(|n| !names.contains(n))
            .unwrap()
    } else {
        name
    };
    names.insert(name.clone());
    let path = s.folder.join(&name);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    file.set_len(part.size)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let o = Arc::new(Out { file });
    outs.insert(fi, o.clone());
    Ok(o)
}

// ---------------------------------------------------------------------------
// par2

fn list(folder: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(folder)
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// What `par2 verify` or `repair` says.
#[derive(Debug, PartialEq, Eq)]
enum Par2 {
    Fine,
    /// repair can be done
    Repairable,
    /// needs this many more recovery blocks (None: it does not say)
    Needs(Option<u32>),
    Failed(String),
}

fn par2(tools: &Tools, folder: &Path, verb: &str) -> Par2 {
    let files = list(folder);
    let is_par2 = |f: &&PathBuf| {
        f.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("par2"))
    };
    // the index (no .vol), else any volume
    let Some(index) = files
        .iter()
        .filter(is_par2)
        .find(|f| recovery_blocks(&f.to_string_lossy()).is_none())
        .or_else(|| files.iter().find(is_par2))
    else {
        return Par2::Needs(None);
    };
    // the other files too: par2 finds misnamed ones among them
    let others = files.iter().filter(|f| !is_par2(f));
    let out = Command::new(&tools.par2)
        .arg(verb)
        .arg("-q")
        .arg(index)
        .args(others)
        .current_dir(folder)
        .output();
    let out = match out {
        Ok(o) => o,
        Err(e) => return Par2::Failed(format!("Cannot run par2: {e}")),
    };
    let text =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    let need = text.lines().find_map(|l| {
        let rest = l.trim().strip_prefix("You need ")?;
        rest.split_whitespace().next()?.parse().ok()
    });
    match out.status.code() {
        Some(0) => Par2::Fine,
        Some(1) => Par2::Repairable,
        Some(2) => Par2::Needs(need),
        _ => Par2::Failed(
            text.lines()
                .last()
                .unwrap_or("par2 failed")
                .trim()
                .to_string(),
        ),
    }
}

/// Fetch as many recovery volumes as par2 needs (the fewest blocks first),
/// then repair.
fn repair(
    folder: &Path,
    vols: &[NzbFile],
    server: &Server,
    tools: &Tools,
    p: &Progress,
    missing: usize,
) -> Result<(), String> {
    let mut vols: Vec<&NzbFile> = vols.iter().collect();
    vols.sort_by_key(|f| recovery_blocks(&f.name()).unwrap_or(0));
    let cannot = || {
        format!("{missing} parts are missing from the news server, and there is not enough to repair them with")
    };
    loop {
        match par2(tools, folder, "verify") {
            Par2::Fine => return Ok(()),
            Par2::Repairable => break,
            Par2::Failed(e) => return Err(e),
            Par2::Needs(need) => {
                if vols.is_empty() || p.cancelled() {
                    return Err(cannot());
                }
                // enough volumes for `need` blocks; all of them if it does not say
                let mut take = Vec::new();
                let mut got = 0;
                while let Some(v) = vols.first() {
                    if need.is_some_and(|n| got >= n) {
                        break;
                    }
                    got += recovery_blocks(&v.name()).unwrap_or(0);
                    take.push((*v).clone());
                    vols.remove(0);
                }
                p.set_stage(Stage::Downloading);
                p.total.fetch_add(estimate(&take), Ordering::Relaxed);
                download(&take, folder, server, p)?;
                p.set_stage(Stage::Repairing);
            }
        }
    }
    match par2(tools, folder, "repair") {
        Par2::Fine => {
            // par2 keeps the damaged files as .1
            for f in list(folder) {
                let n = f.to_string_lossy();
                if n.ends_with(".1") && Path::new(n.strip_suffix(".1").unwrap()).exists() {
                    let _ = std::fs::remove_file(&f);
                }
            }
            Ok(())
        }
        Par2::Failed(e) => Err(format!("The repair failed: {e}")),
        _ => Err(cannot()),
    }
}

// ---------------------------------------------------------------------------
// Unpacking

/// Says whether a file name is one of an archive's volumes.
type Belongs = Box<dyn Fn(&str) -> bool>;

/// An archive to unpack: its first volume, and all its volumes.
#[derive(Debug, PartialEq, Eq)]
struct Archive {
    first: PathBuf,
    volumes: Vec<PathBuf>,
}

fn archives(files: &[PathBuf]) -> Vec<Archive> {
    let name = |p: &PathBuf| {
        p.file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default()
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let mut out = Vec::new();
    for f in files {
        let n = name(f);
        // (the stem the set's volumes share, which of them is first)
        let set: Option<Belongs> = if let Some(stem) = n.strip_suffix(".rar") {
            match stem.rsplit_once(".part") {
                Some((base, num)) if digits(num) => {
                    if num.trim_start_matches('0') != "1" {
                        continue;
                    }
                    let base = format!("{base}.part");
                    Some(Box::new(move |o: &str| {
                        o.strip_prefix(&base)
                            .and_then(|r| r.strip_suffix(".rar"))
                            .is_some_and(digits)
                    }))
                }
                _ => {
                    let stem = stem.to_string();
                    Some(Box::new(move |o: &str| {
                        o == format!("{stem}.rar")
                            || o.strip_prefix(&format!("{stem}.r")).is_some_and(digits)
                    }))
                }
            }
        } else if let Some(stem) = n.strip_suffix(".7z").or_else(|| n.strip_suffix(".7z.001")) {
            let stem = stem.to_string();
            Some(Box::new(move |o: &str| {
                o == format!("{stem}.7z")
                    || o.strip_prefix(&format!("{stem}.7z.")).is_some_and(digits)
            }))
        } else if let Some(stem) = n.strip_suffix(".zip") {
            let stem = stem.to_string();
            Some(Box::new(move |o: &str| {
                o == format!("{stem}.zip")
                    || o.strip_prefix(&format!("{stem}.z")).is_some_and(digits)
            }))
        } else {
            None
        };
        if let Some(belongs) = set {
            let volumes = files
                .iter()
                .filter(|o| belongs(&name(o)))
                .cloned()
                .collect();
            out.push(Archive {
                first: f.clone(),
                volumes,
            });
        }
    }
    out
}

fn unpack(folder: &Path, password: Option<&str>, tools: &Tools) -> Result<(), String> {
    for a in archives(&list(folder)) {
        let out = Command::new(&tools.sevenzip)
            .arg("x")
            .arg("-y")
            .arg("-bd")
            // never ask: an empty password when there is none
            .arg(format!("-p{}", password.unwrap_or("")))
            .arg(format!("-o{}", folder.display()))
            .arg(&a.first)
            .current_dir(folder)
            .output()
            .map_err(|e| format!("Cannot run 7-Zip: {e}"))?;
        if !out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout).into_owned()
                + &String::from_utf8_lossy(&out.stderr);
            let name = a
                .first
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            return Err(
                if text.contains("Wrong password") || text.contains("password") {
                    match password {
                    Some(_) => format!("{name}: the password is not right"),
                    None => format!("{name} needs a password (give it in the NZB's name: Name{{{{password}}}}.nzb)"),
                }
                } else {
                    let why = text
                        .lines()
                        .map(str::trim)
                        .find(|l| l.starts_with("ERROR"))
                        .unwrap_or("7-Zip failed");
                    format!("Cannot unpack {name}: {why}")
                },
            );
        }
        for v in a.volumes {
            let _ = std::fs::remove_file(v);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volumes() {
        assert_eq!(recovery_blocks("Show.vol003+04.par2"), Some(4));
        assert_eq!(recovery_blocks("a.VOL00+1.PAR2"), Some(1));
        assert_eq!(recovery_blocks("show.par2"), None);
        let f = |n: &[&str]| {
            n.iter()
                .map(|x| PathBuf::from(format!("/d/{x}")))
                .collect::<Vec<_>>()
        };
        let files = f(&[
            "a.part01.rar",
            "a.part02.rar",
            "a.part10.rar",
            "b.rar",
            "b.r00",
            "b.r01",
            "c.7z.001",
            "c.7z.002",
            "d.zip",
            "e.txt",
            "a.par2",
        ]);
        let got = archives(&files);
        assert_eq!(got.len(), 4);
        assert_eq!(
            got[0],
            Archive {
                first: files[0].clone(),
                volumes: f(&["a.part01.rar", "a.part02.rar", "a.part10.rar"])
            }
        );
        assert_eq!(got[1].volumes, f(&["b.rar", "b.r00", "b.r01"]));
        assert_eq!(got[2].volumes, f(&["c.7z.001", "c.7z.002"]));
        assert_eq!(got[3].volumes, f(&["d.zip"]));
    }

    fn post(dir: &Path, seg: usize) -> (Vec<crate::testsupport::Article>, String) {
        let files = list(dir)
            .iter()
            .map(|p| {
                (
                    p.file_name().unwrap().to_string_lossy().into_owned(),
                    std::fs::read(p).unwrap(),
                )
            })
            .collect();
        crate::testsupport::post(files, seg)
    }

    fn wait(p: &Progress) -> Result<PathBuf, String> {
        for _ in 0..1200 {
            if let Some(r) = p.take_result() {
                return r;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("the Usenet download did not end");
    }

    #[test]
    fn from_a_news_server() {
        let root = std::env::temp_dir().join(format!("usenet-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src = root.join("posted");
        std::fs::create_dir_all(&src).unwrap();
        // a film that does not compress
        let mut x = 0x2545F4914F6CDD1Du64;
        let film: Vec<u8> = (0..3_000_000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect();
        std::fs::write(root.join("film.mkv"), &film).unwrap();
        let tools = Tools::default();
        let ok = Command::new(&tools.sevenzip)
            .args(["a", "-bd", "-v1m", "-mx0", "-pSecret", "-mhe=on"])
            .arg(src.join("show.7z"))
            .arg(root.join("film.mkv"))
            .output()
            .unwrap();
        assert!(
            ok.status.success(),
            "{}",
            String::from_utf8_lossy(&ok.stdout)
        );
        let vols: Vec<PathBuf> = list(&src);
        let ok = Command::new(&tools.par2)
            .args(["create", "-q", "-q", "-r10", "-n4", "show.par2"])
            .args(&vols)
            .current_dir(&src)
            .output()
            .unwrap();
        assert!(
            ok.status.success(),
            "{}",
            String::from_utf8_lossy(&ok.stderr)
        );

        let (mut articles, nzb) = post(&src, 300_000);
        // the news server lost an article of the second volume
        let lost = list(&src)
            .iter()
            .position(|p| p.ends_with("show.7z.002"))
            .unwrap();
        articles.retain(|(id, _)| *id != format!("f{lost}s1@test"));
        let nzb_path = root.join("Show{{Secret}}.nzb");
        std::fs::write(&nzb_path, nzb).unwrap();
        let (addr, open) = crate::testsupport::news_server(articles, Some(("me", "pw")));
        let (host, port) = addr.rsplit_once(':').unwrap();
        let server = Server {
            host: host.into(),
            port: port.parse().unwrap(),
            tls: false,
            user: "me".into(),
            password: "pw".into(),
            connections: 4,
        };

        let dest = root.join("Downloads/Show");
        let p = start(
            &nzb_path.display().to_string(),
            &dest,
            server.clone(),
            tools.clone(),
        );
        assert_eq!(wait(&p).unwrap(), dest);
        assert_eq!(p.title().as_deref(), Some("Show"));
        assert_eq!(
            std::fs::read(dest.join("film.mkv")).unwrap(),
            film,
            "repaired and unpacked"
        );
        let left: Vec<String> = list(&dest)
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, ["film.mkv"], "the archive and par2 files are gone");
        // only the recovery volumes it needed: not all four
        let posted: i64 = list(&src)
            .iter()
            .map(|f| std::fs::metadata(f).unwrap().len() as i64)
            .sum();
        assert!(
            p.received.load(Ordering::Relaxed) < posted,
            "it fetched every recovery volume"
        );
        let without_volumes: i64 = list(&src)
            .iter()
            .filter(|f| recovery_blocks(&f.to_string_lossy()).is_none())
            .map(|f| std::fs::metadata(f).unwrap().len() as i64)
            .sum();
        assert!(
            p.received.load(Ordering::Relaxed) > without_volumes - 300_000,
            "a recovery volume came"
        );
        assert_eq!(open.load(Ordering::SeqCst), 0, "connections are closed");

        // a wrong password
        let wrong = root.join("Show{{nope}}.nzb");
        std::fs::rename(&nzb_path, &wrong).unwrap();
        let p = start(
            &wrong.display().to_string(),
            &root.join("Downloads/Again"),
            server.clone(),
            tools.clone(),
        );
        assert!(wait(&p).unwrap_err().contains("password is not right"));

        // a wrong account
        let p = start(
            &wrong.display().to_string(),
            &root.join("Downloads/X"),
            Server {
                password: "x".into(),
                ..server
            },
            tools,
        );
        assert!(wait(&p).unwrap_err().contains("user name and password"));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
