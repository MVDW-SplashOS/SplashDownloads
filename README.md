# Downloads

SplashOS Downloads: the list of everything you download, the rules that say
where it goes, and the service the browser hands its downloads to. Written
in Rust with GTK 4 and libadwaita.

- **Any address**: the + button (`Ctrl+N`) takes a web address, a magnet
  link, or a `.torrent` or Metalink file, and shows what it can be saved as.
  A video site gives *Video* or *Audio Only* (yt-dlp, about 1800 sites). Any
  other address gives the file itself (*Archive*, *Document*, …, with its
  name and size from the server). A web page points you to the browser's
  `Ctrl+S`.
- **Torrents**: magnet links and `.torrent` files (on the web or on this
  computer) download with [librqbit](https://github.com/ikatson/rqbit), a
  BitTorrent client built into Downloads: no daemon, nothing else to
  install. A magnet link first gets the torrent's name and files from the
  people sharing it. A torrent with one file goes into the folder by itself;
  one with several gets a folder of its own. When it is complete, Downloads
  stops sharing it and the files stay. *Retry* carries on from what is
  there. Opening a magnet link or `.torrent` file anywhere (the browser,
  Files) opens it in New Download.
- **Usenet**: an NZB file (on the web or on this computer) downloads from
  your news server, which you set up in Settings → Apps → Downloads (its
  address, user name, password, and how many connections at once; the
  password field shows dots, and the values file is readable only by you).
  The articles come over several encrypted connections at once and are
  decoded (yEnc, each checked against its CRC32) into a folder named after
  the NZB. When articles are missing from the server, par2 repairs the
  files: Downloads fetches only as many recovery volumes as par2 says it
  needs. Archives (RAR, 7z, ZIP, in volumes too) are then unpacked with
  7-Zip, and the archives and par2 files are removed. A password for the
  archives comes from the NZB, or from its name as posters give it:
  `Name{{password}}.nzb`.
- **Parallel downloads from mirrors**: a big file (4 MB and up) whose server
  sends it in pieces downloads over several connections at once. With
  mirrors, the pieces come from all of them, so several slow mirrors make
  one fast download: a fast mirror simply takes more pieces. Downloads finds
  the mirrors itself (a server's `Link: rel=duplicate` headers, a Metalink
  file the server points to, or a `.meta4`/`.metalink` file you open). You
  can also add your own under *Mirrors*, or paste several addresses at once.
  Each mirror is checked first: it must have the same file (by size) and
  send pieces. A mirror that keeps failing is dropped, and the last pieces
  are raced so a slow mirror cannot hold up the end. With a SHA-256 (from
  Metalink or a `Digest` header) the file is checked when it is done.
- **Rules**: the first enabled rule that fits a download picks its folder,
  whether to ask where to save it, the video quality, and whether to open it
  when done. A rule fits by site (`youtube.com`, `*.example.com`) and by
  file type. Out of the box, videos go to `~/Videos`, music to `~/Music`,
  and everything else to `~/Downloads`.
- **The browser**: Surf (the browser) asks Downloads where a file goes, reports
  its progress here, and stops, pauses and goes on when you tell it to here.
  A download that failed or was cut off by closing the browser goes on from
  where it stopped with *Go On* (the browser must be open). Its `Ctrl+S` offers
  *Video* and *Audio Only* on video sites next to saving the page.
- Click a finished download to open it. A notification says when one ends.

SplashOS ships yt-dlp (`/usr/bin/yt-dlp`), ffmpeg (joins video and audio
streams), QuickJS and yt-dlp-ejs (YouTube's JavaScript challenges), and
par2cmdline and 7-Zip (`7zz`, for Usenet downloads) as packages of their
own. Downloads assumes they are there. *Update Video
Support* in the menu keeps a per-user copy of yt-dlp
(`~/.local/share/splash-downloads/yt-dlp`), because sites change faster than
the system. The newer of the two copies is used.

| File | What |
|------|------|
| `src/manager.rs` | the downloads, yt-dlp runs, the detector, file downloads |
| `src/address.rs` | what an address is, and what it can be saved as |
| `src/http.rs` | HTTP(S): what an address is, its mirrors, plain downloads |
| `src/parallel.rs` | one file in pieces, from several connections and mirrors |
| `src/metalink.rs` | Metalink files (RFC 5854, and the older v3) |
| `src/torrent.rs` | torrents, with librqbit in a tokio runtime of their own |
| `src/usenet.rs` | NZB downloads: the articles, par2 repair, unpacking |
| `src/nzb.rs`, `src/nntp.rs`, `src/yenc.rs` | NZB files, the news server (NNTP over TLS), yEnc |
| `src/ytdlp.rs` | yt-dlp: finding it, its command lines, its output |
| `src/rules.rs`, `src/jobs.rs`, `src/kind.rs` | rules, the history, file types |
| `src/service.rs` | the D-Bus interface |
| `src/gui.rs`, `src/newdl.rs` | the window, and New Download |

The rules are in `~/.config/splash-downloads/rules.json`, the history in
`~/.local/share/splash-downloads/history.json`.

## The D-Bus interface

`com.splashos.Downloads1` at `/com/splashos/Downloads`, on the bus name
`com.splashos.Downloads`. The bus starts Downloads for the first call. A
Flatpak app needs `--talk-name=com.splashos.Downloads`.

| | |
|---|---|
| `Detect(s url) → a(sss)` | what a page can be saved as: `(id, label, extension)`, the suggestion first. Ids: `video`, `audio` (Downloads fetches them), `file` (the address is a file), `page`, `page-html` (the caller saves the page) |
| `Plan(s url, s page_url, s file_name, s mime) → (s folder, b ask)` | where a download goes by the rules, and whether to show a save dialog |
| `Fetch(s url, s choice, s path) → s id` | Downloads fetches `video`, `audio` (yt-dlp), `file` (HTTP, from mirrors when it finds them) or `torrent` (a magnet link, or a `.torrent`'s address or path; into `path`'s folder) or `usenet` (an NZB's address or path; into the folder `path`) into `path`. For yt-dlp, a file name of `%(title)s.mp4` is named after the video |
| `Track(s url, s page_url, s path, x total) → s id` | the caller downloads a file itself and reports with `Progress` |
| `Progress(s id, x received, x total, x speed, s state)` | state: `running`, `paused`, `done`, `failed` (it can go on), `cancelled`; -1 for an unknown total |
| `Show()` | show the window |
| `org.freedesktop.Application.Open(as uris, a{sv})` | open magnet links, `.torrent`, NZB and Metalink files in New Download (the browser hands magnet links over this way) |
| signal `Cancel(s id)` | the user cancelled a tracked download: stop it |
| signal `Pause(s id)` | the user paused a tracked download |
| signal `Resume(s id, s url, s path, x total)` | go on with a paused or failed one from where it stopped (also one from an earlier run of the caller: the rest of `url` into `path`) |

## Building

```sh
cargo build --release
```

Needs GTK 4.12+ and libadwaita 1.5+ (on SplashOS:
[SplashAdwaita](https://github.com/MVDW-SplashOS/SplashAdwaita)). For
development without the SplashOS packages, `SPLASH_YTDLP=<path>` names a
yt-dlp, and `SPLASH_DOWNLOADS_DIR=<dir>` keeps the rules and history
elsewhere.

`packaging/` is the SplashBuilder recipe. It installs the binary, the
desktop file and the D-Bus service file. `.github/workflows/package.yml`
publishes the source tarball with the vendored crates as `v<version>`. For
`configuration/upstream-sources.yml`:

```yaml
splash_downloads:
  url: "https://github.com/MVDW-SplashOS/SplashDownloads/releases/download/v{VERSION}/splash_downloads-{VERSION}.tar.xz"
  subdir: true
```

## Tests

```sh
cargo test --lib
env -u WAYLAND_DISPLAY -u DISPLAY dbus-run-session -- xvfb-run -a cargo test --test gui
```

The GUI test runs the service and the window on a private session bus. It
covers the D-Bus calls, a yt-dlp download (a stand-in script), cancelling,
the Cancel signal, the rule editor, and New Download for a video site, a file
from a local server, a big file from three mirrors (one its server names,
one added by hand, one with another file that is left out), and a magnet
link from a seeder on 127.0.0.1, and an NZB from a news server on
127.0.0.1 (first without a server set up). The library tests post a
password-protected 7z in volumes with par2 files, lose an article, and
check that it is repaired (with only the recovery volumes it needs) and
unpacked; they need `7z` (or `7zz`) and `par2`. Without unsetting `WAYLAND_DISPLAY` its
windows would open on your own desktop. Everything runs offline: the
torrent tests turn off the DHT and trackers and name their seeder.

## License

GPL-3.0-or-later.
