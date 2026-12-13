//! What the user pastes into "New Download", and what it can be saved as.
//!
//! Every kind of address has its own way of being fetched: web addresses by
//! yt-dlp (video sites) or plain HTTP (files). Magnet links are recognised
//! so the dialog can say so; fetching them comes later, as one more
//! [`Address`] kind and one more offer id, without changing the dialog.

use crate::http::Head;
use crate::kind::Kind;
use crate::ytdlp;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Address {
    /// http or https
    Web(String),
    /// magnet:?xt=urn:btih:…
    Magnet(String),
    /// a scheme Downloads does not know (ftp:, …)
    Unsupported(String),
}

impl Address {
    /// What the user typed, or None while it is not an address yet. A bare
    /// host ("example.com/file.zip") gets https://.
    pub fn parse(input: &str) -> Option<Address> {
        let s = input.trim();
        if s.is_empty() || s.contains(char::is_whitespace) {
            return None;
        }
        let lower = s.to_ascii_lowercase();
        if lower.starts_with("magnet:?") {
            return Some(Address::Magnet(s.to_string()));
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
            Address::Web(u) | Address::Magnet(u) | Address::Unsupported(u) => u,
        }
    }
}

/// One way to save an address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    /// video, audio (yt-dlp), file (HTTP)
    pub id: String,
    pub title: String,
    /// the line under the title
    pub detail: String,
    pub kind: Kind,
    /// the file name; for yt-dlp the video's title replaces [`ytdlp::TITLE`]
    pub name: String,
}

/// What the dialog shows for an address: the offers, or why there are none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inspection {
    pub url: String,
    pub offers: Vec<Offer>,
    pub note: Option<String>,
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
    head: Option<Result<Head, String>>,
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
    match head {
        Some(Ok(h))
            if h.mime.starts_with("text/html") || h.mime.starts_with("application/xhtml") =>
        {
            if offers.is_empty() {
                note = Some("This address is a web page. Open it in the Browser and press Ctrl+S to save it.".into());
            }
        }
        Some(Ok(h)) => {
            let kind = Kind::of(&h.name, &h.mime);
            let size = if h.size >= 0 {
                format!(" — {}", crate::jobs::size(h.size))
            } else {
                String::new()
            };
            offers.push(Offer {
                id: "file".into(),
                title: kind.noun().to_string(),
                detail: format!("{}{size}", h.name),
                kind,
                name: h.name,
            });
        }
        Some(Err(e)) if offers.is_empty() => note = Some(format!("Cannot reach this address: {e}")),
        _ => {}
    }
    Inspection {
        url: url.to_string(),
        offers,
        note,
    }
}

/// The offers for an address that needs no network to judge.
pub fn other_offers(address: &Address) -> Option<Inspection> {
    let note = match address {
        Address::Web(_) => return None,
        Address::Magnet(_) => "Torrents (magnet links) are not supported yet.".to_string(),
        Address::Unsupported(scheme) => format!("Downloads cannot fetch “{scheme}” addresses."),
    };
    Some(Inspection {
        url: address.url().to_string(),
        offers: Vec::new(),
        note: Some(note),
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
        for no in ["", "hello", "two words.com", "https://", ".com", "a."] {
            assert_eq!(Address::parse(no), None, "{no}");
        }
    }

    fn head(name: &str, mime: &str, size: i64) -> Option<Result<Head, String>> {
        Some(Ok(Head {
            url: "u".into(),
            name: name.into(),
            mime: mime.into(),
            size,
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

        assert!(other_offers(&Address::Magnet("magnet:?x".into()))
            .unwrap()
            .note
            .unwrap()
            .contains("not supported yet"));
        assert_eq!(
            other_offers(&Address::Unsupported("ftp:".into()))
                .unwrap()
                .note
                .as_deref(),
            Some("Downloads cannot fetch “ftp:” addresses.")
        );
    }
}
