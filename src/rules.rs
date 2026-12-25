//! Rules: where a download goes, whether to ask, which video quality. The
//! first enabled rule that fits decides; a download that fits none goes to
//! the Downloads folder without asking.
//!
//! Stored in `~/.config/splash-downloads/rules.json`.

use crate::kind::Kind;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Quality {
    #[default]
    #[serde(rename = "best")]
    Best,
    #[serde(rename = "1080")]
    P1080,
    #[serde(rename = "720")]
    P720,
    #[serde(rename = "480")]
    P480,
}

impl Quality {
    pub const ALL: [Quality; 4] = [Quality::Best, Quality::P1080, Quality::P720, Quality::P480];

    pub fn title(self) -> &'static str {
        match self {
            Quality::Best => "Best",
            Quality::P1080 => "1080p at most",
            Quality::P720 => "720p at most",
            Quality::P480 => "480p at most",
        }
    }

    /// The largest height, for yt-dlp's format sorting.
    pub fn height(self) -> Option<u32> {
        match self {
            Quality::Best => None,
            Quality::P1080 => Some(1080),
            Quality::P720 => Some(720),
            Quality::P480 => Some(480),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rule {
    pub name: String,
    pub enabled: bool,
    /// domains; a rule for `example.com` also fits `www.example.com`. Empty:
    /// every site
    pub sites: Vec<String>,
    /// empty: every kind
    pub kinds: Vec<Kind>,
    /// "" is the Downloads folder; `~/` is the home folder
    pub folder: String,
    /// show the save dialog (for a download from a page)
    pub ask: bool,
    pub quality: Quality,
    /// open the file when it is done
    pub open: bool,
}

impl Default for Rule {
    fn default() -> Self {
        Rule {
            name: String::new(),
            enabled: true,
            sites: Vec::new(),
            kinds: Vec::new(),
            folder: String::new(),
            ask: false,
            quality: Quality::Best,
            open: false,
        }
    }
}

/// The user's folders.
#[derive(Clone, Debug, PartialEq)]
pub struct Dirs {
    pub home: PathBuf,
    pub downloads: PathBuf,
    pub videos: PathBuf,
    pub music: PathBuf,
}

impl Dirs {
    pub fn user() -> Dirs {
        use glib::UserDirectory as U;
        let home = glib::home_dir();
        let special = |d, fallback: &str| {
            glib::user_special_dir(d)
                .filter(|p| p != &home)
                .unwrap_or_else(|| home.join(fallback))
        };
        Dirs {
            downloads: special(U::Downloads, "Downloads"),
            videos: special(U::Videos, "Videos"),
            music: special(U::Music, "Music"),
            home,
        }
    }

    /// A folder as rules store it: `~/...` below the home folder.
    pub fn short(&self, path: &Path) -> String {
        match path.strip_prefix(&self.home) {
            Ok(rest) if path != self.home => format!("~/{}", rest.display()),
            _ => path.display().to_string(),
        }
    }

    /// The folder a rule names.
    pub fn expand(&self, folder: &str) -> PathBuf {
        let folder = folder.trim();
        if folder.is_empty() {
            self.downloads.clone()
        } else if folder == "~" {
            self.home.clone()
        } else if let Some(rest) = folder.strip_prefix("~/") {
            self.home.join(rest)
        } else if folder.starts_with('/') {
            PathBuf::from(folder)
        } else {
            self.home.join(folder)
        }
    }
}

/// What the rules say about one download.
#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    pub folder: PathBuf,
    pub ask: bool,
    pub quality: Quality,
    pub open: bool,
    /// the name of the rule that fitted
    pub rule: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rules {
    pub rules: Vec<Rule>,
}

impl Rules {
    /// What a new user starts with.
    pub fn defaults(dirs: &Dirs) -> Rules {
        Rules {
            rules: vec![
                Rule {
                    name: "Videos".into(),
                    kinds: vec![Kind::Video],
                    folder: dirs.short(&dirs.videos),
                    ..Rule::default()
                },
                Rule {
                    name: "Music".into(),
                    kinds: vec![Kind::Audio],
                    folder: dirs.short(&dirs.music),
                    ..Rule::default()
                },
            ],
        }
    }

    /// The rules in `path`; the defaults when there is no file yet. A broken
    /// file is kept aside, not overwritten.
    pub fn load(path: &Path, dirs: &Dirs) -> Rules {
        match std::fs::read_to_string(path) {
            Err(_) => Rules::defaults(dirs),
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                eprintln!(
                    "splash-downloads: {}: {e}; using the default rules",
                    path.display()
                );
                let _ = std::fs::rename(path, path.with_extension("json.broken"));
                Rules::defaults(dirs)
            }),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        glib::file_set_contents(path, format!("{text}\n").as_bytes()).map_err(|e| e.to_string())
    }

    /// The first enabled rule that fits a download of `url` (from the page
    /// `page_url`, may be empty) of this kind.
    pub fn decide(&self, url: &str, page_url: &str, kind: Kind, dirs: &Dirs) -> Decision {
        let hosts: Vec<String> = [url, page_url].iter().filter_map(|u| host(u)).collect();
        let fits = |r: &&Rule| {
            r.enabled
                && (r.kinds.is_empty() || r.kinds.contains(&kind))
                && (r.sites.iter().all(|s| s.trim().is_empty())
                    || r.sites
                        .iter()
                        .any(|s| hosts.iter().any(|h| site_matches(s, h))))
        };
        match self.rules.iter().find(fits) {
            Some(r) => Decision {
                folder: dirs.expand(&r.folder),
                ask: r.ask,
                quality: r.quality,
                open: r.open,
                rule: Some(r.name.clone()),
            },
            None => Decision {
                folder: dirs.downloads.clone(),
                ask: false,
                quality: Quality::Best,
                open: false,
                rule: None,
            },
        }
    }
}

/// One line about a rule, for its row.
pub fn summary(r: &Rule, dirs: &Dirs) -> String {
    let what = if r.kinds.is_empty() {
        "Every file".to_string()
    } else {
        r.kinds
            .iter()
            .map(|k| k.title())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let sites: Vec<&str> = r
        .sites
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let from = if sites.is_empty() {
        String::new()
    } else {
        format!(" from {}", sites.join(", "))
    };
    let to = if r.ask {
        "ask where".to_string()
    } else {
        format!("to {}", dirs.short(&dirs.expand(&r.folder)))
    };
    format!("{what}{from}: {to}")
}

/// The host of a URL, lower case, without port and user.
pub fn host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if authority.starts_with('[') {
        authority.split(']').next()?.trim_start_matches('[')
    } else {
        authority.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// Does the site of a rule (`example.com`, `*.example.com`, `.example.com`)
/// fit this host?
pub fn site_matches(site: &str, host: &str) -> bool {
    let site = site
        .trim()
        .trim_start_matches("*.")
        .trim_start_matches('.')
        .to_ascii_lowercase();
    // a URL pasted as site counts with its host, also without the https://
    let site = if site.contains("://") {
        self::host(&site).unwrap_or_default()
    } else if site.matches(':').count() > 1 {
        site // IPv6
    } else {
        self::host(&format!("https://{site}")).unwrap_or_default()
    };
    !site.is_empty() && (host == site || host.ends_with(&format!(".{site}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs() -> Dirs {
        Dirs {
            home: "/home/u".into(),
            downloads: "/home/u/Downloads".into(),
            videos: "/home/u/Videos".into(),
            music: "/home/u/Music".into(),
        }
    }

    #[test]
    fn hosts_and_sites() {
        assert_eq!(
            host("https://www.YouTube.com/watch?v=1").as_deref(),
            Some("www.youtube.com")
        );
        assert_eq!(
            host("http://user:pw@example.com:8080/x").as_deref(),
            Some("example.com")
        );
        assert_eq!(host("http://[::1]:8080/").as_deref(), Some("::1"));
        assert_eq!(host("about:blank"), None);
        assert!(site_matches("youtube.com", "www.youtube.com"));
        assert!(site_matches("*.youtube.com", "m.youtube.com"));
        assert!(site_matches("https://github.com/x", "github.com"));
        // copied from the address bar, without the https://
        assert!(site_matches("github.com/", "github.com"));
        assert!(site_matches("GitHub.com/MVDW-SplashOS", "github.com"));
        assert!(site_matches("example.com:8080", "example.com"));
        assert!(!site_matches("tube.com", "youtube.com"));
        assert!(!site_matches("", "youtube.com"));
    }

    #[test]
    fn first_rule_that_fits() {
        let d = dirs();
        let mut rules = Rules::defaults(&d);
        assert_eq!(rules.rules[0].folder, "~/Videos");
        let yt = "https://www.youtube.com/watch?v=1";
        assert_eq!(
            rules.decide(yt, yt, Kind::Video, &d).folder,
            PathBuf::from("/home/u/Videos")
        );
        let other = rules.decide("https://example.com/a.zip", "", Kind::Archive, &d);
        assert_eq!(
            (other.folder, other.ask, other.rule),
            (PathBuf::from("/home/u/Downloads"), false, None)
        );

        // a rule for one site, before the others
        rules.rules.insert(
            0,
            Rule {
                name: "Talks".into(),
                sites: vec!["youtube.com".into()],
                kinds: vec![Kind::Video],
                folder: "~/Talks".into(),
                quality: Quality::P720,
                ..Rule::default()
            },
        );
        let talk = rules.decide(yt, yt, Kind::Video, &d);
        assert_eq!(
            (talk.folder, talk.quality, talk.rule.as_deref()),
            (PathBuf::from("/home/u/Talks"), Quality::P720, Some("Talks"))
        );
        // the page counts too: a file from a CDN, downloaded on the site
        assert_eq!(
            rules
                .decide("https://cdn.example/v.mp4", yt, Kind::Video, &d)
                .rule
                .as_deref(),
            Some("Talks")
        );
        assert_eq!(
            rules
                .decide("https://vimeo.com/1", "", Kind::Video, &d)
                .rule
                .as_deref(),
            Some("Videos")
        );
        // disabled rules do not count
        rules.rules[0].enabled = false;
        assert_eq!(
            rules.decide(yt, yt, Kind::Video, &d).rule.as_deref(),
            Some("Videos")
        );
    }

    #[test]
    fn folders() {
        let d = dirs();
        assert_eq!(d.expand(""), PathBuf::from("/home/u/Downloads"));
        assert_eq!(d.expand("~/A b"), PathBuf::from("/home/u/A b"));
        assert_eq!(d.expand("/mnt/x"), PathBuf::from("/mnt/x"));
        assert_eq!(d.expand("Apps"), PathBuf::from("/home/u/Apps"));
        assert_eq!(d.short(Path::new("/home/u/Videos")), "~/Videos");
        assert_eq!(d.short(Path::new("/mnt/x")), "/mnt/x");
        let r = Rule {
            name: "x".into(),
            sites: vec!["github.com".into()],
            kinds: vec![Kind::Program],
            ask: true,
            ..Rule::default()
        };
        assert_eq!(
            summary(&r, &d),
            "Apps and Installers from github.com: ask where"
        );
        assert_eq!(summary(&Rule::default(), &d), "Every file: to ~/Downloads");
    }

    #[test]
    fn storage() {
        let dir =
            std::env::temp_dir().join(format!("splash-downloads-rules-{}", std::process::id()));
        let path = dir.join("rules.json");
        let d = dirs();
        assert_eq!(Rules::load(&path, &d), Rules::defaults(&d));
        let mut r = Rules::defaults(&d);
        r.rules[0].quality = Quality::P1080;
        r.save(&path).unwrap();
        assert_eq!(Rules::load(&path, &d), r);
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("\"quality\": \"1080\""));
        std::fs::write(&path, "{nope").unwrap();
        assert_eq!(Rules::load(&path, &d), Rules::defaults(&d));
        assert!(
            path.with_extension("json.broken").exists(),
            "a broken file is kept"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
