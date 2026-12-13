//! New Download: any address, then what it can be saved as.
//!
//!   AdwDialog "New Download"            [Cancel]            [Download]
//!     Address   [https://…              ] [paste]
//!     Save As   (•) Video        From youtube.com, named after the video
//!               ( ) Audio Only   The sound track, without the picture
//!               …or a spinner while looking, or a note (a web page, a
//!               magnet link, an address that does not answer)
//!     Mirrors   (for a file) the other places with it, each checked:
//!               ✓ mirror.example.org                         [remove]
//!               ⚠ old.example.net   Another file: 1.2 GB
//!               [Add a mirror…                              ✓]
//!     Folder    ~/Videos (by the rule "Videos")            [Change…]
//!
//! The manager decides what an address can be (Manager::inspect): a video,
//! a file (in pieces from every good mirror when it is big), a torrent.
//! Pasting several addresses at once makes the others mirrors too.

use crate::address::{Address, Inspection, Offer};
use crate::gui::Window;
use adw::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

/// Wait this long after typing stops before looking at the address.
const SETTLE: Duration = Duration::from_millis(500);

pub struct NewDownload {
    pub dialog: adw::Dialog,
    pub address: adw::EntryRow,
    pub offers: adw::PreferencesGroup,
    pub folder: adw::ActionRow,
    place: adw::PreferencesGroup,
    pub mirrors: adw::PreferencesGroup,
    pub add_mirror: adw::EntryRow,
    /// mirrors the user added
    user_mirrors: RefCell<Vec<String>>,
    mirror_rows: RefCell<Vec<adw::ActionRow>>,
    pub download: gtk::Button,
    /// the offers shown, with their check buttons
    pub choices: RefCell<Vec<(Offer, gtk::CheckButton)>>,
    /// what the address was found to be
    pub inspection: RefCell<Option<Inspection>>,
    shown: RefCell<Vec<adw::PreferencesRow>>,
    /// a folder the user picked (else the rules decide)
    picked: RefCell<Option<PathBuf>>,
    generation: Cell<u64>,
    timer: RefCell<Option<glib::SourceId>>,
    window: std::rc::Weak<Window>,
}

impl Window {
    /// Show New Download, with `text` (or an address on the clipboard).
    pub fn new_download(self: &Rc<Self>, text: &str) -> Rc<NewDownload> {
        let address = adw::EntryRow::builder()
            .title("Web address, magnet link, torrent or NZB")
            .input_purpose(gtk::InputPurpose::Url)
            .activates_default(false)
            .build();
        let paste = gtk::Button::builder()
            .icon_name("edit-paste-symbolic")
            .tooltip_text("Paste")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        address.add_suffix(&paste);
        let what = adw::PreferencesGroup::new();
        what.add(&address);

        let offers = adw::PreferencesGroup::builder()
            .title("Save As")
            .visible(false)
            .build();

        let mirrors = adw::PreferencesGroup::builder()
            .title("Mirrors")
            .description("Other places with the same file. Downloads fetches pieces from all of them at once, so several slow mirrors make one fast download.")
            .visible(false)
            .build();
        let add_mirror = adw::EntryRow::builder()
            .title("Add a mirror")
            .input_purpose(gtk::InputPurpose::Url)
            .show_apply_button(true)
            .build();
        mirrors.add(&add_mirror);

        let place = adw::PreferencesGroup::new();
        let folder = adw::ActionRow::builder()
            .title("Folder")
            .subtitle_selectable(true)
            .build();
        folder.add_prefix(&gtk::Image::from_icon_name("folder-symbolic"));
        let change = gtk::Button::builder()
            .label("Change…")
            .valign(gtk::Align::Center)
            .build();
        folder.add_suffix(&change);
        place.add(&folder);
        place.set_visible(false);

        let page = adw::PreferencesPage::new();
        page.add(&what);
        page.add(&offers);
        page.add(&mirrors);
        page.add(&place);

        let header = adw::HeaderBar::builder()
            .show_end_title_buttons(false)
            .show_start_title_buttons(false)
            .build();
        let cancel = gtk::Button::with_label("Cancel");
        let download = gtk::Button::builder()
            .label("Download")
            .css_classes(["suggested-action"])
            .sensitive(false)
            .build();
        header.pack_start(&cancel);
        header.pack_end(&download);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&page));
        let dialog = adw::Dialog::builder()
            .title("New Download")
            .content_width(520)
            .content_height(560)
            .child(&view)
            .default_widget(&download)
            .focus_widget(&address)
            .build();

        let nd = Rc::new(NewDownload {
            dialog,
            address,
            offers,
            folder,
            place,
            mirrors,
            add_mirror,
            user_mirrors: RefCell::default(),
            mirror_rows: RefCell::default(),
            download,
            choices: RefCell::default(),
            inspection: RefCell::default(),
            shown: RefCell::default(),
            picked: RefCell::default(),
            generation: Cell::new(0),
            timer: RefCell::default(),
            window: Rc::downgrade(self),
        });

        let weak = Rc::downgrade(&nd);
        nd.address.connect_changed(move |_| {
            if let Some(nd) = weak.upgrade() {
                nd.changed(SETTLE);
            }
        });
        let weak = Rc::downgrade(&nd);
        nd.address.connect_entry_activated(move |_| {
            if let Some(nd) = weak.upgrade() {
                match nd.download.is_sensitive() {
                    true => nd.start(),
                    false => nd.changed(Duration::ZERO),
                }
            }
        });
        let weak = Rc::downgrade(&nd);
        paste.connect_clicked(move |b| {
            let weak = weak.clone();
            b.clipboard()
                .read_text_async(None::<&gio::Cancellable>, move |r| {
                    if let (Some(nd), Ok(Some(text))) = (weak.upgrade(), r) {
                        nd.address.set_text(text.trim());
                        nd.changed(Duration::ZERO);
                    }
                });
        });
        let weak = Rc::downgrade(&nd);
        nd.add_mirror.connect_apply(move |e| {
            let Some(nd) = weak.upgrade() else { return };
            let text = e.text().to_string();
            let mut added = false;
            for w in text.split_whitespace() {
                if let Some(Address::Web(u)) = Address::parse(w) {
                    if !nd.user_mirrors.borrow().contains(&u) {
                        nd.user_mirrors.borrow_mut().push(u);
                        added = true;
                    }
                }
            }
            if added {
                e.set_text("");
                nd.changed(Duration::ZERO);
            } else {
                e.add_css_class("error");
            }
        });
        nd.add_mirror
            .connect_changed(|e| e.remove_css_class("error"));
        let weak = Rc::downgrade(&nd);
        change.connect_clicked(move |_| {
            if let Some(nd) = weak.upgrade() {
                nd.pick_folder();
            }
        });
        let d = nd.dialog.clone();
        cancel.connect_clicked(move |_| {
            d.close();
        });
        let weak = Rc::downgrade(&nd);
        nd.download.connect_clicked(move |_| {
            if let Some(nd) = weak.upgrade() {
                nd.start();
            }
        });
        // the dialog keeps itself until it closes
        let keep = RefCell::new(Some(nd.clone()));
        nd.dialog.connect_closed(move |_| {
            if let Some(nd) = keep.take() {
                if let Some(t) = nd.timer.borrow_mut().take() {
                    t.remove();
                }
            }
        });

        if text.is_empty() {
            // an address someone just copied is what they want to download
            let weak = Rc::downgrade(&nd);
            nd.address
                .clipboard()
                .read_text_async(None::<&gio::Cancellable>, move |r| {
                    let (Some(nd), Ok(Some(t))) = (weak.upgrade(), r) else {
                        return;
                    };
                    if nd.address.text().is_empty() && crate::address::parse_many(&t).is_some() {
                        nd.address.set_text(t.trim());
                        nd.address.select_region(0, -1);
                        nd.changed(Duration::ZERO);
                    }
                });
        } else {
            nd.address.set_text(text);
            nd.changed(Duration::ZERO);
        }
        nd.dialog.present(Some(&self.window));
        nd
    }
}

impl NewDownload {
    /// The address changed: look at it once typing settles.
    fn changed(self: &Rc<Self>, after: Duration) {
        if let Some(t) = self.timer.borrow_mut().take() {
            t.remove();
        }
        self.generation.set(self.generation.get() + 1);
        self.download.set_sensitive(false);
        self.inspection.borrow_mut().take();
        let text = self.address.text().to_string();
        if crate::address::parse_many(&text).is_none() {
            self.show_rows(Vec::new());
            self.offers.set_visible(false);
            self.place.set_visible(false);
            self.mirrors.set_visible(false);
            return;
        }
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(after, move || {
            if let Some(nd) = weak.upgrade() {
                nd.timer.borrow_mut().take();
                nd.inspect(&text);
            }
        });
        *self.timer.borrow_mut() = Some(id);
    }

    fn inspect(self: &Rc<Self>, text: &str) {
        let Some(w) = self.window.upgrade() else {
            return;
        };
        let generation = self.generation.get();
        let looking = adw::ActionRow::builder()
            .title("Looking at the address…")
            .build();
        looking.add_prefix(&gtk::Spinner::builder().spinning(true).build());
        self.show_rows(vec![looking.upcast()]);
        self.offers.set_visible(true);
        let weak = Rc::downgrade(self);
        let mirrors = self.user_mirrors.borrow().clone();
        w.manager.inspect(text, &mirrors, move |i| {
            let Some(nd) = weak.upgrade() else { return };
            // typed on since: a newer look is coming
            if nd.generation.get() == generation {
                nd.show(i);
            }
        });
    }

    fn show(self: &Rc<Self>, i: Inspection) {
        let mut rows: Vec<adw::PreferencesRow> = Vec::new();
        let mut choices = Vec::new();
        let mut group: Option<gtk::CheckButton> = None;
        for offer in &i.offers {
            let check = gtk::CheckButton::builder()
                .valign(gtk::Align::Center)
                .build();
            check.set_group(group.as_ref());
            group.get_or_insert_with(|| check.clone());
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&offer.title))
                .subtitle(glib::markup_escape_text(&offer.detail))
                .activatable_widget(&check)
                .build();
            row.add_prefix(&check);
            row.add_suffix(&gtk::Image::from_icon_name(offer.kind.icon()));
            let weak = Rc::downgrade(self);
            check.connect_toggled(move |c| {
                if let (true, Some(nd)) = (c.is_active(), weak.upgrade()) {
                    nd.update_folder();
                    nd.update_mirrors();
                }
            });
            rows.push(row.upcast());
            choices.push((offer.clone(), check));
        }
        if let Some(note) = &i.note {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(note))
                .css_classes(["property"])
                .build();
            row.add_prefix(&gtk::Image::from_icon_name("dialog-information-symbolic"));
            rows.push(row.upcast());
        }
        self.show_rows(rows);
        self.offers.set_visible(!self.shown.borrow().is_empty());
        if let Some((_, first)) = choices.first() {
            first.set_active(true);
        }
        let any = !choices.is_empty();
        *self.choices.borrow_mut() = choices;
        self.show_mirrors(&i);
        *self.inspection.borrow_mut() = Some(i);
        self.download.set_sensitive(any);
        self.place.set_visible(any);
        self.update_folder();
        self.update_mirrors();
    }

    /// The mirrors found and added, each with what its check said.
    fn show_mirrors(self: &Rc<Self>, i: &Inspection) {
        for r in self.mirror_rows.borrow_mut().drain(..) {
            self.mirrors.remove(&r);
        }
        let mut rows = Vec::new();
        for (url, check) in &i.mirrors {
            let host = crate::rules::host(url).unwrap_or_else(|| url.clone());
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&host))
                .subtitle(glib::markup_escape_text(match check {
                    Ok(()) => url,
                    Err(why) => why,
                }))
                .subtitle_lines(1)
                .tooltip_text(url)
                .build();
            let (icon, css) = match check {
                Ok(()) => ("emblem-ok-symbolic", "success"),
                Err(_) => ("dialog-warning-symbolic", "warning"),
            };
            row.add_prefix(
                &gtk::Image::builder()
                    .icon_name(icon)
                    .css_classes([css])
                    .build(),
            );
            if self.user_mirrors.borrow().contains(url) {
                let remove = gtk::Button::builder()
                    .icon_name("list-remove-symbolic")
                    .tooltip_text("Remove")
                    .valign(gtk::Align::Center)
                    .css_classes(["flat"])
                    .build();
                let (weak, url) = (Rc::downgrade(self), url.clone());
                remove.connect_clicked(move |_| {
                    if let Some(nd) = weak.upgrade() {
                        nd.user_mirrors.borrow_mut().retain(|u| *u != url);
                        nd.changed(Duration::ZERO);
                    }
                });
                row.add_suffix(&remove);
            }
            self.mirrors.add(&row);
            rows.push(row);
        }
        *self.mirror_rows.borrow_mut() = rows;
    }

    /// Mirrors are for files.
    fn update_mirrors(&self) {
        let file = self.chosen().is_some_and(|o| o.id == "file");
        self.mirrors.set_visible(file);
    }

    /// The mirrors that passed their check.
    pub fn usable_mirrors(&self) -> Vec<String> {
        self.inspection
            .borrow()
            .as_ref()
            .map(|i| {
                i.mirrors
                    .iter()
                    .filter(|(_, r)| r.is_ok())
                    .map(|(u, _)| u.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn show_rows(&self, rows: Vec<adw::PreferencesRow>) {
        for r in self.shown.borrow_mut().drain(..) {
            self.offers.remove(&r);
        }
        for r in &rows {
            self.offers.add(r);
        }
        *self.shown.borrow_mut() = rows;
        self.choices.borrow_mut().clear();
    }

    /// The chosen offer.
    pub fn chosen(&self) -> Option<Offer> {
        self.choices
            .borrow()
            .iter()
            .find(|(_, c)| c.is_active())
            .map(|(o, _)| o.clone())
    }

    /// Where the chosen offer goes: the folder the user picked, or the
    /// rules', and which rule that is.
    pub fn target(&self) -> Option<(PathBuf, Option<String>)> {
        let (w, offer, i) = (
            self.window.upgrade()?,
            self.chosen()?,
            self.inspection.borrow().clone()?,
        );
        if let Some(p) = self.picked.borrow().clone() {
            return Some((p, None));
        }
        let d = w.manager.plan(&i.url, &i.url, &offer.name, "");
        Some((d.folder, d.rule))
    }

    fn update_folder(&self) {
        let Some(w) = self.window.upgrade() else {
            return;
        };
        let Some((folder, rule)) = self.target() else {
            return;
        };
        let short = w.manager.cfg.dirs.short(&folder);
        let text = match rule {
            Some(r) => format!("{short}  (rule “{r}”)"),
            None => short,
        };
        self.folder.set_subtitle(&glib::markup_escape_text(&text));
    }

    fn pick_folder(self: &Rc<Self>) {
        let Some(w) = self.window.upgrade() else {
            return;
        };
        let start = self
            .target()
            .map(|t| t.0)
            .unwrap_or_else(|| w.manager.cfg.dirs.downloads.clone());
        let fd = gtk::FileDialog::builder()
            .title("Download To")
            .modal(true)
            .initial_folder(&gio::File::for_path(start))
            .build();
        let weak = Rc::downgrade(self);
        fd.select_folder(Some(&w.window), None::<&gio::Cancellable>, move |r| {
            let (Some(nd), Some(path)) = (weak.upgrade(), r.ok().and_then(|f| f.path())) else {
                return;
            };
            *nd.picked.borrow_mut() = Some(path);
            nd.update_folder();
        });
    }

    /// Download what is chosen and close.
    pub fn start(&self) {
        let (Some(w), Some(offer), Some((folder, _))) =
            (self.window.upgrade(), self.chosen(), self.target())
        else {
            return;
        };
        let Some(url) = self.inspection.borrow().as_ref().map(|i| i.url.clone()) else {
            return;
        };
        match w
            .manager
            .start_offer(&url, &self.usable_mirrors(), &offer, &folder)
        {
            Ok(_) => {
                w.stack.set_visible_child_name("downloads");
                self.dialog.close();
            }
            Err(e) => w.toast(&e),
        }
    }
}
