//! The application: one [`Manager`], its D-Bus interface (exported while
//! the bus name is being taken, so a call that started Downloads finds it),
//! and the window.

use crate::manager::{Config, Manager};
use adw::subclass::prelude::*;
use gtk::{gio, glib, prelude::*};
use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct App {
        pub manager: OnceCell<Rc<Manager>>,
        pub registration: RefCell<Option<gio::RegistrationId>>,
        /// builds the configuration (tests replace it)
        pub config: RefCell<Option<Box<dyn FnOnce() -> Config>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for App {
        const NAME: &'static str = "SplashDownloadsApp";
        type Type = super::App;
        type ParentType = adw::Application;
    }

    impl ObjectImpl for App {}

    impl ApplicationImpl for App {
        fn dbus_register(&self, conn: &gio::DBusConnection, path: &str) -> Result<(), glib::Error> {
            self.parent_dbus_register(conn, path)?;
            let app = self.obj().clone();
            let weak = app.downgrade();
            let show: Rc<dyn Fn()> = Rc::new(move || {
                if let Some(app) = weak.upgrade() {
                    app.activate();
                }
            });
            let id = crate::service::register(conn, path, app.manager(), show)?;
            *self.registration.borrow_mut() = Some(id);
            Ok(())
        }

        fn dbus_unregister(&self, conn: &gio::DBusConnection, path: &str) {
            if let Some(id) = self.registration.borrow_mut().take() {
                let _ = conn.unregister_object(id);
            }
            self.parent_dbus_unregister(conn, path);
        }

        fn shutdown(&self) {
            if let Some(m) = self.manager.get() {
                m.shutdown();
            }
            self.parent_shutdown();
        }
    }

    impl GtkApplicationImpl for App {}
    impl AdwApplicationImpl for App {}
}

glib::wrapper! {
    pub struct App(ObjectSubclass<imp::App>)
        @extends adw::Application, gtk::Application, gio::Application,
        @implements gio::ActionGroup, gio::ActionMap;
}

impl App {
    pub fn new(
        id: &str,
        flags: gio::ApplicationFlags,
        config: impl FnOnce() -> Config + 'static,
    ) -> App {
        let app: App = glib::Object::builder()
            .property("application-id", id)
            .property("flags", flags)
            .build();
        *app.imp().config.borrow_mut() = Some(Box::new(config));
        app
    }

    /// The manager, made on first use (D-Bus registration comes before
    /// startup).
    pub fn manager(&self) -> Rc<Manager> {
        self.imp()
            .manager
            .get_or_init(|| {
                let config = self
                    .imp()
                    .config
                    .borrow_mut()
                    .take()
                    .map_or_else(Config::from_env, |f| f());
                let m = Manager::new(config);
                m.set_app(self);
                m
            })
            .clone()
    }
}
