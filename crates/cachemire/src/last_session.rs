//! The connection the app was closed on, with its tabs and the folders open in its
//! tree (`last_session.json`, next to the settings): written at exit and while the app
//! runs, and reopened at the next start when the settings ask for it.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::MainWindow;
use crate::app::App;
use cachemire_core::aws;
use cachemire_core::persist::{self, Loaded};
use cachemire_core::state::AppState;

const FILE: &str = "last_session.json";
/// How often the session is written while the app runs, when it changed.
const SAVE_INTERVAL: Duration = Duration::from_secs(30);

thread_local! {
    // what was last written, so an unchanged session isn't written again
    static WRITTEN: RefCell<Option<LastSession>> = const { RefCell::new(None) };
    // the connection to get back to, until the startup update check lets it
    static WAITING: RefCell<Option<Waiting>> = const { RefCell::new(None) };
}

/// The last session's connection, and the connect attempt counted at start (one made
/// since by the user wins).
struct Waiting {
    connection: String,
    cloud_profile: String,
    attempt: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum SavedTab {
    Key { name: String },
    Query { text: String },
    Search { query: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LastSession {
    connection: String,
    // the AWS profile a cloud connection is listed under ("" for a saved connection)
    #[serde(default)]
    cloud_profile: String,
    #[serde(default)]
    tabs: Vec<SavedTab>,
    // the index in `tabs` of the active one
    #[serde(default)]
    active: Option<usize>,
    #[serde(default)]
    open_folders: Vec<String>,
}

fn path(state: &AppState) -> PathBuf {
    state.settings.lock().file_path().with_file_name(FILE)
}

/// Drops what was kept of the last session.
pub fn forget(state: &AppState) {
    WRITTEN.take();
    if let Err(e) = std::fs::remove_file(path(state))
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("can't remove {FILE}: {e}");
    }
}

/// At exit: keeps the connection in use, its tabs and its open folders, when the
/// settings ask for it. With none in use (a restore still under way, a failed
/// attempt), what was kept stays; a disconnect drops it ([`forget`]).
pub fn save(app: &App, window: &MainWindow) {
    if !app.state.settings.lock().restore_session() {
        forget(&app.state);
        return;
    }
    let connection = window.connection_id().to_string();
    if connection.is_empty() {
        return;
    }
    let (open, active) = crate::tabs::open_tabs(app, window);
    let tabs: Vec<SavedTab> = open
        .iter()
        .map(|id| {
            if crate::search::is_search_id(id) {
                SavedTab::Search { query: app.searches.borrow().query(id).unwrap_or_default().to_string() }
            } else if crate::redisql::is_query_id(id) {
                SavedTab::Query { text: app.queries.borrow().text(id).unwrap_or_default().to_string() }
            } else {
                SavedTab::Key { name: id.clone() }
            }
        })
        .collect();
    let cloud_profile = if connection.starts_with(aws::ID_PREFIX) { app.cloud.borrow().profile().to_string() } else { String::new() };
    let session = LastSession {
        active: active.and_then(|active| open.iter().position(|id| *id == active)),
        open_folders: crate::keyspace::open_folders(app),
        connection,
        cloud_profile,
        tabs,
    };
    if WRITTEN.with_borrow(|written| written.as_ref() == Some(&session)) {
        return;
    }
    match persist::save(&path(&app.state), &session) {
        Ok(()) => WRITTEN.set(Some(session)),
        Err(e) => tracing::warn!("can't save the last session: {e}"),
    }
}

/// Saves the session every [`SAVE_INTERVAL`] as `save` would, so a crash loses little of it.
pub fn keep_saved() {
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, SAVE_INTERVAL, || crate::app::with(|app, window| save(app, window)));
    std::mem::forget(timer);
}

/// At start, when the settings ask for it: the last session's tabs and folders wait
/// for its connection, which is connected to once no update is being looked for or offered.
pub fn restore(app: &App, window: &MainWindow) {
    if !app.state.settings.lock().restore_session() {
        return;
    }
    let session = match persist::load::<LastSession>(&path(&app.state)) {
        Loaded::Read(session) => session,
        Loaded::Missing => return,
        Loaded::Unusable(why) => {
            tracing::warn!("{FILE} can't be read ({why})");
            return;
        }
    };
    let is_cloud = session.connection.starts_with(aws::ID_PREFIX);
    if !is_cloud && app.state.connections.lock().get(&session.connection).is_none() {
        return;
    }
    let open: Vec<String> = session
        .tabs
        .into_iter()
        .map(|tab| match tab {
            SavedTab::Key { name } => name,
            SavedTab::Query { text } => app.queries.borrow_mut().create(text),
            SavedTab::Search { query } => app.searches.borrow_mut().create(query),
        })
        .collect();
    let active = session.active.and_then(|i| open.get(i).cloned()).or_else(|| open.first().cloned());
    app.tabs.borrow_mut().park(&session.connection, open, active);
    crate::keyspace::park_folders(app, &session.connection, session.open_folders);
    let attempt = app.state.connect_attempt.load(Ordering::SeqCst);
    WAITING.set(Some(Waiting { connection: session.connection, cloud_profile: session.cloud_profile, attempt }));
    if crate::updates::holds_session() {
        tracing::info!("the last session waits for the update check");
    } else {
        reconnect(app, window);
    }
}

/// Connects to the last session's connection (a cloud one once signed in and listed), unless
/// the user connected, picked an AWS profile or turned the setting off since the start.
pub fn reconnect(app: &App, window: &MainWindow) {
    let Some(Waiting { connection, cloud_profile, attempt }) = WAITING.take() else { return };
    let moved_on = app.state.connect_attempt.load(Ordering::SeqCst) != attempt || app.cloud.borrow().in_use();
    if moved_on || !app.state.settings.lock().restore_session() {
        tracing::info!(%connection, "the last session isn't restored: something else was picked since the start");
        return;
    }
    let is_cloud = connection.starts_with(aws::ID_PREFIX);
    if !is_cloud && app.state.connections.lock().get(&connection).is_none() {
        return;
    }
    tracing::info!(%connection, "restoring the last session");
    if is_cloud {
        crate::cloud::resume(app, window, cloud_profile, connection);
    } else {
        crate::connections::connect_to(window, app.state.clone(), &app.rt, connection, true);
    }
}
