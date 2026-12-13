# Downloads

SplashOS Downloads: the list of everything you download, the rules that say
where it goes, and the service the browser hands its downloads to. Written
in Rust with GTK 4 and libadwaita.

- **Any address**: the + button (`Ctrl+N`) takes a web address or a magnet
  link and shows what it can be saved as. A video site gives *Video* or
  *Audio Only* (yt-dlp, about 1800 sites). Any other address gives the file
  itself (*Archive*, *Document*, …, with its name and size from the
  server). A web page points you to the browser's `Ctrl+S`. Magnet links are
  recognised, but torrents are not supported yet.
- **Rules**: the first enabled rule that fits a download picks its folder,
  whether to ask where to save it, the video quality, and whether to open it
  when done. A rule fits by site (`youtube.com`, `*.example.com`) and by
  file type. Out of the box, videos go to `~/Videos`, music to `~/Music`,
  and everything else to `~/Downloads`.
- **The browser**: SplashBrowser asks Downloads where a file goes, reports
  its progress here, and stops when you cancel it here. Its `Ctrl+S` offers
  *Video* and *Audio Only* on video sites next to saving the page.
- Click a finished download to open it. A notification says when one ends.

SplashOS ships yt-dlp (`/usr/bin/yt-dlp`), ffmpeg (joins video and audio
streams), QuickJS and yt-dlp-ejs (YouTube's JavaScript challenges) as
packages of their own. Downloads assumes they are there. *Update Video
Support* in the menu keeps a per-user copy of yt-dlp
(`~/.local/share/splash-downloads/yt-dlp`), because sites change faster than
the system. The newer of the two copies is used.

| File | What |
|------|------|
| `src/manager.rs` | the downloads, yt-dlp runs, the detector, file downloads |
| `src/address.rs` | what an address is, and what it can be saved as |
| `src/http.rs` | plain HTTP(S) downloads, in a thread |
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
| `Fetch(s url, s choice, s path) → s id` | Downloads fetches `video`, `audio` (yt-dlp) or `file` (HTTP) into `path`. For yt-dlp, a file name of `%(title)s.mp4` is named after the video |
| `Track(s url, s page_url, s path, x total) → s id` | the caller downloads a file itself and reports with `Progress` |
| `Progress(s id, x received, x total, x speed, s state)` | state: `running`, `done`, `failed`, `cancelled`; -1 for an unknown total |
| `Show()` | show the window |
| signal `Cancel(s id)` | the user cancelled a tracked download: stop it |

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
from a local server, and a magnet link. Without unsetting `WAYLAND_DISPLAY`
its windows would open on your own desktop.

## License

GPL-3.0-or-later.
