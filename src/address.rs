//! What the user pastes into "New Download", and what it can be saved as.
//!
//! Every kind of address has its own way of being fetched, an offer id each:
//!
//!   video, audio  yt-dlp (video sites)
//!   file          HTTP; big files in pieces, from every mirror found (the
//!                 server's `Link` headers, a Metalink file, or more
//!                 addresses the user pasted after the first)
//!   torrent       librqbit: magnet links, .torrent files on the web or on
//!                 this computer
//!
//! A new kind of address is one more [`Address`] and offer id; the dialog
//! stays as it is.

use crate::http::{Found, MirrorCheck};
use crate::kind::Kind;
use crate::ytdlp;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Address {
    /// http or https
    Web(String),
    /// magnet:?xt=urn:btih:…
    Magnet(String),
    /// a .torrent file on this computer (an absolute path)
    TorrentFile(String),
    /// a Metalink file on this computer (an absolute path): one file and
    /// its mirrors
    MetalinkFile(String),
    /// an NZB file on this computer (an absolute path): a Usenet download
    NzbFile(String),
    /// a scheme Downloads does not know (ftp:, …)
    Unsupported(String),
}

impl Address {
    /// What the user typed, or None while it is not an address yet. A bare
    /// host ("example.com/file.zip") gets https://.
    pub fn parse(input: &str) -> Option<Address> {
        let s = input.trim();
        // a path on this computer may hold spaces; an address may not
        if s.is_empty() || (s.contains(char::is_whitespace) && !s.starts_with('/')) {
            return None;
        }
        let lower = s.to_ascii_lowercase();
        if lower.starts_with("magnet:?") {
            return Some(Address::Magnet(s.to_string()));
        }
        let local = s
            .strip_prefix("file://")
            .map(crate::http::percent_decode)
            .or_else(|| s.starts_with('/').then(|| s.to_string()));
        if let Some(path) = local {
            let l = path.to_ascii_lowercase();
            return if l.ends_with(".torrent") {
                Some(Address::TorrentFile(path))
            } else if l.ends_with(".meta4") || l.ends_with(".metalink") {
                Some(Address::MetalinkFile(path))
            } else if l.ends_with(".nzb") {
                Some(Address::NzbFile(path))
            } else {
                None
            };
        }
        if let Some((scheme, rest)) = s.split_once("://") {
            if rest.is_empty() {
                return None;
            }
            return Some(match scheme.to_ascii_lowercase().as_str() {
                "http" | "https" => Address::Web(s.to_string()),
                other => Address::Unsupported(format!("{other}:")),
            });
        }
        // a host: a dot, and letters around it
        let host = s.split(['/', '?', '#']).next().unwrap_or("");
        let host = host.split(':').next().unwrap_or("");
        let ok = host.contains('.')
            && !host.starts_with('.')
            && !host.ends_with('.')
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
        ok.then(|| Address::Web(format!("https://{s}")))
    }

    pub fn url(&self) -> &str {
        match self {
            Address::Web(u)
            | Address::Magnet(u)
            | Address::TorrentFile(u)
            | Address::MetalinkFile(u)
            | Address::NzbFile(u)
            | Address::Unsupported(u) => u,
        }
    }
}

/// One way to save an address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    /// video, audio (yt-dlp), file (HTTP), torrent, usenet
    pub id: String,
    pub title: String,
    /// the line under the title
    pub detail: String,
    pub kind: Kind,
    /// the file name; for yt-dlp the video's title replaces [`ytdlp::TITLE`]
    pub name: String,
}

/// What the dialog shows for an address: the offers, or why there are none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inspection {
    pub url: String,
    pub offers: Vec<Offer>,
    pub note: Option<String>,
    /// other places with the same file (the server's and the user's), and
    /// whether each can be used
    pub mirrors: Vec<MirrorCheck>,
}

/// Several addresses, one after the other (a list of mirrors pasted at
/// once): the first, and the others as its mirrors. Only web addresses
/// have mirrors.
pub fn parse_many(input: &str) -> Option<(Address, Vec<String>)> {
    if input.trim().starts_with('/') {
        return Some((Address::parse(input)?, Vec::new()));
    }
    let mut words = input.split_whitespace();
    let first = Address::parse(words.next()?)?;
    let mut mirrors = Vec::new();
    for w in words {
        match (&first, Address::parse(w)?) {
            (Address::Web(_), Address::Web(m)) => mirrors.push(m),
            _ => return None,
        }
    }
    Some((first, mirrors))
}

fn torrent_offer(name: &str, size: i64, files: usize, detail: Option<String>) -> Offer {
    let what = match files {
        0 | 1 => String::new(),
        n => format!(", {n} files"),
    };
    let size = if size >= 0 {
        format!(" — {}", crate::jobs::size(size))
    } else {
        String::new()
    };
    Offer {
        id: "torrent".into(),
        title: "Torrent".into(),
        detail: detail.unwrap_or_else(|| format!("{name}{size}{what}, from the people sharing it")),
        kind: if files > 1 {
            Kind::Other
        } else {
            Kind::of(name, "")
        },
        name: name.into(),
    }
}

/// What an NZB downloads: (its name, about how big, how many files).
pub fn usenet_offer(name: &str, size: i64, files: usize) -> Offer {
    Offer {
        id: "usenet".into(),
        title: "Usenet".into(),
        detail: format!(
            "{name} — {}, {files} file{} from your news server",
            crate::jobs::size(size),
            if files == 1 { "" } else { "s" }
        ),
        kind: Kind::Other,
        name: name.into(),
    }
}

/// The offer for an NZB's contents.
pub fn nzb_offer(nzb: &crate::nzb::Nzb, file_name: &str) -> Offer {
    let (title, _) = crate::nzb::title_and_password(nzb, file_name);
    let files = nzb.files.iter().filter(|f| !f.is_par2()).count();
    usenet_offer(&title, nzb.size(), files)
}

fn host(url: &str) -> String {
    let h = crate::rules::host(url).unwrap_or_default();
    h.strip_prefix("www.").map(str::to_string).unwrap_or(h)
}

/// Can yt-dlp take this page apart? (Its extractor for the address.)
pub fn is_video_site(extractor: Option<&str>) -> bool {
    !ytdlp::choices("https://x/", extractor)
        .iter()
        .all(|c| c.id != "video")
}

/// The offers for a web address, from yt-dlp's extractor and (for other
/// sites) what the server says.
pub fn web_offers(
    url: &str,
    extractor: Option<&str>,
    found: Option<Result<Found, String>>,
) -> Inspection {
    let mut offers = Vec::new();
    let site = host(url);
    if is_video_site(extractor) {
        offers.push(Offer {
            id: "video".into(),
            title: "Video".into(),
            detail: format!("From {site}, named after the video"),
            kind: Kind::Video,
            name: format!("{}.mp4", ytdlp::TITLE),
        });
        offers.push(Offer {
            id: "audio".into(),
            title: "Audio Only".into(),
            detail: "The sound track, without the picture".into(),
            kind: Kind::Audio,
            name: format!("{}.m4a", ytdlp::TITLE),
        });
    }
    let mut note = None;
    let mut mirrors = Vec::new();
    match found {
        Some(Ok(Found { head: h, .. }))
            if h.mime.starts_with("text/html") || h.mime.starts_with("application/xhtml") =>
        {
            if offers.is_empty() {
                note = Some("This address is a web page. Open it in the Browser and press Ctrl+S to save it.".into());
            }
        }
        Some(Ok(f)) => {
            if let Some(t) = &f.torrent {
                offers.push(torrent_offer(&t.name, t.size, t.files, None));
            }
            if let Some(n) = &f.nzb {
                offers.push(nzb_offer(n, &f.head.name));
            }
            let h = &f.head;
            let kind = Kind::of(&h.name, &h.mime);
            let mut detail = h.name.clone();
            if h.size >= 0 {
                detail.push_str(&format!(" — {}", crate::jobs::size(h.size)));
            }
            if f.parallel() {
                match f.usable().len() {
                    0 => detail.push_str(&format!(
                        ", in {} parts at once",
                        crate::parallel::SINGLE_SOURCE_CONNECTIONS
                    )),
                    n => detail.push_str(&format!(", from {} places at once", n + 1)),
                }
            }
            if h.sha256.is_some() {
                detail.push_str(", checked when done");
            }
            offers.push(Offer {
                id: "file".into(),
                title: if f.torrent.is_some() {
                    "Torrent File".into()
                } else if f.nzb.is_some() {
                    "NZB File".into()
                } else {
                    kind.noun().to_string()
                },
                detail,
                kind,
                name: h.name.clone(),
            });
            mirrors = f.mirrors;
        }
        Some(Err(e)) if offers.is_empty() => note = Some(format!("Cannot reach this address: {e}")),
        _ => {}
    }
    Inspection {
        url: url.to_string(),
        offers,
        note,
        mirrors,
    }
}

/// The offers for an address that needs no network to judge.
pub fn other_offers(address: &Address) -> Option<Inspection> {
    let (offers, note) = match address {
        Address::Web(_) | Address::MetalinkFile(_) => return None,
        Address::Magnet(m) => {
            let detail = match crate::torrent::magnet_name(m) {
                Some(n) => format!("{n}, from the people sharing it"),
                None => "Its name and size come from the people sharing it".into(),
            };
            let name = crate::torrent::magnet_name(m).unwrap_or_else(|| "Torrent".into());
            (vec![torrent_offer(&name, -1, 0, Some(detail))], None)
        }
        Address::TorrentFile(path) => match std::fs::read(path)
            .map_err(|e| e.to_string())
            .and_then(|b| crate::torrent::details_of_file(&b))
        {
            Ok(t) => (vec![torrent_offer(&t.name, t.size, t.files, None)], None),
            Err(e) => (Vec::new(), Some(format!("Cannot read this torrent: {e}"))),
        },
        Address::NzbFile(path) => match crate::usenet::read_nzb(path) {
            Ok((n, name)) => (vec![nzb_offer(&n, &name)], None),
            Err(e) => (Vec::new(), Some(e)),
        },
        Address::Unsupported(scheme) => (
            Vec::new(),
            Some(format!("Downloads cannot fetch “{scheme}” addresses.")),
        ),
    };
    Some(Inspection {
        url: address.url().to_string(),
        offers,
        note,
        mirrors: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        let web = |s: &str| Some(Address::Web(s.to_string()));
        assert_eq!(
            Address::parse(" https://example.com/a.zip "),
            web("https://example.com/a.zip")
        );
        assert_eq!(
            Address::parse("example.com/a.zip"),
            web("https://example.com/a.zip")
        );
        assert_eq!(
            Address::parse("www.youtube.com/watch?v=x"),
            web("https://www.youtube.com/watch?v=x")
        );
        assert_eq!(
            Address::parse("magnet:?xt=urn:btih:abc&dn=x"),
            Some(Address::Magnet("magnet:?xt=urn:btih:abc&dn=x".into()))
        );
        assert_eq!(
            Address::parse("ftp://host/x"),
            Some(Address::Unsupported("ftp:".into()))
        );
        for no in [
            "",
            "hello",
            "two words.com",
            "https://",
            ".com",
            "a.",
            "/home/x.txt",
        ] {
            assert_eq!(Address::parse(no), None, "{no}");
        }
        assert_eq!(
            Address::parse("file:///home/a%20b/x.torrent"),
            Some(Address::TorrentFile("/home/a b/x.torrent".into()))
        );
        assert_eq!(
            Address::parse("/home/x/Fedora.meta4"),
            Some(Address::MetalinkFile("/home/x/Fedora.meta4".into()))
        );
        assert_eq!(
            parse_many("/home/x/My Photos.torrent\n"),
            Some((
                Address::TorrentFile("/home/x/My Photos.torrent".into()),
                Vec::new()
            ))
        );
        assert_eq!(Address::parse("/home/x/My Notes.txt"), None);
        assert_eq!(
            Address::parse("file:///home/x/Show%7B%7Bpw%7D%7D.NZB"),
            Some(Address::NzbFile("/home/x/Show{{pw}}.NZB".into()))
        );
        assert_eq!(
            parse_many(" https://a/x.iso\nhttps://b/x.iso  c.org/x.iso"),
            Some((
                Address::Web("https://a/x.iso".into()),
                vec!["https://b/x.iso".into(), "https://c.org/x.iso".into()]
            ))
        );
        assert_eq!(parse_many("https://a/x.iso hello"), None);
        assert_eq!(parse_many("magnet:?xt=1 https://b/"), None);
    }

    fn head(name: &str, mime: &str, size: i64) -> Option<Result<Found, String>> {
        let head = crate::http::Head {
            url: "u".into(),
            name: name.into(),
            mime: mime.into(),
            size,
            ..Default::default()
        };
        Some(Ok(Found {
            head,
            ..Default::default()
        }))
    }

    #[test]
    fn offers() {
        let ids = |i: &Inspection| i.offers.iter().map(|o| o.id.clone()).collect::<Vec<_>>();
        let yt = web_offers("https://www.youtube.com/watch?v=x", Some("Youtube"), None);
        assert_eq!(ids(&yt), ["video", "audio"]);
        assert_eq!(
            yt.offers[0].detail,
            "From youtube.com, named after the video"
        );
        assert_eq!(yt.offers[0].name, "%(title)s.mp4");

        let zip = web_offers(
            "https://example.com/get",
            Some("Generic"),
            head("big.zip", "application/zip", 3_000_000),
        );
        assert_eq!(ids(&zip), ["file"]);
        assert_eq!(
            (zip.offers[0].title.as_str(), zip.offers[0].detail.as_str()),
            ("Archive", "big.zip — 3.0 MB")
        );
        assert_eq!(zip.offers[0].kind, Kind::Archive);

        let page = web_offers(
            "https://example.com/",
            Some("Generic"),
            head("index", "text/html; charset=utf-8", -1),
        );
        assert!(page.offers.is_empty());
        assert!(page.note.unwrap().contains("Ctrl+S"));

        let down = web_offers(
            "https://nowhere.example/",
            None,
            Some(Err("no such host".into())),
        );
        assert_eq!(
            down.note.as_deref(),
            Some("Cannot reach this address: no such host")
        );

        // big, in pieces, with mirrors and a checksum
        let mut f = head("distro.iso", "application/octet-stream", 3_000_000_000)
            .unwrap()
            .unwrap();
        f.head.ranges = true;
        f.head.sha256 = Some("ab".into());
        let iso = web_offers("https://example.com/distro.iso", None, Some(Ok(f.clone())));
        assert_eq!(
            iso.offers[0].detail,
            "distro.iso — 3.00 GB, in 4 parts at once, checked when done"
        );
        f.mirrors = vec![
            ("https://m1/".into(), Ok(())),
            ("https://m2/".into(), Err("Another file".into())),
            ("https://m3/".into(), Ok(())),
        ];
        let iso = web_offers("https://example.com/distro.iso", None, Some(Ok(f)));
        assert!(iso.offers[0].detail.contains("from 3 places at once"));
        assert_eq!(iso.mirrors.len(), 3);

        // a .torrent on the web: its contents, or the file itself
        let mut f = head("distro.torrent", "application/x-bittorrent", 30_000)
            .unwrap()
            .unwrap();
        f.torrent = Some(crate::torrent::Details {
            name: "distro".into(),
            size: 2_000_000,
            files: 3,
        });
        let t = web_offers("https://example.com/distro.torrent", None, Some(Ok(f)));
        assert_eq!(ids(&t), ["torrent", "file"]);
        assert_eq!(
            t.offers[0].detail,
            "distro — 2.0 MB, 3 files, from the people sharing it"
        );
        assert_eq!(
            (t.offers[0].kind, t.offers[1].title.as_str()),
            (Kind::Other, "Torrent File")
        );

        let m = other_offers(&Address::Magnet(
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Big%20Movie.mkv"
                .into(),
        ))
        .unwrap();
        assert_eq!(ids(&m), ["torrent"]);
        assert_eq!(
            (m.offers[0].name.as_str(), m.offers[0].kind),
            ("Big Movie.mkv", Kind::Video)
        );
        assert_eq!(
            m.offers[0].detail,
            "Big Movie.mkv, from the people sharing it"
        );
        let bad = other_offers(&Address::TorrentFile("/nonexistent/x.torrent".into())).unwrap();
        assert!(bad.offers.is_empty() && bad.note.unwrap().starts_with("Cannot read this torrent"));
        assert_eq!(
            other_offers(&Address::Unsupported("ftp:".into()))
                .unwrap()
                .note
                .as_deref(),
            Some("Downloads cannot fetch “ftp:” addresses.")
        );
    }
}
