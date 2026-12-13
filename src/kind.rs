//! What kind of file a download is, from its name and MIME type. Rules match
//! on kinds, and the list shows an icon per kind.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Video,
    Audio,
    Image,
    Document,
    Archive,
    Program,
    /// a saved web page
    Page,
    Other,
}

const VIDEO: &[&str] = &[
    "mp4", "m4v", "mkv", "webm", "mov", "avi", "wmv", "flv", "mpg", "mpeg", "3gp", "ogv", "ts",
];
const AUDIO: &[&str] = &[
    "mp3", "m4a", "aac", "ogg", "oga", "opus", "flac", "wav", "wma", "alac", "aiff", "mka",
];
const IMAGE: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "avif", "svg", "bmp", "tif", "tiff", "heic", "ico", "jxl",
];
const DOCUMENT: &[&str] = &[
    "pdf", "txt", "md", "doc", "docx", "odt", "rtf", "xls", "xlsx", "ods", "csv", "ppt", "pptx",
    "odp", "epub", "tex",
];
const ARCHIVE: &[&str] = &[
    "zip", "tar", "gz", "tgz", "xz", "txz", "bz2", "zst", "7z", "rar", "iso", "img",
];
const PROGRAM: &[&str] = &[
    "flatpak",
    "flatpakref",
    "flatpakrepo",
    "appimage",
    "deb",
    "rpm",
    "exe",
    "msi",
    "dmg",
    "apk",
    "sh",
    "run",
];
const PAGE: &[&str] = &["html", "htm", "mhtml", "mht", "xhtml"];

impl Kind {
    pub const ALL: [Kind; 8] = [
        Kind::Video,
        Kind::Audio,
        Kind::Image,
        Kind::Document,
        Kind::Archive,
        Kind::Program,
        Kind::Page,
        Kind::Other,
    ];

    /// For lists of rules: "Videos", ...
    pub fn title(self) -> &'static str {
        match self {
            Kind::Video => "Videos",
            Kind::Audio => "Music and Audio",
            Kind::Image => "Pictures",
            Kind::Document => "Documents",
            Kind::Archive => "Archives and Disk Images",
            Kind::Program => "Apps and Installers",
            Kind::Page => "Web Pages",
            Kind::Other => "Other Files",
        }
    }

    /// One of them, in a sentence ("Save as: Archive").
    pub fn noun(self) -> &'static str {
        match self {
            Kind::Video => "Video",
            Kind::Audio => "Audio",
            Kind::Image => "Picture",
            Kind::Document => "Document",
            Kind::Archive => "Archive",
            Kind::Program => "App or Installer",
            Kind::Page => "Web Page",
            Kind::Other => "File",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Kind::Video => "video-x-generic-symbolic",
            Kind::Audio => "audio-x-generic-symbolic",
            Kind::Image => "image-x-generic-symbolic",
            Kind::Document => "x-office-document-symbolic",
            Kind::Archive => "package-x-generic-symbolic",
            Kind::Program => "application-x-executable-symbolic",
            Kind::Page => "text-html-symbolic",
            Kind::Other => "text-x-generic-symbolic",
        }
    }

    /// The kind of a file called `name` with this MIME type (either may be
    /// empty). The MIME type wins when it says something specific.
    pub fn of(name: &str, mime: &str) -> Kind {
        let mime = mime
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let by_mime = match mime.split('/').next().unwrap_or("") {
            "video" => Some(Kind::Video),
            "audio" => Some(Kind::Audio),
            "image" => Some(Kind::Image),
            _ => match mime.as_str() {
                "application/pdf"
                | "application/epub+zip"
                | "text/plain"
                | "text/csv"
                | "text/markdown" => Some(Kind::Document),
                "text/html"
                | "application/xhtml+xml"
                | "multipart/related"
                | "application/x-mimearchive" => Some(Kind::Page),
                "application/zip"
                | "application/x-tar"
                | "application/gzip"
                | "application/x-xz"
                | "application/zstd"
                | "application/x-7z-compressed"
                | "application/vnd.rar"
                | "application/x-iso9660-image" => Some(Kind::Archive),
                "application/vnd.flatpak"
                | "application/vnd.flatpak.ref"
                | "application/vnd.flatpak.repo"
                | "application/x-executable"
                | "application/vnd.debian.binary-package"
                | "application/x-rpm" => Some(Kind::Program),
                _ => None,
            },
        };
        by_mime.unwrap_or_else(|| Kind::of_name(name))
    }

    fn of_name(name: &str) -> Kind {
        let Some((_, ext)) = name.rsplit_once('.') else {
            return Kind::Other;
        };
        let ext = ext.to_ascii_lowercase();
        let ext = ext.as_str();
        [
            (VIDEO, Kind::Video),
            (AUDIO, Kind::Audio),
            (IMAGE, Kind::Image),
            (DOCUMENT, Kind::Document),
        ]
        .into_iter()
        .chain([
            (ARCHIVE, Kind::Archive),
            (PROGRAM, Kind::Program),
            (PAGE, Kind::Page),
        ])
        .find(|(exts, _)| exts.contains(&ext))
        .map_or(Kind::Other, |(_, k)| k)
    }

    /// The kind of the file a URL points at, from its path ("" for a page).
    pub fn of_url(url: &str) -> Kind {
        let path = url.split(['?', '#']).next().unwrap_or("");
        let path = path.split_once("://").map_or(path, |(_, rest)| {
            rest.split_once('/').map_or("", |(_, p)| p)
        });
        let last = path.rsplit('/').next().unwrap_or("");
        if last.is_empty() {
            Kind::Page
        } else {
            Kind::of_name(last)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(Kind::of("Holiday.MP4", ""), Kind::Video);
        assert_eq!(Kind::of("song.opus", ""), Kind::Audio);
        assert_eq!(
            Kind::of("report.pdf", "application/octet-stream"),
            Kind::Document
        );
        assert_eq!(Kind::of("download", "application/pdf"), Kind::Document);
        assert_eq!(Kind::of("x.bin", "video/mp4; codecs=avc1"), Kind::Video);
        assert_eq!(Kind::of("splashos.iso", ""), Kind::Archive);
        assert_eq!(Kind::of("com.example.App.flatpakref", ""), Kind::Program);
        assert_eq!(Kind::of("page.mhtml", ""), Kind::Page);
        assert_eq!(Kind::of("README", ""), Kind::Other);
    }

    #[test]
    fn kinds_of_urls() {
        assert_eq!(
            Kind::of_url("https://example.com/files/a.zip?x=1#y"),
            Kind::Archive
        );
        assert_eq!(Kind::of_url("https://example.com/"), Kind::Page);
        assert_eq!(Kind::of_url("https://example.com"), Kind::Page);
        assert_eq!(
            Kind::of_url("https://www.youtube.com/watch?v=x"),
            Kind::Other
        );
        assert_eq!(
            Kind::of_url("https://example.com/paper.pdf"),
            Kind::Document
        );
    }
}
