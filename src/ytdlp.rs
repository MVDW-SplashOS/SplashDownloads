//! yt-dlp: finding it, asking it what a page has, and the command line of a
//! download.
//!
//! SplashOS has yt-dlp as a system package (BuildScripts `yt_dlp`): the
//! zipapp in `/usr/bin/yt-dlp`, run by python3. Sites change faster than
//! the image, so "Update yt-dlp" copies it to
//! `~/.local/share/splash-downloads/yt-dlp` and lets yt-dlp update that copy
//! (`-U`, which checks the release's signature). The newer of the two files
//! is used.
//!
//! Without ffmpeg, yt-dlp cannot join a separate video and audio stream, so
//! only formats that come as one file are chosen (on YouTube: 360p).

use crate::rules::Quality;
use serde::Serialize;
use std::path::{Path, PathBuf};

pub const SYSTEM: &str = "/usr/bin/yt-dlp";

/// A file name of exactly this stem gets the video's title.
pub const TITLE: &str = "%(title)s";

/// Answers "which extractor takes this URL?" a line at a time, so yt-dlp's
/// 1.5 s of importing is paid once. argv[1]: the zipapp ("" when yt-dlp is
/// installed as a module).
pub const DETECT_PY: &str = r#"
import json, sys
if len(sys.argv) > 1 and sys.argv[1]:
    sys.path.insert(0, sys.argv[1])
from yt_dlp.extractor import gen_extractor_classes
classes = list(gen_extractor_classes())
print(json.dumps({"ready": True}), flush=True)
for line in sys.stdin:
    url = line.strip()
    key = None
    try:
        key = next((ie.ie_key() for ie in classes if ie.suitable(url)), None)
    except Exception:
        pass
    print(json.dumps({"url": url, "extractor": key}), flush=True)
"#;

/// How to run yt-dlp.
#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    /// the command, before yt-dlp's own arguments
    pub cmd: Vec<String>,
    /// the zipapp, when it is one (for the detector)
    pub zip: Option<PathBuf>,
}

impl Tool {
    pub fn zipapp(path: &Path) -> Tool {
        Tool {
            cmd: vec!["python3".into(), path.display().to_string()],
            zip: Some(path.to_path_buf()),
        }
    }

    /// The detector's command line.
    pub fn detector(&self) -> Vec<String> {
        let zip = self
            .zip
            .as_ref()
            .map(|z| z.display().to_string())
            .unwrap_or_default();
        vec![
            "python3".into(),
            "-I".into(),
            "-c".into(),
            DETECT_PY.into(),
            zip,
        ]
    }
}

pub fn user_copy() -> PathBuf {
    glib::user_data_dir().join("splash-downloads/yt-dlp")
}

/// Is `path` a zipapp (a shebang line, then a zip)? A yt-dlp installed by pip
/// is a small script instead, and cannot be copied or imported from.
pub fn is_zipapp(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 4096];
    let n = std::fs::File::open(path)
        .and_then(|mut f| f.read(&mut head))
        .unwrap_or(0);
    head[..n].starts_with(b"#!") && head[..n].windows(4).any(|w| w == b"PK\x03\x04")
}

fn tool(path: &Path) -> Tool {
    if is_zipapp(path) {
        Tool::zipapp(path)
    } else {
        Tool {
            cmd: vec![path.display().to_string()],
            zip: None,
        }
    }
}

fn modified(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p)
        .ok()
        .filter(|m| m.is_file())
        .and_then(|m| m.modified().ok())
}

/// Which yt-dlp to use: `SPLASH_YTDLP` (development), the newer of the
/// user's copy and the system's, else `yt-dlp` on PATH.
pub fn locate(env: Option<&str>, user: &Path, system: &Path) -> Option<Tool> {
    if let Some(e) = env.filter(|e| !e.is_empty()) {
        return Some(tool(Path::new(e)));
    }
    match (modified(user), modified(system)) {
        (Some(u), Some(s)) if u > s => return Some(tool(user)),
        (_, Some(_)) => return Some(tool(system)),
        (Some(_), None) => return Some(tool(user)),
        (None, None) => {}
    }
    glib::find_program_in_path("yt-dlp").map(|p| tool(&p))
}

/// One thing a page can be saved as.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Choice {
    /// `video`, `audio`, `file`, `page`, `page-html`
    pub id: String,
    pub label: String,
    /// the extension the file gets
    pub extension: String,
}

fn choice(id: &str, label: &str, extension: &str) -> Choice {
    Choice {
        id: id.into(),
        label: label.into(),
        extension: extension.into(),
    }
}

/// Extractors for lists, channels and searches: not one video.
fn is_list(extractor: &str) -> bool {
    [
        "Tab",
        "Playlist",
        "Channel",
        "User",
        "Search",
        "Album",
        "Feed",
        "Collection",
    ]
    .iter()
    .any(|s| extractor.ends_with(s))
}

/// What `url` can be saved as, given the extractor yt-dlp would use (None:
/// yt-dlp is not there). The first one is the suggestion.
pub fn choices(url: &str, extractor: Option<&str>) -> Vec<Choice> {
    let scheme = url
        .split_once(':')
        .map_or("", |(s, _)| s)
        .to_ascii_lowercase();
    if !["http", "https", "file"].contains(&scheme.as_str()) {
        return Vec::new();
    }
    // a file itself (a PDF, a picture, ...): only that
    let kind = crate::kind::Kind::of_url(url);
    if !matches!(kind, crate::kind::Kind::Page | crate::kind::Kind::Other) {
        let path = url.split(['?', '#']).next().unwrap_or("");
        let ext = path
            .rsplit_once('.')
            .map_or("", |(_, e)| e)
            .to_ascii_lowercase();
        return vec![choice("file", &format!("File (.{ext})"), &ext)];
    }
    let mut out = Vec::new();
    if extractor.is_some_and(|e| e != "Generic" && !is_list(e)) {
        out.push(choice("video", "Video", "mp4"));
        out.push(choice("audio", "Audio Only", "m4a"));
    }
    out.push(choice("page", "Web Page, Single File", "mhtml"));
    out.push(choice("page-html", "Web Page, HTML Only", "html"));
    out
}

/// yt-dlp's arguments to download `url` into `path` (whose extension yt-dlp
/// replaces with the real one).
pub fn download_args(
    audio: bool,
    quality: Quality,
    ffmpeg: bool,
    url: &str,
    path: &Path,
) -> Vec<String> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let stem = path
        .file_stem()
        .map_or_else(|| "download".into(), |s| s.to_string_lossy().into_owned());
    // % starts a field in yt-dlp's output template
    let stem = if stem == TITLE {
        stem
    } else {
        stem.replace('%', "%%")
    };
    let template = dir.join(format!("{stem}.%(ext)s"));
    let mut a: Vec<String> = [
        "--newline",
        "--progress",
        "--no-playlist",
        "--no-mtime",
        // YouTube's challenges (yt_dlp_ejs); /etc/yt-dlp.conf says so too
        "--js-runtimes",
        "quickjs",
        "--progress-template",
        "download:SPLASH-PROGRESS %(progress.downloaded_bytes)s %(progress.total_bytes)s %(progress.total_bytes_estimate)s %(progress.speed)s",
        "--print",
        "after_move:SPLASH-FILE %(filepath)s",
        "-o",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    a.push(template.display().to_string());
    if audio {
        a.extend(["-f".into(), "ba[ext=m4a]/ba/b".into()]);
    } else {
        if let Some(h) = quality.height() {
            a.extend(["-S".into(), format!("res:{h}")]);
        }
        if ffmpeg {
            a.extend([
                "-f".into(),
                "bv*+ba/b".into(),
                "--merge-output-format".into(),
                "mp4".into(),
            ]);
        } else {
            a.extend(["-f".into(), "b".into()]);
        }
    }
    a.push("--".into());
    a.push(url.into());
    a
}

/// A line of yt-dlp's output.
#[derive(Debug, PartialEq)]
pub enum Line {
    /// bytes so far, total (-1: not known), bytes a second (-1)
    Progress(i64, i64, i64),
    File(PathBuf),
    Error(String),
    Other,
}

pub fn parse_line(line: &str) -> Line {
    let line = line.trim_end();
    if let Some(rest) = line.strip_prefix("SPLASH-PROGRESS ") {
        let n: Vec<i64> = rest
            .split_whitespace()
            .map(|v| v.parse::<f64>().map_or(-1, |f| f as i64))
            .collect();
        if n.len() == 4 {
            let total = if n[1] > 0 { n[1] } else { n[2] };
            return Line::Progress(n[0].max(0), total, n[3]);
        }
    }
    if let Some(path) = line.strip_prefix("SPLASH-FILE ") {
        return Line::File(PathBuf::from(path));
    }
    if let Some(msg) = line.strip_prefix("ERROR: ") {
        // "[youtube] dQw4w9WgXcQ: Video unavailable" -> the message
        let msg = msg
            .strip_prefix('[')
            .and_then(|m| m.split_once("] "))
            .map_or(msg, |(_, m)| m);
        let msg = msg
            .split_once(": ")
            .filter(|(id, _)| !id.contains(' '))
            .map_or(msg, |(_, m)| m);
        return Line::Error(msg.to_string());
    }
    Line::Other
}

/// What yt-dlp leaves behind when it is stopped: `<stem>.*.part` and the
/// like, in `dir`.
pub fn partials(path: &Path) -> Vec<PathBuf> {
    let (Some(dir), Some(stem)) = (
        path.parent(),
        path.file_stem().map(|s| s.to_string_lossy().into_owned()),
    ) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            name.starts_with(&format!("{stem}."))
                && (name.ends_with(".part")
                    || name.ends_with(".ytdl")
                    || name.contains(".part-Frag")
                    || name.contains(".temp."))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_page_can_be() {
        let ids = |url: &str, e: Option<&str>| {
            choices(url, e)
                .into_iter()
                .map(|c| c.id)
                .collect::<Vec<_>>()
        };
        let yt = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        assert_eq!(
            ids(yt, Some("Youtube")),
            ["video", "audio", "page", "page-html"]
        );
        assert_eq!(
            ids(yt, None),
            ["page", "page-html"],
            "no yt-dlp: only the page"
        );
        assert_eq!(
            ids("https://example.com/", Some("Generic")),
            ["page", "page-html"]
        );
        assert_eq!(
            ids("https://www.youtube.com/@NASA", Some("YoutubeTab")),
            ["page", "page-html"]
        );
        assert_eq!(
            choices("https://example.com/paper.pdf?dl=1", Some("Generic")),
            vec![choice("file", "File (.pdf)", "pdf")]
        );
        assert!(choices("about:blank", None).is_empty());
    }

    #[test]
    fn command_lines() {
        let path = Path::new("/home/u/Videos/Never 100% Up.mp4");
        let a = download_args(false, Quality::P720, true, "https://y/watch?v=1", path);
        let at = |flag: &str| a.iter().position(|x| x == flag).map(|i| a[i + 1].as_str());
        assert_eq!(at("-o"), Some("/home/u/Videos/Never 100%% Up.%(ext)s"));
        assert_eq!(
            (at("-S"), at("-f"), at("--merge-output-format")),
            (Some("res:720"), Some("bv*+ba/b"), Some("mp4"))
        );
        assert_eq!(a.last().map(String::as_str), Some("https://y/watch?v=1"));
        assert_eq!(a[a.len() - 2], "--", "a URL is never an option");
        let no_ffmpeg = download_args(false, Quality::Best, false, "u", path);
        assert!(
            no_ffmpeg.windows(2).any(|w| w == ["-f", "b"])
                && !no_ffmpeg.contains(&"-S".to_string())
        );
        let titled = download_args(
            false,
            Quality::Best,
            true,
            "u",
            Path::new("/v/%(title)s.mp4"),
        );
        assert!(titled.contains(&"/v/%(title)s.%(ext)s".to_string()));
        let audio = download_args(true, Quality::P480, false, "u", path);
        assert!(audio.windows(2).any(|w| w == ["-f", "ba[ext=m4a]/ba/b"]));
    }

    #[test]
    fn output_lines() {
        assert_eq!(
            parse_line("SPLASH-PROGRESS 1024 4096 NA 512.5\n"),
            Line::Progress(1024, 4096, 512)
        );
        assert_eq!(
            parse_line("SPLASH-PROGRESS 1024 NA 9000.0 NA"),
            Line::Progress(1024, 9000, -1)
        );
        assert_eq!(
            parse_line("SPLASH-FILE /home/u/Videos/a.webm"),
            Line::File("/home/u/Videos/a.webm".into())
        );
        assert_eq!(
            parse_line("ERROR: [youtube] dQw4w9WgXcQ: Video unavailable"),
            Line::Error("Video unavailable".into())
        );
        assert_eq!(
            parse_line("ERROR: Unable to download webpage: HTTP Error 404"),
            Line::Error("Unable to download webpage: HTTP Error 404".into())
        );
        assert_eq!(parse_line("[youtube] Extracting URL"), Line::Other);
    }

    #[test]
    fn finding_it() {
        let dir = std::env::temp_dir().join(format!("splash-ytdlp-locate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (user, system) = (dir.join("user"), dir.join("system"));
        let zipapp = b"#!/usr/bin/python3\nPK\x03\x04rest of the zip";
        std::fs::write(&system, zipapp).unwrap();
        assert_eq!(
            locate(
                Some(&system.display().to_string()),
                &user,
                &dir.join("none")
            )
            .unwrap()
            .cmd,
            ["python3".to_string(), system.display().to_string()]
        );
        assert_eq!(
            locate(None, &user, &system).unwrap().zip.as_deref(),
            Some(system.as_path())
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&user, zipapp).unwrap();
        assert_eq!(
            locate(None, &user, &system).unwrap().zip.as_deref(),
            Some(user.as_path()),
            "the updated copy is newer"
        );
        // a pip-installed yt-dlp is a script: run it, do not import from it
        let script = dir.join("script");
        std::fs::write(
            &script,
            "#!/usr/bin/python3\nfrom yt_dlp import main\nmain()\n",
        )
        .unwrap();
        assert_eq!(
            locate(Some(&script.display().to_string()), &user, &system).unwrap(),
            Tool {
                cmd: vec![script.display().to_string()],
                zip: None
            }
        );
        assert_eq!(
            Tool::zipapp(&user).detector()[4],
            user.display().to_string()
        );
        // left-overs of a stopped download
        for f in [
            "a.f137.mp4.part",
            "a.mp4.ytdl",
            "a.f140.m4a.part-Frag3",
            "ab.part",
            "a.mp4",
        ] {
            std::fs::write(dir.join(f), "").unwrap();
        }
        let mut left: Vec<String> = partials(&dir.join("a.mp4"))
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            ["a.f137.mp4.part", "a.f140.m4a.part-Frag3", "a.mp4.ytdl"]
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
