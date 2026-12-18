//! The D-Bus interface the browser (and any other app) uses:
//! `com.splashos.Downloads1` at `/com/splashos/Downloads`, on the bus name
//! `com.splashos.Downloads`. D-Bus starts Downloads for a call.
//!
//! | method | |
//! |---|---|
//! | `Detect(s url) → a(sss)` | what the page can be saved as: (id, label, extension); the first is the suggestion. Ids: `video`, `audio` (yt-dlp), `file` (the URL is a file), `page`, `page-html` (the caller saves the page) |
//! | `Plan(s url, s page_url, s file_name, s mime) → (s folder, b ask)` | where a download goes by the rules, and whether to show the save dialog |
//! | `Fetch(s url, s choice, s path) → s id` | download `video` or `audio` with yt-dlp, the `file` over HTTP, a `torrent`, or `usenet` (an NZB) |
//! | `Track(s url, s page_url, s path, x total) → s id` | the caller downloads a file itself and reports with `Progress` |
//! | `Progress(s id, x received, x total, x speed, s state)` | state: `running`, `paused`, `done`, `failed` (it can go on), `cancelled` |
//! | `Show()` | show the window |
//! | signal `Cancel(s id)` | the user cancelled a tracked download: stop it |
//! | signal `Pause(s id)` | the user paused it |
//! | signal `Resume(s id, s url, s path, x total)` | go on with a paused or failed one, from where it stopped (also one from an earlier run of the caller: the rest of `url` into `path`) |

use crate::jobs::State;
use crate::manager::BrowserSignal;
use crate::manager::Manager;
use gtk::{gio, glib, prelude::*};
use std::path::Path;
use std::rc::Rc;

pub const NAME: &str = "com.splashos.Downloads";
pub const PATH: &str = "/com/splashos/Downloads";
pub const IFACE: &str = "com.splashos.Downloads1";

const XML: &str = r#"<node>
  <interface name="com.splashos.Downloads1">
    <method name="Detect">
      <arg name="url" type="s" direction="in"/>
      <arg name="choices" type="a(sss)" direction="out"/>
    </method>
    <method name="Plan">
      <arg name="url" type="s" direction="in"/>
      <arg name="page_url" type="s" direction="in"/>
      <arg name="file_name" type="s" direction="in"/>
      <arg name="mime" type="s" direction="in"/>
      <arg name="folder" type="s" direction="out"/>
      <arg name="ask" type="b" direction="out"/>
    </method>
    <method name="Fetch">
      <arg name="url" type="s" direction="in"/>
      <arg name="choice" type="s" direction="in"/>
      <arg name="path" type="s" direction="in"/>
      <arg name="id" type="s" direction="out"/>
    </method>
    <method name="Track">
      <arg name="url" type="s" direction="in"/>
      <arg name="page_url" type="s" direction="in"/>
      <arg name="path" type="s" direction="in"/>
      <arg name="total" type="x" direction="in"/>
      <arg name="id" type="s" direction="out"/>
    </method>
    <method name="Progress">
      <arg name="id" type="s" direction="in"/>
      <arg name="received" type="x" direction="in"/>
      <arg name="total" type="x" direction="in"/>
      <arg name="speed" type="x" direction="in"/>
      <arg name="state" type="s" direction="in"/>
    </method>
    <method name="Show"/>
    <signal name="Cancel">
      <arg name="id" type="s"/>
    </signal>
    <signal name="Pause">
      <arg name="id" type="s"/>
    </signal>
    <signal name="Resume">
      <arg name="id" type="s"/>
      <arg name="url" type="s"/>
      <arg name="path" type="s"/>
      <arg name="total" type="x"/>
    </signal>
  </interface>
</node>"#;

fn error(inv: gio::DBusMethodInvocation, msg: &str) {
    inv.return_dbus_error("com.splashos.Downloads1.Error.Failed", msg);
}

/// Export the interface on `conn` at `path`; `show` presents the window.
pub fn register(
    conn: &gio::DBusConnection,
    path: &str,
    manager: Rc<Manager>,
    show: Rc<dyn Fn()>,
) -> Result<gio::RegistrationId, glib::Error> {
    let node = gio::DBusNodeInfo::for_xml(XML)?;
    let iface = node
        .lookup_interface(IFACE)
        .expect("the interface is in the XML");

    // the Cancel, Pause and Resume signals, for downloads the caller does itself
    let (c, p) = (conn.clone(), path.to_string());
    *manager.on_cancel.borrow_mut() = Some(Box::new(move |signal: BrowserSignal| {
        let (name, args) = match signal {
            BrowserSignal::Cancel(id) => ("Cancel", (id,).to_variant()),
            BrowserSignal::Pause(id) => ("Pause", (id,).to_variant()),
            BrowserSignal::Resume(job) => (
                "Resume",
                (
                    job.id.as_str(),
                    job.url.as_str(),
                    job.path.display().to_string(),
                    job.total,
                )
                    .to_variant(),
            ),
        };
        if let Err(e) = c.emit_signal(None, &p, IFACE, name, Some(&args)) {
            eprintln!("splash-downloads: cannot send {name}: {e}");
        }
    }));

    let m = Rc::downgrade(&manager);
    conn.register_object(path, &iface)
        .method_call(move |_conn, _sender, _path, _iface, method, params, inv| {
            let Some(m) = m.upgrade() else {
                return error(inv, "Downloads is quitting");
            };
            match method {
                "Detect" => {
                    let Some((url,)) = params.get::<(String,)>() else {
                        return error(inv, "bad arguments");
                    };
                    m.detect(&url, move |choices| {
                        let list: Vec<(String, String, String)> = choices
                            .into_iter()
                            .map(|c| (c.id, c.label, c.extension))
                            .collect();
                        inv.return_value(Some(&(list,).to_variant()));
                    });
                }
                "Plan" => {
                    let Some((url, page, name, mime)) =
                        params.get::<(String, String, String, String)>()
                    else {
                        return error(inv, "bad arguments");
                    };
                    let d = m.plan(&url, &page, &name, &mime);
                    inv.return_value(Some(&(d.folder.display().to_string(), d.ask).to_variant()));
                }
                "Fetch" => {
                    let Some((url, choice, path)) = params.get::<(String, String, String)>() else {
                        return error(inv, "bad arguments");
                    };
                    if !path.starts_with('/') {
                        return error(inv, "the path must be absolute");
                    }
                    match m.fetch(&url, &choice, Path::new(&path)) {
                        Ok(id) => inv.return_value(Some(&(id,).to_variant())),
                        Err(e) => error(inv, &e),
                    }
                }
                "Track" => {
                    let Some((url, page, path, total)) =
                        params.get::<(String, String, String, i64)>()
                    else {
                        return error(inv, "bad arguments");
                    };
                    let id = m.track(&url, &page, Path::new(&path), total);
                    inv.return_value(Some(&(id,).to_variant()));
                }
                "Progress" => {
                    let Some((id, received, total, speed, state)) =
                        params.get::<(String, i64, i64, i64, String)>()
                    else {
                        return error(inv, "bad arguments");
                    };
                    let Some(state) = State::parse(&state) else {
                        return error(inv, "unknown state");
                    };
                    m.progress(&id, received, total, speed, state);
                    inv.return_value(None);
                }
                "Show" => {
                    show();
                    inv.return_value(None);
                }
                other => error(inv, &format!("no method {other}")),
            }
        })
        .build()
}
