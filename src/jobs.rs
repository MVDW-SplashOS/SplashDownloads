//! The downloads: what is running and what was downloaded before.
//!
//! Stored in `~/.local/share/splash-downloads/history.json` (the last 200).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const KEEP: usize = 200;

/// Who downloads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// the browser downloads it and reports how far it is
    Browser,
    /// yt-dlp, the video
    Video,
    /// yt-dlp, only the audio
    Audio,
    /// a file Downloads fetches itself (HTTP), maybe from several mirrors
    File,
    /// a magnet link or .torrent (librqbit)
    Torrent,
    /// an NZB: articles from the news server (usenet.rs)
    Usenet,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Running,
    /// a browser download the user paused
    Paused,
    Done,
    Failed,
    Cancelled,
}

impl State {
    pub fn parse(s: &str) -> Option<State> {
        Some(match s {
            "running" => State::Running,
            "paused" => State::Paused,
            "done" => State::Done,
            "failed" => State::Failed,
            "cancelled" => State::Cancelled,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub source: Source,
    pub url: String,
    pub page_url: String,
    /// where it goes; yt-dlp may change the extension when it is done
    pub path: PathBuf,
    pub received: i64,
    /// -1: not known
    pub total: i64,
    /// bytes a second, while running
    #[serde(skip)]
    pub speed: i64,
    pub state: State,
    pub error: String,
    /// unix seconds
    pub started: i64,
    pub open_when_done: bool,
    /// more addresses of the same file, from the user (File)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mirrors: Vec<String>,
    /// what it comes from right now: mirrors (File) or peers (Torrent)
    #[serde(skip)]
    pub sources: usize,
    /// checking the checksum, or a torrent getting its details
    #[serde(skip)]
    pub preparing: bool,
    /// what it is doing after downloading (Usenet: repairing, unpacking)
    #[serde(skip)]
    pub stage: String,
}

impl Job {
    pub fn new(id: String, source: Source, url: &str, page_url: &str, path: PathBuf) -> Job {
        Job {
            id,
            source,
            url: url.into(),
            page_url: page_url.into(),
            path,
            received: 0,
            total: -1,
            speed: 0,
            state: State::Running,
            error: String::new(),
            started: glib::real_time() / 1_000_000,
            open_when_done: false,
            mirrors: Vec::new(),
            sources: 0,
            preparing: false,
            stage: String::new(),
        }
    }

    pub fn name(&self) -> String {
        self.path
            .file_name()
            .map_or_else(|| self.url.clone(), |n| n.to_string_lossy().into_owned())
    }

    /// The line under the name.
    pub fn status(&self) -> String {
        match self.state {
            State::Running if !self.stage.is_empty() => self.stage.clone(),
            State::Running if self.preparing => match self.source {
                Source::Torrent => "Getting the torrent’s details…".into(),
                Source::Usenet => "Reading the NZB file…".into(),
                _ => "Checking the file…".into(),
            },
            State::Running => {
                let mut s = if self.total > 0 {
                    format!("{} of {}", size(self.received), size(self.total))
                } else if self.received > 0 {
                    size(self.received)
                } else {
                    "Starting…".into()
                };
                if self.speed > 0 {
                    s.push_str(&format!(" — {}/s", size(self.speed)));
                    match (self.source, self.sources) {
                        (Source::File, n) if n > 1 => s.push_str(&format!(" from {n} mirrors")),
                        (Source::Torrent, 1) => s.push_str(" from 1 peer"),
                        (Source::Torrent, n) if n > 1 => s.push_str(&format!(" from {n} peers")),
                        (Source::Usenet, n) if n > 0 => {
                            s.push_str(&format!(" over {n} connections"))
                        }
                        _ => {}
                    }
                    if self.total > self.received {
                        s.push_str(&format!(
                            ", {} left",
                            duration((self.total - self.received) / self.speed.max(1))
                        ));
                    }
                }
                s
            }
            State::Paused => {
                let done = if self.total > 0 {
                    format!("{} of {}", size(self.received), size(self.total))
                } else {
                    size(self.received)
                };
                format!("Paused — {done}")
            }
            State::Done => format!("Done — {}", size(self.total.max(self.received))),
            State::Failed if self.error.is_empty() => "Failed".into(),
            State::Failed => format!("Failed: {}", self.error),
            State::Cancelled => "Cancelled".into(),
        }
    }

    /// 0..1, or None when the size is not known.
    pub fn fraction(&self) -> Option<f64> {
        (self.total > 0).then(|| (self.received as f64 / self.total as f64).clamp(0.0, 1.0))
    }
}

pub fn size(bytes: i64) -> String {
    let b = bytes.max(0) as f64;
    if b < 1000.0 {
        format!("{} bytes", bytes.max(0))
    } else if b < 1e6 {
        format!("{:.0} kB", b / 1e3)
    } else if b < 1e9 {
        format!("{:.1} MB", b / 1e6)
    } else {
        format!("{:.2} GB", b / 1e9)
    }
}

pub fn duration(seconds: i64) -> String {
    match seconds.max(0) {
        s if s < 60 => format!("{s} s"),
        s if s < 3600 => format!("{} min", (s + 30) / 60),
        s => format!("{} h {} min", s / 3600, (s % 3600) / 60),
    }
}

/// The list, newest first.
#[derive(Debug, Default)]
pub struct History {
    pub path: PathBuf,
    pub jobs: Vec<Job>,
}

impl History {
    /// What was there before. Downloads that were running when the manager
    /// stopped did not finish.
    pub fn load(path: &Path) -> History {
        let mut jobs: Vec<Job> = std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        for j in &mut jobs {
            if j.state == State::Running {
                j.state = State::Failed;
                j.error = "Interrupted".into();
            }
        }
        History {
            path: path.to_path_buf(),
            jobs,
        }
    }

    pub fn save(&self) {
        let keep = &self.jobs[..self.jobs.len().min(KEEP)];
        let result = (|| -> Result<(), String> {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            let text = serde_json::to_string(keep).map_err(|e| e.to_string())?;
            glib::file_set_contents(&self.path, text.as_bytes()).map_err(|e| e.to_string())
        })();
        if let Err(e) = result {
            eprintln!("splash-downloads: {}: {e}", self.path.display());
        }
    }

    pub fn get(&self, id: &str) -> Option<&Job> {
        self.jobs.iter().find(|j| j.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Job> {
        self.jobs.iter_mut().find(|j| j.id == id)
    }

    pub fn add(&mut self, job: Job) {
        self.jobs.insert(0, job);
        self.jobs.truncate(KEEP);
    }

    /// Remove what is not running any more.
    pub fn clear_finished(&mut self) {
        self.jobs.retain(|j| j.state == State::Running);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_lines() {
        let mut j = Job::new(
            "1".into(),
            Source::Video,
            "https://x/",
            "",
            "/tmp/a b.mp4".into(),
        );
        assert_eq!(j.name(), "a b.mp4");
        assert_eq!(j.status(), "Starting…");
        j.received = 12_300_000;
        j.total = 40_100_000;
        j.speed = 2_000_000;
        assert_eq!(j.status(), "12.3 MB of 40.1 MB — 2.0 MB/s, 13 s left");
        j.source = Source::File;
        j.sources = 3;
        assert_eq!(
            j.status(),
            "12.3 MB of 40.1 MB — 2.0 MB/s from 3 mirrors, 13 s left"
        );
        j.source = Source::Torrent;
        assert_eq!(
            j.status(),
            "12.3 MB of 40.1 MB — 2.0 MB/s from 3 peers, 13 s left"
        );
        j.preparing = true;
        assert_eq!(j.status(), "Getting the torrent’s details…");
        j.preparing = false;
        assert!((j.fraction().unwrap() - 0.3067).abs() < 0.001);
        j.total = -1;
        assert_eq!(j.fraction(), None);
        j.state = State::Done;
        assert_eq!(j.status(), "Done — 12.3 MB");
        j.state = State::Failed;
        j.error = "HTTP 403".into();
        assert_eq!(j.status(), "Failed: HTTP 403");
        assert_eq!(duration(125), "2 min");
        assert_eq!(duration(3725), "1 h 2 min");
        assert_eq!(size(999), "999 bytes");
    }

    #[test]
    fn history() {
        let path = std::env::temp_dir().join(format!(
            "splash-downloads-history-{}/h.json",
            std::process::id()
        ));
        let mut h = History::load(&path);
        assert!(h.jobs.is_empty());
        h.add(Job::new(
            "a".into(),
            Source::Browser,
            "u",
            "",
            "/tmp/a".into(),
        ));
        let mut done = Job::new("b".into(), Source::Video, "u", "", "/tmp/b".into());
        done.state = State::Done;
        h.add(done);
        h.save();
        let h2 = History::load(&path);
        assert_eq!(
            h2.jobs.iter().map(|j| j.id.as_str()).collect::<Vec<_>>(),
            ["b", "a"]
        );
        assert_eq!(
            (
                h2.get("a").unwrap().state,
                h2.get("a").unwrap().error.as_str()
            ),
            (State::Failed, "Interrupted")
        );
        h.clear_finished();
        assert_eq!(h.jobs.len(), 1);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
