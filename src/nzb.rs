//! NZB files: what a Usenet download is made of. Each file is posted as
//! numbered articles (segments), each with its message id; the NZB lists
//! them, and may carry a name and the archives' password in its `<head>`.

use quick_xml::events::Event;
use quick_xml::Reader;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Nzb {
    /// `<meta type="name">`, if any
    pub name: Option<String>,
    /// `<meta type="password">`: for the archives inside
    pub password: Option<String>,
    pub files: Vec<NzbFile>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NzbFile {
    pub subject: String,
    pub groups: Vec<String>,
    /// in order of their number
    pub segments: Vec<Segment>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub number: u32,
    /// the encoded article's size
    pub bytes: u64,
    /// without the angle brackets
    pub message_id: String,
}

impl Nzb {
    /// About how big it is (encoded articles: yEnc adds about 2 %).
    pub fn size(&self) -> i64 {
        self.files
            .iter()
            .flat_map(|f| &f.segments)
            .map(|s| s.bytes as i64)
            .sum::<i64>()
            * 100
            / 102
    }

    /// What it is called: its meta name, else the NZB file's own name.
    pub fn title(&self, file_name: &str) -> String {
        let stem = file_name
            .strip_suffix(".nzb")
            .or_else(|| file_name.strip_suffix(".NZB"))
            .unwrap_or(file_name);
        self.name
            .clone()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| stem.to_string())
    }
}

impl NzbFile {
    /// The file name in its subject: the part in quotes, as posters write
    /// it (`[01/10] - "show.part01.rar" yEnc (1/50)`), else the subject.
    pub fn name(&self) -> String {
        let s = &self.subject;
        if let Some(start) = s.find('"') {
            if let Some(len) = s[start + 1..].find('"') {
                let n = &s[start + 1..start + 1 + len];
                if !n.trim().is_empty() {
                    return n.to_string();
                }
            }
        }
        // `name.ext yEnc (1/50)`
        let s = s.split(" yEnc").next().unwrap_or(s);
        s.trim().to_string()
    }

    /// par2 files, whose blocks repair the others.
    pub fn is_par2(&self) -> bool {
        self.name().to_ascii_lowercase().ends_with(".par2")
    }
}

/// Its name and the archives' password. The password is the NZB's own, or
/// one in its file name as posters give it: `Name{{password}}.nzb`.
pub fn title_and_password(nzb: &Nzb, file_name: &str) -> (String, Option<String>) {
    let mut file = file_name.to_string();
    let mut password = None;
    if let Some(start) = file.find("{{") {
        if let Some(len) = file[start + 2..].find("}}") {
            password = Some(file[start + 2..start + 2 + len].to_string()).filter(|p| !p.is_empty());
            file.replace_range(start..start + 4 + len, "");
        }
    }
    let title = nzb.title(file.trim());
    let title = crate::http::safe_name(title.trim()).unwrap_or_else(|| "Usenet download".into());
    (title, nzb.password.clone().or(password))
}

/// Is this an NZB, by its type or name?
pub fn is_nzb(mime: &str, name: &str) -> bool {
    mime == "application/x-nzb" || name.to_ascii_lowercase().ends_with(".nzb")
}

pub fn parse(xml: &str) -> Result<Nzb, String> {
    let mut r = Reader::from_str(xml);
    r.config_mut().trim_text(true);
    let mut nzb = Nzb::default();
    // the element whose text comes next
    let mut current: Option<(String, Option<String>, u32, u64)> = None;
    loop {
        match r
            .read_event()
            .map_err(|e| format!("Not an NZB file: {e}"))?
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
                    "file" => nzb.files.push(NzbFile {
                        subject: attr("subject").unwrap_or_default(),
                        ..Default::default()
                    }),
                    "segment" => {
                        let n = attr("number").and_then(|n| n.parse().ok()).unwrap_or(0);
                        let b = attr("bytes").and_then(|n| n.parse().ok()).unwrap_or(0);
                        current = Some((tag, None, n, b));
                    }
                    "meta" => current = Some((tag, attr("type"), 0, 0)),
                    "group" => current = Some((tag, None, 0, 0)),
                    _ => current = None,
                }
            }
            Event::Text(t) => {
                let text = t.unescape().map_err(|e| e.to_string())?.trim().to_string();
                let Some((tag, kind, number, bytes)) = current.take() else {
                    continue;
                };
                match tag.as_str() {
                    "meta" => match kind.as_deref() {
                        Some("name") | Some("title") => nzb.name = nzb.name.take().or(Some(text)),
                        Some("password") => nzb.password = Some(text),
                        _ => {}
                    },
                    "group" => {
                        if let Some(f) = nzb.files.last_mut() {
                            f.groups.push(text);
                        }
                    }
                    "segment" => {
                        let id = text
                            .trim_start_matches('<')
                            .trim_end_matches('>')
                            .to_string();
                        if let Some(f) = nzb.files.last_mut() {
                            if !id.is_empty() && !id.contains(['\r', '\n', ' ']) {
                                f.segments.push(Segment {
                                    number,
                                    bytes,
                                    message_id: id,
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
            Event::End(_) => current = None,
            Event::Eof => break,
            _ => {}
        }
    }
    for f in &mut nzb.files {
        f.segments.sort_by_key(|s| s.number);
        f.segments.dedup_by_key(|s| s.number);
    }
    nzb.files.retain(|f| !f.segments.is_empty());
    if nzb.files.is_empty() {
        return Err("The NZB file lists no articles".into());
    }
    Ok(nzb)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub const SAMPLE: &str = r#"<?xml version="1.0" encoding="iso-8859-1" ?>
<!DOCTYPE nzb PUBLIC "-//newzBin//DTD NZB 1.1//EN" "http://www.newzbin.com/DTD/nzb/nzb-1.1.dtd">
<nzb xmlns="http://www.newzbin.com/DTD/2003/nzb">
 <head>
   <meta type="name">Holiday Films</meta>
   <meta type="password">s3cret</meta>
 </head>
 <file poster="Joe &lt;joe@example.com&gt;" date="1071674882" subject="[1/2] - &quot;films.part1.rar&quot; yEnc (1/2)">
   <groups><group>alt.binaries.example</group></groups>
   <segments>
     <segment bytes="102394" number="2">part2of2.abc@example.com</segment>
     <segment bytes="102394" number="1">&lt;part1of2.abc@example.com&gt;</segment>
   </segments>
 </file>
 <file poster="Joe" date="1071674882" subject="films.par2 yEnc (1/1)">
   <groups><group>alt.binaries.example</group></groups>
   <segments><segment bytes="4000" number="1">par.abc@example.com</segment></segments>
 </file>
 <file subject="empty"><groups/><segments/></file>
</nzb>"#;

    #[test]
    fn parsing() {
        let n = parse(SAMPLE).unwrap();
        assert_eq!(n.name.as_deref(), Some("Holiday Films"));
        assert_eq!(n.password.as_deref(), Some("s3cret"));
        assert_eq!(n.files.len(), 2, "the empty one is left out");
        let f = &n.files[0];
        assert_eq!(f.name(), "films.part1.rar");
        assert_eq!(f.groups, ["alt.binaries.example"]);
        assert_eq!(f.segments[0].message_id, "part1of2.abc@example.com");
        assert_eq!(f.segments[1].number, 2);
        assert_eq!(n.files[1].name(), "films.par2");
        assert!(n.files[1].is_par2() && !f.is_par2());
        assert_eq!(n.size(), (102394 * 2 + 4000) * 100 / 102);
        assert_eq!(n.title("x.nzb"), "Holiday Films");
        assert_eq!(Nzb::default().title("Some Show.nzb"), "Some Show");
        assert!(parse("<nzb/>").is_err());
        assert!(is_nzb("application/x-nzb", "get") && is_nzb("", "A.NZB"));
        let none = Nzb::default();
        assert_eq!(
            title_and_password(&none, "Films{{pa ss}}.nzb"),
            ("Films".into(), Some("pa ss".into()))
        );
        assert_eq!(title_and_password(&none, "a/b.nzb"), ("a_b".into(), None));
        assert_eq!(
            title_and_password(&n, "x{{y}}.nzb"),
            ("Holiday Films".into(), Some("s3cret".into()))
        );
    }
}
