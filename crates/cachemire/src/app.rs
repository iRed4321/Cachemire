//! The UI thread's state, in one place: built once (`App::new`), then handed to each
//! module's `init` (`wire`). Work coming back from Tokio (whose closures must be `Send`, so
//! can't hold it) reaches it again with [`later`].

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use slint::ComponentHandle;
use tokio::runtime::Handle;
use tokio::task::AbortHandle;

use crate::MainWindow;
use crate::cloud::Cloud;
use crate::connections::transfer::TransferLists;
use crate::key_detail::KeyDetail;
use crate::keyspace::Keyspace;
use crate::latest::Latest;
use crate::redisql::QueryTabs;
use crate::search::SearchTabs;
use crate::tabs::Tabs;
use cachemire_core::error::{Error, SystemError};
use cachemire_core::state::AppState;

pub struct App {
    pub window: slint::Weak<MainWindow>,
    pub state: Arc<AppState>,
    pub rt: Handle,
    /// the open tabs of each connection, and which is shown
    pub tabs: RefCell<Tabs>,
    /// what each search tab and query tab holds
    pub searches: RefCell<SearchTabs>,
    pub queries: RefCell<QueryTabs>,
    /// the rows of the import/export dialog
    pub transfer: RefCell<TransferLists>,
    /// the cloud account's sign-in
    pub cloud: RefCell<Cloud>,
    /// the key panel: shows a key or a query's rows
    pub key_detail: KeyDetail,
    /// the keyspace tree
    pub keyspace: Keyspace,
    /// the connection shown: its tickets are superseded, their work stopped, once another is
    pub connection: Latest,
    /// the connection last picked, which a retry connects to ("" for none)
    pub picked: RefCell<String>,
    /// what the open dialogs about secrets will do with the answer
    pub asked: RefCell<crate::keyring_dialogs::Asked>,
    /// what the "Find Redis" dialog looks through and found
    pub browsing: RefCell<crate::cluster_browser::Browsing>,
    /// what the connection form's EKS cluster and namespace lists were read for
    pub kube_lists: RefCell<crate::connections::kube_lists::Listed>,
}

impl App {
    /// The app for `window`: the key panel and the tree made, everything else empty.
    pub fn new(window: &MainWindow, state: Arc<AppState>, rt: Handle) -> Self {
        let connection = Latest::default();
        Self {
            window: window.as_weak(),
            key_detail: crate::key_detail::init(window, state.clone(), rt.clone()),
            keyspace: Keyspace::new(window, state.clone(), rt.clone(), connection.clone()),
            connection,
            state,
            rt,
            tabs: Default::default(),
            picked: Default::default(),
            searches: Default::default(),
            queries: Default::default(),
            transfer: Default::default(),
            cloud: Default::default(),
            asked: Default::default(),
            browsing: Default::default(),
            kube_lists: Default::default(),
        }
    }
}

/// Attaches every module's handlers to `window`: the same wiring for the app and its tests.
pub fn wire(app: &Rc<App>, window: &MainWindow) {
    let (state, rt) = (&app.state, &app.rt);
    crate::install::init(window, state.clone(), rt.clone());
    crate::updates::init(window, state.clone(), rt.clone());
    crate::tabs::init(app, window);
    crate::keyspace::init(app, window);
    crate::search::init(app, window);
    crate::redisql::init(app, window);
    crate::connections::init(app, window);
    crate::cloud::init(app, window);
    crate::connections::transfer::init(window);
    crate::cloud::settings::init(window);
    crate::connections::profiles::init(app, window);
    crate::links::init(app, window);
    crate::keyring_dialogs::init(window);
    crate::host_key_dialog::init(window);
    crate::cluster_browser::init(window);
    crate::server_stats::init(state.clone(), rt.clone());
    crate::redisql::saved::init(window, state.clone());
    crate::shortcuts::init(window, state.clone());
    crate::settings::init(window, state.clone(), rt.clone());
}

thread_local! {
    static APP: OnceCell<Rc<App>> = const { OnceCell::new() };
}

/// Makes `app` the one [`with`] gives; called once, before the window runs.
pub fn install(app: App) -> Rc<App> {
    let app = Rc::new(app);
    APP.with(|cell| assert!(cell.set(app.clone()).is_ok(), "the app is installed once"));
    app
}

/// Runs `f` on the app and its window, if the window is still open. UI thread only:
/// from a callback, or a closure `slint::invoke_from_event_loop` runs.
pub fn with(f: impl FnOnce(&Rc<App>, &MainWindow)) {
    let Some(app) = APP.with(|cell| cell.get().cloned()) else { return };
    if let Some(window) = app.window.upgrade() {
        f(&app, &window);
    }
}

/// [`with`] from any thread: `f` runs on the UI thread once its event loop gets to it
/// (dropped if the loop has ended), such as a Tokio task's result going back to the window.
pub fn later(f: impl FnOnce(&Rc<App>, &MainWindow) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with(f));
}

/// Runs `task` on the runtime, then `then` with what it gave as [`later`] would; a panic
/// of the task reaches `then` as an error. Aborting the task (the handle) skips `then`.
pub fn spawn<T: Send + 'static>(
    rt: &Handle,
    task: impl Future<Output = T> + Send + 'static,
    then: impl FnOnce(&Rc<App>, &MainWindow, Result<T, Error>) + Send + 'static,
) -> AbortHandle {
    let task = rt.spawn(task);
    let abort = task.abort_handle();
    rt.spawn(async move {
        let outcome = match task.await {
            Ok(value) => Ok(value),
            Err(e) if e.is_panic() => Err(Error::from(e)),
            Err(_) => return,
        };
        later(move |app, window| then(app, window, outcome));
    });
    abort
}

/// [`spawn`] for blocking work, run on the runtime's blocking threads.
pub fn spawn_blocking<T: Send + 'static>(
    rt: &Handle,
    work: impl FnOnce() -> T + Send + 'static,
    then: impl FnOnce(&Rc<App>, &MainWindow, Result<T, Error>) + Send + 'static,
) {
    rt.spawn_blocking(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).map_err(|panic| {
            let why = panic.downcast_ref::<&str>().map(|why| why.to_string()).or_else(|| panic.downcast_ref::<String>().cloned());
            Error::from(SystemError::Panicked(why.unwrap_or_default()))
        });
        later(move |app, window| then(app, window, outcome));
    });
}
