# splash-downloads - SplashOS Downloads: the download list, the rules, and
# the com.splashos.Downloads1 D-Bus service the browser uses. Needs gtk4,
# splash_adwaita; runs yt_dlp and ffmpeg (packages of their own).
# Crates are vendored in the release tarball: offline build.
export CARGO_HOME="$PWD/.cargo-home"
cargo build --release --offline

install -v -D -m755 target/release/splash-downloads /usr/bin/splash-downloads
install -v -D -m644 data/com.splashos.Downloads.desktop /usr/share/applications/com.splashos.Downloads.desktop
install -v -D -m644 data/com.splashos.Downloads.service /usr/share/dbus-1/services/com.splashos.Downloads.service
install -v -D -m644 data/com.splashos.Downloads.svg /usr/share/icons/hicolor/scalable/apps/com.splashos.Downloads.svg

# an older cache would hide the icon
gtk4-update-icon-cache -qtf /usr/share/icons/hicolor
