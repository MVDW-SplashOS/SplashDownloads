//! Metalink (RFC 5854, `.meta4`, and the older v3 `.metalink`): one file,
//! the mirrors that have it, its size and its SHA-256. Mirror servers
//! (MirrorBrain, mirrorbits) point at one from a `Link: rel=describedby`
//! header; distributions publish them next to their images.

use quick_xml::events::Event;
use quick_xml::Reader;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MetaFile {
    pub name: String,
    /// -1: not given
    pub size: i64,
    /// lowercase hex
    pub sha256: Option<String>,
    /// best first (lowest priority number)
    pub urls: Vec<String>,
}

/// Is this a Metalink, by its type or name?
pub fn is_metalink(mime: &str, name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    mime.starts_with("application/metalink") || n.ends_with(".meta4") || n.ends_with(".metalink")
}

/// The files of a Metalink document (v4 or v3). Only http(s) mirrors.
pub fn parse(xml: &str) -> Result<Vec<MetaFile>, String> {
    let mut r = Reader::from_str(xml);
    r.config_mut().trim_text(true);
    let mut files: Vec<MetaFile> = Vec::new();
    let mut urls: Vec<(u32, String)> = Vec::new();
    // the element whose text comes next, and its attributes
    let mut current: Option<(String, Option<String>, u32)> = None;
    loop {
        match r
            .read_event()
            .map_err(|e| format!("Not a Metalink file: {e}"))?
        {
            Event::Start(e) => {
                let tag = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                let attr = |k: &str| {
                    e.attributes()
                        .flatten()
                        .find(|a| a.key.local_name().as_ref() == k.as_bytes())
                        .and_then(|a| a.unescape_value().ok())
                        .map(|v| v.into_owned())
                };
                match tag.as_str() {
                    "file" => {
                        urls.clear();
                        files.push(MetaFile {
                            name: attr("name").unwrap_or_default(),
                            size: -1,
                            ..Default::default()
                        });
                    }
                    "url" => {
                        // v4: priority (1 = best); v3: preference (100 = best)
                        let pri = attr("priority")
                            .and_then(|p| p.parse().ok())
                            .or_else(|| {
                                attr("preference")
                                    .and_then(|p| p.parse::<u32>().ok())
                                    .map(|p| 1000u32.saturating_sub(p))
                            })
                            .unwrap_or(999_999);
                        current = Some((tag, None, pri));
                    }
                    "hash" => current = Some((tag, attr("type"), 0)),
                    "size" => current = Some((tag, None, 0)),
                    _ => current = None,
                }
            }
            Event::Text(t) => {
                let text = t.unescape().map_err(|e| e.to_string())?.trim().to_string();
                let (Some((tag, kind, pri)), Some(file)) = (current.take(), files.last_mut())
                else {
                    continue;
                };
                match tag.as_str() {
                    "url" if text.starts_with("http://") || text.starts_with("https://") => {
                        urls.push((pri, text))
                    }
                    "size" => file.size = text.parse().unwrap_or(-1),
                    "hash"
                        if kind
                            .as_deref()
                            .is_some_and(|k| k.eq_ignore_ascii_case("sha-256")) =>
                    {
                        let h = text.to_ascii_lowercase();
                        if h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()) {
                            file.sha256 = Some(h);
                        }
                    }
                    _ => {}
                }
            }
            Event::End(e) => {
                if e.local_name().as_ref() == b"file" {
                    if let Some(f) = files.last_mut() {
                        urls.sort_by_key(|(p, _)| *p);
                        f.urls = urls.drain(..).map(|(_, u)| u).collect();
                    }
                }
                current = None;
            }
            Event::Eof => break,
            _ => {}
        }
    }
    files.retain(|f| !f.urls.is_empty());
    if files.is_empty() {
        return Err("The Metalink file names no mirrors".into());
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v4_and_v3() {
        let v4 = r#"<?xml version="1.0" encoding="UTF-8"?>
<metalink xmlns="urn:ietf:params:xml:ns:metalink">
  <file name="distro.iso">
    <size>3000000</size>
    <hash type="sha-1">ignored</hash>
    <hash type="sha-256">AB12000000000000000000000000000000000000000000000000000000000000</hash>
    <url location="de" priority="2">https://de.mirror.example/distro.iso</url>
    <url priority="1">http://main.example/distro.iso</url>
    <url priority="3">ftp://old.example/distro.iso</url>
    <metaurl mediatype="torrent">https://main.example/distro.iso.torrent</metaurl>
  </file>
</metalink>"#;
        let f = &parse(v4).unwrap()[0];
        assert_eq!(f.name, "distro.iso");
        assert_eq!(f.size, 3_000_000);
        assert_eq!(
            f.sha256.as_deref(),
            Some("ab12000000000000000000000000000000000000000000000000000000000000")
        );
        assert_eq!(
            f.urls,
            [
                "http://main.example/distro.iso",
                "https://de.mirror.example/distro.iso"
            ]
        );

        let v3 = r#"<metalink version="3.0" xmlns="http://www.metalinker.org/"><files><file name="a.tar.xz">
<size>10</size><resources><url type="http" preference="50">http://b/a.tar.xz</url><url type="http" preference="100">http://a/a.tar.xz</url></resources>
</file></files></metalink>"#;
        assert_eq!(
            parse(v3).unwrap()[0].urls,
            ["http://a/a.tar.xz", "http://b/a.tar.xz"]
        );
        assert!(parse("<metalink/>").is_err());
        assert!(parse("not xml <").is_err());
        assert!(
            is_metalink("application/metalink4+xml", "x")
                && is_metalink("", "Fedora.META4")
                && !is_metalink("text/xml", "a.xml")
        );
    }
}
