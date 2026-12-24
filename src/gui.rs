//! The window: the downloads, and the rules that decide where they go.
//!
//!   AdwApplicationWindow
//!     AdwToolbarView
//!       AdwHeaderBar  [+]  (Downloads | Rules)  [menu]
//!       AdwViewStack  downloads: a list (or a status page), rules: a preferences page

use crate::app::App;
use crate::jobs::{Job, Source, State};
use crate::kind::Kind;
use crate::manager::{self, Config, Event, Manager};
use crate::rules::{self, Quality, Rule, Rules};
use crate::ui;
use adw::prelude::*;
use gtk::{gio, glib};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

pub const APP_ID: &str = "com.splashos.Downloads";

/// The widgets of one download.
pub struct JobRow {
    pub row: gtk::ListBoxRow,
    pub icon: gtk::Image,
    pub name: gtk::Label,
    pub status: gtk::Label,
    pub progress: gtk::ProgressBar,
    pub cancel: gtk::Button,
    /// pause, or resume a paused one (the browser's downloads)
    pub pause: gtk::Button,
    pub retry: gtk::Button,
    pub folder: gtk::Button,
}

pub struct Window {
    pub window: adw::ApplicationWindow,
    pub manager: Rc<Manager>,
    pub stack: adw::ViewStack,
    pub list: gtk::ListBox,
    pub empty: adw::StatusPage,
    pub rows: RefCell<HashMap<String, JobRow>>,
    pub rules_group: adw::PreferencesGroup,
    pub rule_rows: RefCell<Vec<adw::ActionRow>>,
    pub toasts: adw::ToastOverlay,
}

thread_local! {
    static WINDOW: RefCell<std::rc::Weak<Window>> = RefCell::default();
}

pub fn run() -> glib::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let service = args.iter().any(|a| a == "--gapplication-service");
    // magnet links, .torrent and Metalink files open in New Download
    let app = App::new(
        APP_ID,
        gio::ApplicationFlags::HANDLES_OPEN,
        Config::from_env,
    );
    let a = app.clone();
    glib::unix_signal_add_local(libc::SIGTERM, move || {
        a.quit();
        glib::ControlFlow::Break
    });
    app.connect_startup(|app| {
        ui::about!(app.upcast_ref(), APP_ID, "Downloads");
        actions(app);
    });
    app.connect_activate(|app| show(app).window.present());
    app.connect_open(|app, files, _| {
        let w = show(app);
        w.window.present();
        for f in files {
            // a magnet link stays as it is; a local file is its path
            let address = f
                .path()
                .filter(|_| f.has_uri_scheme("file"))
                .map_or_else(|| f.uri().to_string(), |p| p.display().to_string());
            w.new_download(&address);
        }
    });
    let pass: Vec<&str> = args
        .iter()
        .take(1)
        .map(String::as_str)
        .chain(service.then_some("--gapplication-service"))
        .collect();
    app.run_with_args(&pass)
}

/// The window, made when there is none.
pub fn show(app: &App) -> Rc<Window> {
    if let Some(w) = WINDOW.with_borrow(|w| w.upgrade()) {
        return w;
    }
    let w = Window::new(app.upcast_ref(), app.manager());
    WINDOW.with_borrow_mut(|cur| *cur = Rc::downgrade(&w));
    w
}

/// Actions the notifications use: open a download, show it in its folder.
fn actions(app: &App) {
    for (name, f) in [
        ("open-download", manager::open_path as fn(&std::path::Path)),
        ("show-download", manager::show_in_folder),
    ] {
        let action = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
        let weak = app.downgrade();
        action.connect_activate(move |_, id| {
            let (Some(app), Some(id)) = (weak.upgrade(), id.and_then(|v| v.get::<String>())) else {
                return;
            };
            if let Some(job) = app.manager().job(&id) {
                f(&job.path);
            }
        });
        app.add_action(&action);
    }
}

impl Window {
    pub fn new(app: &adw::Application, manager: Rc<Manager>) -> Rc<Window> {
        let stack = adw::ViewStack::new();

        // the downloads
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .valign(gtk::Align::Start)
            .build();
        let clamp = adw::Clamp::builder()
            .maximum_size(800)
            .child(&list)
            .margin_top(18)
            .margin_bottom(18)
            .margin_start(12)
            .margin_end(12)
            .build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&clamp)
            .vexpand(true)
            .build();
        let empty = adw::StatusPage::builder()
            .icon_name("folder-download-symbolic")
            .title("No Downloads")
            .description("Files you download in the browser show up here. Press Ctrl+S on a video to save it, or add any address here.")
            .build();
        let empty_add = gtk::Button::builder()
            .label("New Download")
            .action_name("win.new-download")
            .halign(gtk::Align::Center)
            .css_classes(["pill", "suggested-action"])
            .build();
        empty.set_child(Some(&empty_add));
        let downloads = gtk::Stack::new();
        downloads.add_named(&empty, Some("empty"));
        downloads.add_named(&scroller, Some("list"));
        stack.add_titled_with_icon(
            &downloads,
            Some("downloads"),
            "Downloads",
            "folder-download-symbolic",
        );

        // the rules
        let rules_page = adw::PreferencesPage::new();
        let rules_group = adw::PreferencesGroup::builder()
            .title("Rules")
            .description("The first rule that fits a download decides where it goes. Downloads that fit no rule go to the Downloads folder.")
            .build();
        let add_rule = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text("Add Rule")
            .css_classes(["flat"])
            .valign(gtk::Align::Center)
            .build();
        rules_group.set_header_suffix(Some(&add_rule));
        rules_page.add(&rules_group);
        stack.add_titled_with_icon(&rules_page, Some("rules"), "Rules", "view-list-symbolic");

        let header = adw::HeaderBar::new();
        header.set_title_widget(Some(
            &adw::ViewSwitcher::builder()
                .stack(&stack)
                .policy(adw::ViewSwitcherPolicy::Wide)
                .build(),
        ));
        let add = ui::icon_button("list-add-symbolic", "New Download");
        add.set_action_name(Some("win.new-download"));
        header.pack_start(&add);
        let menu = gio::Menu::new();
        let list_section = gio::Menu::new();
        list_section.append(Some("Clear Finished"), Some("win.clear"));
        menu.append_section(None, &list_section);
        let app_section = gio::Menu::new();
        // sites change faster than the system: the user's own copy
        app_section.append(Some("Update Video Support"), Some("win.update-ytdlp"));
        app_section.append(Some("About Downloads"), Some("app.about"));
        menu.append_section(None, &app_section);
        header.pack_end(
            &gtk::MenuButton::builder()
                .icon_name("open-menu-symbolic")
                .menu_model(&menu)
                .primary(true)
                .tooltip_text("Main Menu")
                .build(),
        );

        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&stack));
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&view));
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Downloads")
            .default_width(720)
            .default_height(560)
            .content(&toasts)
            .build();

        let w = Rc::new(Window {
            window,
            manager: manager.clone(),
            stack,
            list,
            empty,
            rows: RefCell::default(),
            rules_group,
            rule_rows: RefCell::default(),
            toasts,
        });
        w.fill_jobs();
        w.fill_rules();
        let weak = Rc::downgrade(&w);
        w.list.connect_row_activated(move |_, row| {
            let Some(w) = weak.upgrade() else { return };
            let id = w
                .rows
                .borrow()
                .iter()
                .find(|(_, r)| &r.row == row)
                .map(|(id, _)| id.clone());
            if let Some(job) = id.and_then(|id| w.manager.job(&id)) {
                manager::open_path(&job.path);
            }
        });

        let weak = Rc::downgrade(&w);
        manager.connect(move |e| {
            let Some(w) = weak.upgrade() else { return };
            match e {
                Event::Added(_) | Event::Reset => w.fill_jobs(),
                Event::Changed(id) => w.update_job(id),
                Event::Rules => w.fill_rules(),
            }
        });
        let weak = Rc::downgrade(&w);
        ui::action(app, &w.window, "win", "clear", &[], move || {
            if let Some(w) = weak.upgrade() {
                w.manager.clear_finished();
            }
        });
        let weak = Rc::downgrade(&w);
        add_rule.connect_clicked(move |_| {
            if let Some(w) = weak.upgrade() {
                w.edit_rule(None);
            }
        });
        let weak = Rc::downgrade(&w);
        ui::action(
            app,
            &w.window,
            "win",
            "new-download",
            &["<Control>n"],
            move || {
                if let Some(w) = weak.upgrade() {
                    w.new_download("");
                }
            },
        );
        let weak = Rc::downgrade(&w);
        let update = ui::action(app, &w.window, "win", "update-ytdlp", &[], || {});
        update.connect_activate(move |action, _| {
            let Some(w) = weak.upgrade() else { return };
            action.set_enabled(false);
            w.toast("Updating video support…");
            let (action, weak) = (action.clone(), Rc::downgrade(&w));
            w.manager.update_ytdlp(move |r| {
                action.set_enabled(true);
                let Some(w) = weak.upgrade() else { return };
                match r {
                    Ok(line) => w.toast(&line),
                    Err(e) => w.toast(&format!("Cannot update video support: {e}")),
                }
            });
        });
        // the window keeps itself until it is closed
        let keep = RefCell::new(Some(w.clone()));
        w.window.connect_destroy(move |_| drop(keep.take()));
        w
    }

    pub fn toast(&self, text: &str) {
        self.toasts
            .add_toast(adw::Toast::new(&glib::markup_escape_text(text)));
    }

    // -----------------------------------------------------------------------
    // Downloads

    fn fill_jobs(self: &Rc<Self>) {
        self.list.remove_all();
        self.rows.borrow_mut().clear();
        let jobs: Vec<Job> = self.manager.history.borrow().jobs.clone();
        for job in &jobs {
            let r = self.job_row(job);
            self.list.append(&r.row);
            self.rows.borrow_mut().insert(job.id.clone(), r);
            self.update_job(&job.id);
        }
        let stack = self
            .list
            .ancestor(gtk::Stack::static_type())
            .and_downcast::<gtk::Stack>();
        if let Some(s) = stack {
            s.set_visible_child_name(if jobs.is_empty() { "empty" } else { "list" });
        }
    }

    fn job_row(self: &Rc<Self>, job: &Job) -> JobRow {
        let icon = gtk::Image::builder().pixel_size(32).build();
        let name = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .css_classes(["heading"])
            .build();
        let status = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["dim-label", "caption"])
            .build();
        let progress = gtk::ProgressBar::builder().margin_top(4).build();
        let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        text.set_hexpand(true);
        text.set_valign(gtk::Align::Center);
        text.append(&name);
        text.append(&status);
        text.append(&progress);
        let button = |icon: &str, tip: &str| {
            let b = ui::icon_button(icon, tip);
            b.add_css_class("flat");
            b.set_valign(gtk::Align::Center);
            b
        };
        let cancel = button("process-stop-symbolic", "Cancel");
        let pause = button("media-playback-pause-symbolic", "Pause");
        let retry = button("view-refresh-symbolic", "Try Again");
        let folder = button("folder-open-symbolic", "Show in Folder");
        let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        hbox.set_margin_top(10);
        hbox.set_margin_bottom(10);
        hbox.set_margin_start(12);
        hbox.set_margin_end(8);
        hbox.append(&icon);
        hbox.append(&text);
        for b in [&pause, &cancel, &retry, &folder] {
            hbox.append(b);
        }
        let row = gtk::ListBoxRow::builder()
            .child(&hbox)
            .activatable(false)
            .build();
        for (b, what) in [(&cancel, 0), (&retry, 1), (&folder, 2), (&pause, 3)] {
            let (weak, id) = (Rc::downgrade(self), job.id.clone());
            b.connect_clicked(move |_| {
                let Some(w) = weak.upgrade() else { return };
                let Some(job) = w.manager.job(&id) else {
                    return;
                };
                match what {
                    0 => w.manager.cancel(&id),
                    1 => w.manager.retry(&id),
                    3 if job.state == State::Paused => w.manager.resume(&id),
                    3 => w.manager.pause(&id),
                    _ => manager::show_in_folder(&job.path),
                }
            });
        }
        JobRow {
            row,
            icon,
            name,
            status,
            progress,
            cancel,
            pause,
            retry,
            folder,
        }
    }

    fn update_job(&self, id: &str) {
        let (Some(job), rows) = (self.manager.job(id), self.rows.borrow()) else {
            return;
        };
        let Some(r) = rows.get(id) else { return };
        let kind = match job.source {
            Source::Video => Kind::Video,
            Source::Audio => Kind::Audio,
            Source::File => Kind::of(&job.name(), ""),
            Source::Torrent | Source::Usenet if job.path.is_dir() => Kind::Other,
            Source::Usenet => Kind::Other,
            Source::Torrent => Kind::of(&job.name(), ""),
            Source::Browser => Kind::of(&job.name(), ""),
        };
        r.icon.set_icon_name(Some(kind.icon()));
        r.name.set_text(&job.name());
        r.name
            .set_tooltip_text(Some(&job.path.display().to_string()));
        r.status.set_text(&job.status());
        let running = job.state == State::Running;
        let paused = job.state == State::Paused;
        r.progress.set_visible(running || paused);
        match job.fraction() {
            Some(f) => r.progress.set_fraction(f),
            None if running => r.progress.pulse(),
            None => {}
        }
        r.cancel.set_visible(running || paused);
        r.pause.set_visible(paused || Manager::can_pause(&job));
        let (icon, tip) = if paused {
            ("media-playback-start-symbolic", "Resume")
        } else {
            ("media-playback-pause-symbolic", "Pause")
        };
        r.pause.set_icon_name(icon);
        r.pause.set_tooltip_text(Some(tip));
        // a browser download goes on from where it stopped
        r.retry.set_visible(
            matches!(job.state, State::Failed | State::Cancelled)
                && !(job.source == Source::Browser && job.state == State::Cancelled),
        );
        r.retry
            .set_tooltip_text(Some(if job.source == Source::Browser && job.received > 0 {
                "Go On"
            } else {
                "Try Again"
            }));
        let there = job.state == State::Done && job.path.exists();
        r.folder.set_visible(there);
        // a finished download opens with a click
        r.row.set_activatable(there);
        r.row.set_tooltip_text(there.then_some("Open"));
    }

    // -----------------------------------------------------------------------
    // Rules

    fn fill_rules(self: &Rc<Self>) {
        for r in self.rule_rows.borrow_mut().drain(..) {
            self.rules_group.remove(&r);
        }
        let rules = self.manager.rules.borrow().clone();
        for (i, rule) in rules.rules.iter().enumerate() {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(if rule.name.is_empty() {
                    "Rule"
                } else {
                    &rule.name
                }))
                .subtitle(glib::markup_escape_text(&rules::summary(
                    rule,
                    &self.manager.cfg.dirs,
                )))
                .activatable(true)
                .build();
            let enabled = gtk::Switch::builder()
                .active(rule.enabled)
                .valign(gtk::Align::Center)
                .tooltip_text("Use This Rule")
                .build();
            row.add_prefix(&enabled);
            let up = ui::icon_button("go-up-symbolic", "Earlier");
            up.add_css_class("flat");
            up.set_valign(gtk::Align::Center);
            up.set_sensitive(i > 0);
            row.add_suffix(&up);
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            let weak = Rc::downgrade(self);
            enabled.connect_active_notify(move |s| {
                let Some(w) = weak.upgrade() else { return };
                let mut r = w.manager.rules.borrow().clone();
                if let Some(rule) = r.rules.get_mut(i) {
                    rule.enabled = s.is_active();
                }
                w.save_rules(r);
            });
            let weak = Rc::downgrade(self);
            up.connect_clicked(move |_| {
                let Some(w) = weak.upgrade() else { return };
                let mut r = w.manager.rules.borrow().clone();
                if i > 0 && i < r.rules.len() {
                    r.rules.swap(i - 1, i);
                }
                w.save_rules(r);
            });
            let weak = Rc::downgrade(self);
            row.connect_activated(move |_| {
                if let Some(w) = weak.upgrade() {
                    w.edit_rule(Some(i));
                }
            });
            self.rules_group.add(&row);
            self.rule_rows.borrow_mut().push(row);
        }
    }

    fn save_rules(&self, rules: Rules) {
        // later: the list rebuilds itself, also under the switch that changed
        let m = self.manager.clone();
        let toasts = self.toasts.clone();
        glib::idle_add_local_once(move || {
            if let Err(e) = m.set_rules(rules) {
                toasts.add_toast(adw::Toast::new(&glib::markup_escape_text(&format!(
                    "Cannot save the rules: {e}"
                ))));
            }
        });
    }

    /// The editor of rule `index` (None: a new one).
    pub fn edit_rule(self: &Rc<Self>, index: Option<usize>) -> adw::Dialog {
        let dirs = self.manager.cfg.dirs.clone();
        let rule = index
            .and_then(|i| self.manager.rules.borrow().rules.get(i).cloned())
            .unwrap_or_else(|| Rule {
                name: "New Rule".into(),
                ..Rule::default()
            });
        let page = adw::PreferencesPage::new();

        let what = adw::PreferencesGroup::new();
        let name = adw::EntryRow::builder()
            .title("Name")
            .text(&rule.name)
            .build();
        let sites = adw::EntryRow::builder()
            .title("Sites, separated by commas (empty: every site)")
            .text(rule.sites.join(", "))
            .build();
        what.add(&name);
        what.add(&sites);
        page.add(&what);

        let kinds_group = adw::PreferencesGroup::builder()
            .title("File Types")
            .description("None chosen: every file")
            .build();
        let kinds: Vec<(Kind, adw::SwitchRow)> = Kind::ALL
            .iter()
            .map(|k| {
                let s = adw::SwitchRow::builder()
                    .title(k.title())
                    .active(rule.kinds.contains(k))
                    .build();
                s.add_prefix(&gtk::Image::from_icon_name(k.icon()));
                kinds_group.add(&s);
                (*k, s)
            })
            .collect();
        page.add(&kinds_group);

        let where_ = adw::PreferencesGroup::builder().title("Where").build();
        let folder_path = Rc::new(RefCell::new(rule.folder.clone()));
        let folder = adw::ActionRow::builder()
            .title("Folder")
            .subtitle(glib::markup_escape_text(
                &dirs.short(&dirs.expand(&rule.folder)),
            ))
            .build();
        let choose = gtk::Button::builder()
            .label("Choose…")
            .valign(gtk::Align::Center)
            .build();
        folder.add_suffix(&choose);
        let ask = adw::SwitchRow::builder()
            .title("Ask Where to Save")
            .subtitle("Show the save dialog for every download that fits")
            .active(rule.ask)
            .build();
        let open = adw::SwitchRow::builder()
            .title("Open When Done")
            .active(rule.open)
            .build();
        where_.add(&folder);
        where_.add(&ask);
        where_.add(&open);
        page.add(&where_);

        let video = adw::PreferencesGroup::builder()
            .title("Videos")
            .description("For videos saved from sites like YouTube")
            .build();
        let titles: Vec<&str> = Quality::ALL.iter().map(|q| q.title()).collect();
        let quality = adw::ComboRow::builder()
            .title("Quality")
            .model(&gtk::StringList::new(&titles))
            .build();
        quality.set_selected(
            Quality::ALL
                .iter()
                .position(|q| *q == rule.quality)
                .unwrap_or(0) as u32,
        );
        video.add(&quality);
        page.add(&video);

        let header = adw::HeaderBar::builder()
            .show_end_title_buttons(false)
            .show_start_title_buttons(false)
            .build();
        let cancel = gtk::Button::with_label("Cancel");
        let save = gtk::Button::builder()
            .label("Save")
            .css_classes(["suggested-action"])
            .build();
        header.pack_start(&cancel);
        header.pack_end(&save);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        if index.is_some() {
            let delete = gtk::Button::builder()
                .label("Delete Rule")
                .css_classes(["destructive-action"])
                .halign(gtk::Align::Center)
                .margin_bottom(12)
                .build();
            view.add_bottom_bar(&delete);
            let (weak, dialog_weak) = (Rc::downgrade(self), view.downgrade());
            delete.connect_clicked(move |_| {
                let Some(w) = weak.upgrade() else { return };
                let mut r = w.manager.rules.borrow().clone();
                if let Some(i) = index.filter(|i| *i < r.rules.len()) {
                    r.rules.remove(i);
                }
                w.save_rules(r);
                if let Some(d) = dialog_weak
                    .upgrade()
                    .and_then(|v| v.ancestor(adw::Dialog::static_type()))
                    .and_downcast::<adw::Dialog>()
                {
                    d.close();
                }
            });
        }
        view.set_content(Some(&page));
        let dialog = adw::Dialog::builder()
            .title(if index.is_some() {
                "Edit Rule"
            } else {
                "New Rule"
            })
            .content_width(480)
            .content_height(640)
            .child(&view)
            .build();

        let (fp, row, d2) = (folder_path.clone(), folder.clone(), dirs.clone());
        let win = self.window.clone();
        choose.connect_clicked(move |_| {
            let fd = gtk::FileDialog::builder()
                .title("Folder for This Rule")
                .modal(true)
                .initial_folder(&gio::File::for_path(d2.expand(&fp.borrow())))
                .build();
            let (fp, row, d3) = (fp.clone(), row.clone(), d2.clone());
            fd.select_folder(Some(&win), None::<&gio::Cancellable>, move |r| {
                if let Some(path) = r.ok().and_then(|f| f.path()) {
                    *fp.borrow_mut() = d3.short(&path);
                    row.set_subtitle(&glib::markup_escape_text(&d3.short(&path)));
                }
            });
        });
        let d = dialog.clone();
        cancel.connect_clicked(move |_| {
            d.close();
        });
        let (weak, d) = (Rc::downgrade(self), dialog.clone());
        save.connect_clicked(move |_| {
            let Some(w) = weak.upgrade() else { return };
            let edited = Rule {
                name: name.text().trim().to_string(),
                enabled: rule.enabled,
                sites: sites
                    .text()
                    .split([',', ' '])
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect(),
                kinds: kinds
                    .iter()
                    .filter(|(_, s)| s.is_active())
                    .map(|(k, _)| *k)
                    .collect(),
                folder: folder_path.borrow().clone(),
                ask: ask.is_active(),
                quality: Quality::ALL[(quality.selected() as usize).min(Quality::ALL.len() - 1)],
                open: open.is_active(),
            };
            let mut r = w.manager.rules.borrow().clone();
            match index.filter(|i| *i < r.rules.len()) {
                Some(i) => r.rules[i] = edited,
                None => r.rules.push(edited),
            }
            w.save_rules(r);
            d.close();
        });
        dialog.present(Some(&self.window));
        dialog
    }
}
