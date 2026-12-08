//! The About page's update check, also made at startup when the setting asks: looks for a newer
//! release on the picked channel (stable, or betas too), then installs it (Windows: in the app's
//! place for a user install, in the background if asked, else by its MSI) or opens its page.

use crate::error::Localize;
use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::Duration;

use crate::t;
use semver::Version;
use slint::ComponentHandle;

use crate::{About, MainWindow, Preferences, SettingsCategory};
use cachemire_core::install;
use cachemire_core::state::AppState;
use cachemire_core::updates::{self, Channel, Release};

/// How long the startup check may take: the last session waits for it.
const STARTUP_LIMIT: Duration = Duration::from_secs(10);

/// Where the startup check is; the last session reconnects once it is `Done`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Startup {
    Looking,
    /// an update was found: its page is open, or it is being downloaded
    Offered,
    Done,
}

thread_local! {
    static STARTUP: Cell<Startup> = const { Cell::new(Startup::Done) };
    // the newer release the last check found; UI thread only
    static FOUND: RefCell<Option<Release>> = const { RefCell::new(None) };
    // the version put in the running executable's place, and whether the app opens again for it
    static UPDATED: RefCell<Option<Version>> = const { RefCell::new(None) };
    static RESTART: Cell<bool> = const { Cell::new(false) };
}

/// What looks for an update.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Asked {
    /// the About page's button
    ByButton,
    /// the app's start, which opens the About page on what it finds
    AtStartup,
    /// the app's start, which installs what it finds without a word
    InBackground,
}

/// Runs `f` on the UI thread with the window.
fn on_ui(weak: slint::Weak<MainWindow>, f: impl FnOnce(&MainWindow) + Send + 'static) {
    let _ = weak.upgrade_in_event_loop(move |window| f(&window));
}

fn say(about: &About, status: String, busy: bool) {
    about.set_status(status.into());
    about.set_busy(busy);
}

/// Whether the last session must wait: an update is being looked for at startup, or offered.
pub(crate) fn holds_session() -> bool {
    STARTUP.get() != Startup::Done
}

/// Lets the last session reconnect.
fn release_session() {
    STARTUP.set(Startup::Done);
    crate::app::with(|app, window| crate::last_session::reconnect(app, window));
}

/// Lets the last session reconnect once the update offered at startup was turned down: the
/// settings window is closed and nothing is being downloaded.
fn release_if_declined(window: &MainWindow) {
    if STARTUP.get() == Startup::Offered && !window.global::<Preferences>().get_open() && !window.global::<About>().get_busy() {
        release_session();
    }
}

/// The version running, `0.0.0` if it can't be read.
fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or_else(|_| Version::new(0, 0, 0))
}

/// The version of the installed executable, which an update may have replaced since the start.
pub fn installed_version() -> Version {
    UPDATED.with_borrow(Clone::clone).unwrap_or_else(current_version)
}

/// The channel the check follows: the one picked, else the running build's (stable for a dev build).
fn channel(state: &AppState) -> Channel {
    state.settings.lock().update_channel().unwrap_or(match Channel::of(&current_version()) {
        Channel::Beta => Channel::Beta,
        Channel::Stable | Channel::Dev => Channel::Stable,
    })
}

/// The toggle's segment of `channel`.
fn segment(channel: Channel) -> i32 {
    i32::from(channel == Channel::Beta)
}

/// Offers `release` on the About page, which the settings window opens on `at_startup`.
pub(crate) fn show_found(window: &MainWindow, release: Release, at_startup: bool) {
    let about = window.global::<About>();
    say(&about, t!("Version %{version} is available.", version = release.version.to_string()).into_owned(), false);
    about.set_update_available(true);
    FOUND.set(Some(release));
    if at_startup {
        window.global::<Preferences>().invoke_show(SettingsCategory::About);
    }
}

/// Puts `release` in the running executable's place off the UI thread; with `restart`, the app
/// then closes and opens again as the new version.
fn update(window: &MainWindow, rt: &tokio::runtime::Handle, release: Release, restart: bool) {
    let version = release.version.clone();
    say(&window.global::<About>(), t!("Downloading version %{version}...", version = version.to_string()).into_owned(), true);
    let weak = window.as_weak();
    rt.spawn(async move {
        let installed = tokio::task::spawn_blocking(move || replace_executable(&version)).await.map_err(|e| e.to_string()).and_then(|r| r);
        on_ui(weak, move |window| {
            let about = window.global::<About>();
            match installed {
                Ok(()) => {
                    let version = release.version;
                    tracing::info!(%version, restart, "the update is in place");
                    say(&about, ready(&version), false);
                    about.set_update_available(false);
                    FOUND.take();
                    UPDATED.set(Some(version));
                    if restart {
                        RESTART.set(true);
                        let _ = slint::quit_event_loop();
                    }
                }
                Err(error) => {
                    tracing::warn!("the update failed: {error}");
                    show_found(window, release, false);
                    if restart {
                        say(&about, t!("Couldn't download the update: %{error}", error = error).into_owned(), false);
                        release_if_declined(window);
                    }
                }
            }
        });
    });
}

fn ready(version: &Version) -> String {
    t!("Version %{version} is ready: it runs the next time Cachemire starts.", version = version.to_string()).into_owned()
}

/// Opens the app again if it closed for its update, once everything is saved.
pub fn restart_if_updated() {
    #[cfg(windows)]
    if RESTART.get()
        && let Err(e) = std::env::current_exe().and_then(|exe| install::start(&exe, None))
    {
        tracing::error!("can't open the updated app: {e}");
    }
}

/// Looks for a newer release on `channel` off the UI thread, and shows what it found on the
/// About page. At startup, only a newer release is shown, and it opens the page or installs itself.
fn look_for_update(weak: slint::Weak<MainWindow>, rt: &tokio::runtime::Handle, channel: Channel, asked: Asked) {
    let current = installed_version();
    let handle = rt.clone();
    rt.spawn(async move {
        let check = async move {
            tokio::task::spawn_blocking(move || updates::newer_release(&current, channel))
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r.map_err(|e| e.to_string()))
        };
        let found = if asked == Asked::AtStartup {
            tokio::time::timeout(STARTUP_LIMIT, check).await.unwrap_or_else(|_| Err("no answer in time".to_string()))
        } else {
            check.await
        };
        match &found {
            Ok(Some(release)) => tracing::info!(version = %release.version, ?asked, "an update is available"),
            Ok(None) => tracing::info!(?asked, "no update available"),
            Err(error) => tracing::warn!(?asked, "the update check failed: {error}"),
        }
        on_ui(weak, move |window| {
            let about = window.global::<About>();
            match (asked, found) {
                // unless the About page is at work by now: the next start does it
                (Asked::InBackground, Ok(Some(release))) if !about.get_busy() => update(window, &handle, release, false),
                (Asked::InBackground, _) => {}
                (_, Ok(Some(release))) => {
                    if asked == Asked::AtStartup {
                        STARTUP.set(Startup::Offered);
                    }
                    show_found(window, release, asked == Asked::AtStartup);
                }
                // nothing to say unasked
                (Asked::AtStartup, _) => release_session(),
                (_, Ok(None)) => {
                    let text = UPDATED.with_borrow(|updated| updated.as_ref().map(ready));
                    say(&about, text.unwrap_or_else(|| t!("Cachemire is up to date.").into_owned()), false);
                }
                (_, Err(error)) => say(&about, t!("Couldn't check for updates: %{error}", error = error).into_owned(), false),
            }
            release_if_declined(window);
        });
    });
}

pub fn init(window: &MainWindow, state: Arc<AppState>, rt: tokio::runtime::Handle) {
    let about = window.global::<About>();
    about.set_version(env!("CARGO_PKG_VERSION").into());
    about.set_channel(segment(channel(&state)));
    about.set_download_label(if cfg!(windows) { t!("Download and install") } else { t!("Open the release page") }.as_ref().into());

    if state.settings.lock().check_updates_at_startup() && Channel::of(&current_version()) != Channel::Dev {
        let asked = if state.settings.lock().background_updates() && install::kind().updates_itself() {
            Asked::InBackground
        } else {
            STARTUP.set(Startup::Looking);
            Asked::AtStartup
        };
        look_for_update(window.as_weak(), &rt, channel(&state), asked);
    }
    window.global::<Preferences>().on_closed({
        let weak = window.as_weak();
        move || {
            if let Some(window) = weak.upgrade() {
                release_if_declined(&window);
            }
        }
    });

    about.on_open_repo(|| {
        let _ = open::that_detached(updates::repo_url());
    });
    about.on_open_logs({
        let weak = window.as_weak();
        move || {
            if let (Err(error), Some(window)) = (crate::logging::open_dir(), weak.upgrade()) {
                tracing::warn!("can't open the log folder: {error}");
                crate::toast::show(&window, &t!("Couldn't open the log folder: %{error}", error = error.to_string()));
            }
        }
    });

    // another channel: what the last check found was for the previous one
    about.on_channel_picked({
        let (weak, state) = (window.as_weak(), state.clone());
        move |index| {
            let Some(window) = weak.upgrade() else { return };
            let about = window.global::<About>();
            let picked = if index == 1 { Channel::Beta } else { Channel::Stable };
            if let Err(e) = state.settings.lock().set_update_channel(picked) {
                return say(&about, e.localized(), false);
            }
            tracing::info!(channel = picked.code(), "update channel picked");
            about.set_channel(segment(picked));
            FOUND.take();
            about.set_update_available(false);
            say(&about, String::new(), false);
        }
    });

    about.on_check({
        let (weak, rt) = (window.as_weak(), rt.clone());
        move || {
            let Some(window) = weak.upgrade() else { return };
            let about = window.global::<About>();
            FOUND.take();
            about.set_update_available(false);
            let current = current_version();
            if Channel::of(&current) == Channel::Dev {
                return say(&about, t!("This is the development version: it doesn't look for updates.").into_owned(), false);
            }
            say(&about, t!("Checking for updates...").into_owned(), true);
            look_for_update(weak.clone(), &rt, channel(&state), Asked::ByButton);
        }
    });

    about.on_download({
        let (weak, rt) = (window.as_weak(), rt);
        move || {
            let Some(window) = weak.upgrade() else { return };
            let about = window.global::<About>();
            let Some(release) = FOUND.with_borrow(Clone::clone) else { return };
            if install::kind().updates_itself() {
                return update(&window, &rt, release, true);
            }
            let Some(installer) = release.installer.clone().filter(|_| cfg!(windows)) else {
                if let Err(error) = open::that_detached(&release.page) {
                    say(&about, t!("Couldn't open the browser: %{error}", error = error.to_string()).into_owned(), false);
                }
                return;
            };
            say(&about, t!("Downloading version %{version}...", version = release.version.to_string()).into_owned(), true);
            let weak = weak.clone();
            rt.spawn(async move {
                let sha256 = release.installer_sha256;
                let installed = tokio::task::spawn_blocking(move || launch(&installer, sha256.as_deref()))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r);
                on_ui(weak, move |window| match installed {
                    // the installer replaces the app's files: it must not be running
                    Ok(()) => {
                        let _ = slint::quit_event_loop();
                    }
                    Err(error) => {
                        say(&window.global::<About>(), t!("Couldn't download the update: %{error}", error = error).into_owned(), false);
                        release_if_declined(window);
                    }
                });
            });
        }
    });
}

#[cfg(windows)]
fn replace_executable(version: &Version) -> Result<(), String> {
    install::update(version).map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn replace_executable(_version: &Version) -> Result<(), String> {
    Err(String::new())
}

#[cfg(windows)]
fn launch(url: &str, sha256: Option<&str>) -> Result<(), String> {
    let app = std::env::current_exe().map_err(|e| e.to_string())?;
    updates::download_installer(url, sha256).and_then(|installer| updates::run_installer(&installer, &app)).map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn launch(_url: &str, _sha256: Option<&str>) -> Result<(), String> {
    Err(String::new())
}
