//! The About page's update check, also made at startup when the setting asks (then offered in a
//! notification): looks for a newer release on the picked channel (stable, or betas too), then installs
//! it (Windows: in the app's place for a user install, in the background if asked, else by its MSI).

use crate::error::Localize;
use std::cell::{Cell, RefCell};
use std::sync::Arc;

use crate::t;
use semver::Version;
use slint::ComponentHandle;

use crate::notifications::{self, Notice};
use crate::{About, MainWindow};
use cachemire_core::install;
use cachemire_core::state::AppState;
use cachemire_core::updates::{self, Channel, Release};

thread_local! {
    // the newer release the last check found; UI thread only
    static FOUND: RefCell<Option<Release>> = const { RefCell::new(None) };
    // the version put in the running executable's place, and whether the app opens again for it
    static UPDATED: RefCell<Option<Version>> = const { RefCell::new(None) };
    static RESTART: Cell<bool> = const { Cell::new(false) };
    // the notification of the download its offer started, which tells how it went instead
    static DOWNLOADING: Cell<Option<i32>> = const { Cell::new(None) };
}

/// What looks for an update.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Asked {
    /// the About page's button
    ByButton,
    /// the app's start, which offers what it finds in a notification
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

/// Tells why the download failed: on the About page, and in a notification when one started it.
fn download_failed(about: &About, error: String) {
    if let Some(id) = DOWNLOADING.take() {
        notifications::dismiss(id);
        notifications::failed(t!("Couldn't download the update"), &error);
    }
    say(about, t!("Couldn't download the update: %{error}", error = error).into_owned(), false);
}

/// The page of the release `version` on GitHub.
fn release_page(version: &str) -> String {
    format!("{}/releases/tag/v{version}", updates::repo_url())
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

/// Offers `release` on the About page, and `at_startup` in a notification too: its button downloads
/// and installs it (Windows), its link leads to the release's page.
pub(crate) fn show_found(window: &MainWindow, release: Release, at_startup: bool) {
    let about = window.global::<About>();
    let version = release.version.to_string();
    say(&about, t!("Version %{version} is available.", version = version).into_owned(), false);
    about.set_update_available(true);
    let page = release.page.clone();
    FOUND.set(Some(release));
    if !at_startup {
        return;
    }
    let text = t!("You're on version %{version}.", version = env!("CARGO_PKG_VERSION"));
    let mut notice = Notice::new(t!("Version %{version} is available", version = version), text);
    if cfg!(windows) {
        let weak = window.as_weak();
        notice = notice.action(t!("Download and install"), move || {
            let Some(window) = weak.upgrade() else { return };
            let text = t!("Downloading version %{version}...", version = version);
            DOWNLOADING.set(Some(notifications::show(Notice::new(text, t!("Cachemire closes to install it, then opens again.")))));
            window.global::<About>().invoke_download();
        });
    }
    notifications::show(notice.link(t!("See what's new"), page));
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
                    about.set_restart_ready(!restart);
                    if restart {
                        RESTART.set(true);
                        let _ = slint::quit_event_loop();
                    }
                }
                Err(error) => {
                    tracing::warn!("the update failed: {error}");
                    show_found(window, release, false);
                    if restart {
                        download_failed(&about, error);
                    }
                }
            }
        });
    });
}

fn ready(version: &Version) -> String {
    t!("Version %{version} is ready: it runs the next time Cachemire starts.", version = version.to_string()).into_owned()
}

/// Notifies that the app was updated since it last ran, whatever updated it, and remembers the
/// version running. Not on the `first_start`, nor for a development build.
pub fn announce_update(state: &AppState, first_start: bool) {
    let current = current_version();
    if Channel::of(&current) == Channel::Dev {
        return;
    }
    let mut settings = state.settings.lock();
    let last = settings.last_version().to_string();
    // nothing recorded yet: the version before ran without recording it, unless nothing ran
    let updated = if last.is_empty() { !first_start } else { Version::parse(&last).is_ok_and(|last| last < current) };
    if last != current.to_string()
        && let Err(e) = settings.set_last_version(&current.to_string())
    {
        tracing::warn!("can't record the version running: {e}");
    }
    drop(settings);
    if updated {
        let version = current.to_string();
        let text = t!("You're now on version %{version}.", version = version);
        notifications::show(Notice::new(t!("Cachemire was updated"), text).link(t!("See what's new"), release_page(&version)));
    }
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
/// About page. At startup, only a newer release is shown, and it's offered in a notification or installs itself.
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
        let found = check.await;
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
                (_, Ok(Some(release))) => show_found(window, release, asked == Asked::AtStartup),
                // nothing to say unasked
                (Asked::AtStartup, _) => {}
                (_, Ok(None)) => {
                    let text = UPDATED.with_borrow(|updated| updated.as_ref().map(ready));
                    say(&about, text.unwrap_or_else(|| t!("Cachemire is up to date.").into_owned()), false);
                }
                (_, Err(error)) => say(&about, t!("Couldn't check for updates: %{error}", error = error).into_owned(), false),
            }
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
            Asked::AtStartup
        };
        look_for_update(window.as_weak(), &rt, channel(&state), asked);
    }

    // the title bar's button, once an update is in place: closes, then opens as the new version
    about.on_restart_requested(|| {
        tracing::info!("restarting for the update");
        RESTART.set(true);
        let _ = slint::quit_event_loop();
    });

    about.on_open_repo(|| {
        let _ = open::that_detached(updates::repo_url());
    });
    about.on_open_logs(|| {
        if let Err(error) = crate::logging::open_dir() {
            tracing::warn!("can't open the log folder: {error}");
            notifications::failed(t!("Couldn't open the log folder"), error);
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
                    Err(error) => download_failed(&window.global::<About>(), error),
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
