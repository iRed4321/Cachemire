//! The About page's update check, also made at start and every hour when the setting asks (then offered
//! in a notification): looks for a newer release on the picked channel (stable, or betas too), then installs
//! it (Windows: in the app's place for a user install, in the background if asked, else by its MSI).

use crate::error::Localize;
use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::Duration;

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

/// How often the automatic check looks again after the one at start.
const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);

/// What looks for an update.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Asked {
    /// the About page's button
    ByButton,
    /// the check at start or every hour, which offers what it finds in a notification
    Automatically,
    /// the check at start or every hour, which installs what it finds without a word
    InBackground,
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

/// The found release's download: an update in place, the installer run, or its page opened.
fn download(window: &MainWindow, rt: &tokio::runtime::Handle) {
    let about = window.global::<About>();
    let Some(release) = FOUND.with_borrow(Clone::clone) else { return };
    if install::kind().updates_itself() {
        return update(window, rt, release, true);
    }
    if release.installer.is_none() || !cfg!(windows) {
        if let Err(error) = open::that_detached(&release.page) {
            say(&about, t!("Couldn't open the browser: %{error}", error = error.to_string()).into_owned(), false);
        }
        return;
    }
    say(&about, t!("Downloading version %{version}...", version = release.version.to_string()).into_owned(), true);
    let download = move || launch(&release.version);
    crate::app::spawn_blocking(rt, download, |_, window, installed| match installed.map_err(|e| e.to_string()).flatten() {
        // the installer replaces the app's files: it must not be running
        Ok(()) => {
            let _ = slint::quit_event_loop();
        }
        Err(error) => download_failed(&window.global::<About>(), error),
    });
}

/// Offers `release` on the About page, and with `notify` in a notification too: its button downloads
/// and installs it (Windows), its link leads to the release's page.
pub(crate) fn show_found(window: &MainWindow, release: Release, notify: bool) {
    let about = window.global::<About>();
    let version = release.version.to_string();
    say(&about, t!("Version %{version} is available.", version = version).into_owned(), false);
    about.set_update_available(true);
    let page = release.page.clone();
    FOUND.set(Some(release));
    if !notify {
        return;
    }
    let text = t!("You're on version %{version}.", version = env!("CARGO_PKG_VERSION"));
    let mut notice = Notice::new(t!("Version %{version} is available", version = version), text);
    if cfg!(windows) {
        notice = notice.action(t!("Download and install"), move || {
            let text = t!("Downloading version %{version}...", version = version);
            DOWNLOADING.set(Some(notifications::show(Notice::new(text, t!("Cachemire closes to install it, then opens again.")))));
            crate::app::with(|app, window| download(window, &app.rt));
        });
    }
    notifications::show(notice.link(t!("See what's new"), page));
}

/// Puts `release` in the running executable's place off the UI thread; with `restart`, the app
/// then closes and opens again as the new version.
fn update(window: &MainWindow, rt: &tokio::runtime::Handle, release: Release, restart: bool) {
    let version = release.version.clone();
    say(&window.global::<About>(), t!("Downloading version %{version}...", version = version.to_string()).into_owned(), true);
    crate::app::spawn_blocking(
        rt,
        move || replace_executable(&version),
        move |_, window, installed| {
            let about = window.global::<About>();
            match installed.map_err(|e| e.to_string()).flatten() {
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
        },
    );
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
/// About page. Automatically, only a newer release not offered yet is shown, in a notification, or installs itself.
fn look_for_update(rt: &tokio::runtime::Handle, channel: Channel, asked: Asked) {
    let current = installed_version();
    let handle = rt.clone();
    let check = move || updates::newer_release(&current, channel);
    crate::app::spawn_blocking(rt, check, move |_, window, found| {
        let found = found.map_err(|e| e.to_string()).and_then(|r| r.map_err(|e| e.to_string()));
        match &found {
            Ok(Some(release)) => tracing::info!(version = %release.version, ?asked, "an update is available"),
            Ok(None) => tracing::info!(?asked, "no update available"),
            Err(error) => tracing::warn!(?asked, "the update check failed: {error}"),
        }
        let about = window.global::<About>();
        match (asked, found) {
            // unless the About page is at work by now: the next start does it
            (Asked::InBackground, Ok(Some(release))) if !about.get_busy() => update(window, &handle, release, false),
            (Asked::InBackground, _) => {}
            // the About page at work, or this release offered already
            (Asked::Automatically, Ok(Some(release))) if about.get_busy() || offered(&release.version) => {}
            (_, Ok(Some(release))) => show_found(window, release, asked == Asked::Automatically),
            // nothing to say unasked
            (Asked::Automatically, _) => {}
            (_, Ok(None)) => {
                let text = UPDATED.with_borrow(|updated| updated.as_ref().map(ready));
                say(&about, text.unwrap_or_else(|| t!("Cachemire is up to date.").into_owned()), false);
            }
            (_, Err(error)) => say(&about, t!("Couldn't check for updates: %{error}", error = error).into_owned(), false),
        }
    });
}

/// Whether `version` is the release the About page offers already.
fn offered(version: &Version) -> bool {
    FOUND.with_borrow(|found| found.as_ref().is_some_and(|found| found.version == *version))
}

/// The check at start and every hour, when the setting asks: what it finds installs itself if
/// updates in the background are on and the install can replace itself, else it's offered.
fn check_automatically(state: &AppState, rt: &tokio::runtime::Handle) {
    let settings = state.settings.lock();
    if !settings.check_updates_automatically() {
        return;
    }
    let asked = if settings.background_updates() && install::kind().updates_itself() { Asked::InBackground } else { Asked::Automatically };
    drop(settings);
    look_for_update(rt, channel(state), asked);
}

pub fn init(window: &MainWindow, state: Arc<AppState>, rt: tokio::runtime::Handle) {
    let about = window.global::<About>();
    about.set_version(env!("CARGO_PKG_VERSION").into());
    about.set_channel(segment(channel(&state)));
    about.set_download_label(if cfg!(windows) { t!("Download and install") } else { t!("Open the release page") }.as_ref().into());

    if Channel::of(&current_version()) != Channel::Dev {
        check_automatically(&state, &rt);
        let (state, rt) = (state.clone(), rt.clone());
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, CHECK_EVERY, move || check_automatically(&state, &rt));
        std::mem::forget(timer);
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
            look_for_update(&rt, channel(&state), Asked::ByButton);
        }
    });

    about.on_download(|| crate::app::with(|app, window| download(window, &app.rt)));
}

#[cfg(windows)]
fn replace_executable(version: &Version) -> Result<(), String> {
    install::update(version).map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn replace_executable(_version: &Version) -> Result<(), String> {
    Err(String::new())
}

/// Downloads the MSI of `version` and starts the helper that installs it once the app closed,
/// then opens it again (see `install::update_system`).
#[cfg(windows)]
fn launch(version: &Version) -> Result<(), String> {
    install::close_then_update_system(version).map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn launch(_version: &Version) -> Result<(), String> {
    Err(String::new())
}
