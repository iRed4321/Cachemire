//! The app's notifications: messages shown at the window's bottom right until dismissed (or 5 s
//! without the pointer on them, when they have no button: `NotificationCard`), with a link that
//! opens in the browser and a button, each if it has one. Nothing goes to the system's.

use std::cell::{Cell, RefCell};
use std::fmt::Display;
use std::rc::Rc;
use std::time::Duration;

use rustc_hash::FxHashMap;
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::{MainWindow, NotificationData, Notifications};

/// How long a leaving notification slides out (the `animate` of `NotificationCard`).
const LEAVING_FOR: Duration = Duration::from_millis(250);

/// A notification to show.
pub struct Notice {
    title: String,
    text: String,
    /// the link's label, and where it leads
    link: Option<(String, String)>,
    /// the button's label, and what it does once the notification is dismissed
    action: Option<(String, Rc<dyn Fn()>)>,
}

impl Notice {
    pub fn new(title: impl Into<String>, text: impl Into<String>) -> Self {
        Self { title: title.into(), text: text.into(), link: None, action: None }
    }

    /// Adds a link labeled `label` that opens `url` in the browser.
    pub fn link(mut self, label: impl Into<String>, url: impl Into<String>) -> Self {
        self.link = Some((label.into(), url.into()));
        self
    }

    /// Adds a button labeled `label` that dismisses the notification, then runs `run`.
    pub fn action(mut self, label: impl Into<String>, run: impl Fn() + 'static) -> Self {
        self.action = Some((label.into(), Rc::new(run)));
        self
    }
}

/// What a shown notification leads to.
#[derive(Default)]
struct Targets {
    link: Option<String>,
    action: Option<Rc<dyn Fn()>>,
}

thread_local! {
    static SHOWN: Rc<VecModel<NotificationData>> = Rc::new(VecModel::default());
    static TARGETS: RefCell<FxHashMap<i32, Targets>> = RefCell::default();
    static NEXT_ID: Cell<i32> = const { Cell::new(1) };
}

#[cfg(test)]
thread_local! {
    // the title and text of the last notification shown, for the tests to read
    static LAST: RefCell<String> = const { RefCell::new(String::new()) };
}

/// The title and text of the last notification shown on this thread, taken.
#[cfg(test)]
pub fn take_last() -> String {
    LAST.take()
}

pub fn init(window: &MainWindow) {
    // a settings or connections file its writer thread couldn't write
    cachemire_core::persist::on_save_failure(|path, error| {
        tracing::error!("couldn't save {}: {error}", path.display());
        let reason = crate::error::Localize::localized(error);
        crate::app::later(move |_, _| failed(crate::t!("Saving failed"), reason));
    });
    let notifications = window.global::<Notifications>();
    notifications.set_items(ModelRc::from(SHOWN.with(Rc::clone)));
    notifications.on_dismissed(dismiss);
    notifications.on_link_clicked(|id| {
        let Some(url) = TARGETS.with_borrow(|targets| targets.get(&id).and_then(|target| target.link.clone())) else { return };
        if let Err(e) = open::that_detached(&url) {
            tracing::warn!("can't open {url}: {e}");
        }
    });
    notifications.on_action_clicked(|id| {
        let action = TARGETS.with_borrow(|targets| targets.get(&id).and_then(|target| target.action.clone()));
        dismiss(id);
        if let Some(action) = action {
            action();
        }
    });
}

/// Shows `notice` under those already shown; returns its id. UI thread only.
pub fn show(notice: Notice) -> i32 {
    let id = NEXT_ID.replace(NEXT_ID.get() + 1);
    tracing::info!(title = %notice.title, text = %notice.text, "notification shown");
    #[cfg(test)]
    LAST.set(format!("{}\n{}", notice.title, notice.text));
    let (link, link_url) = notice.link.unzip();
    let (action, run) = notice.action.unzip();
    TARGETS.with_borrow_mut(|targets| targets.insert(id, Targets { link: link_url, action: run }));
    SHOWN.with(|shown| {
        shown.push(NotificationData {
            id,
            title: notice.title.into(),
            text: notice.text.into(),
            link: link.unwrap_or_default().into(),
            action: action.unwrap_or_default().into(),
            leaving: false,
        })
    });
    id
}

/// Shows that `what` failed, and why. UI thread only.
pub fn failed(what: impl Into<String>, error: impl Display) {
    show(Notice::new(what, error.to_string()));
}

/// Slides the notification `id` out, if it's still shown, then takes it away. UI thread only.
pub fn dismiss(id: i32) {
    TARGETS.with_borrow_mut(|targets| targets.remove(&id));
    SHOWN.with(|shown| {
        let Some(at) = shown.iter().position(|data| data.id == id && !data.leaving) else { return };
        let Some(data) = shown.row_data(at) else { return };
        shown.set_row_data(at, NotificationData { leaving: true, ..data });
        slint::Timer::single_shot(LEAVING_FOR, move || {
            SHOWN.with(|shown| {
                if let Some(at) = shown.iter().position(|data| data.id == id) {
                    shown.remove(at);
                }
            })
        });
    });
}
