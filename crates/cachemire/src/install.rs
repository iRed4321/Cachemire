//! How the app is installed on Windows (see `cachemire_core::install`): the About page's switch
//! between the user and the system install, and the work the app's own executable is started for.

use std::sync::Arc;

use slint::ComponentHandle;

use crate::{About, InstallKind, MainWindow};
use cachemire_core::install::{self, Kind};
use cachemire_core::state::AppState;

/// Shows how the app is installed on the About page, and wires its switch button.
pub fn init(window: &MainWindow, state: Arc<AppState>, rt: tokio::runtime::Handle) {
    let kind = install::kind();
    let about = window.global::<About>();
    about.set_install(match kind {
        Kind::User => InstallKind::User,
        Kind::System => InstallKind::System,
        Kind::Portable => InstallKind::Portable,
        Kind::Other => InstallKind::Other,
    });
    #[cfg(windows)]
    windows::init(window, kind, state, rt);
    #[cfg(not(windows))]
    let _ = (state, rt);
}

#[cfg(windows)]
pub use windows::run_task;

#[cfg(windows)]
mod windows {
    use super::*;
    use crate::notifications::{self, Notice};
    use crate::t;
    use cachemire_core::install::{InstallError, Switched};
    use cachemire_core::state::{InstanceLock, lock_instance};
    use rfd::{MessageButtons, MessageDialogResult, MessageLevel};

    const VERSION: &str = env!("CARGO_PKG_VERSION");

    pub fn init(window: &MainWindow, kind: Kind, state: Arc<AppState>, rt: tokio::runtime::Handle) {
        let about = window.global::<About>();
        if let Some(done) = install::switched() {
            let text = match kind {
                _ if !done => t!("The switch wasn't made: Cachemire is installed as before."),
                Kind::System => t!("Cachemire is now installed for every user of this computer."),
                _ => t!("Cachemire is now installed for you only, and can update itself in the background."),
            };
            notifications::show(Notice::new(t!("Installation"), text));
        }
        rt.spawn_blocking(move || {
            if kind == Kind::User
                && let Err(e) = install::keep_registered(VERSION)
            {
                tracing::warn!("can't register the user install: {e}");
            }
            // the executable replaced may still be closing
            std::thread::sleep(std::time::Duration::from_secs(10));
            install::clean_leftovers();
        });

        let weak = window.as_weak();
        about.on_switch_install(move || {
            let Some(window) = weak.upgrade() else { return };
            let about = window.global::<About>();
            let text = match kind {
                Kind::System => t!("Switching to a user install..."),
                Kind::User => t!("Downloading the installer..."),
                Kind::Portable | Kind::Other => return,
            };
            about.set_busy(true);
            about.set_install_status(text.as_ref().into());
            allow_foreground();
            let (weak, state, version) = (weak.clone(), state.clone(), crate::updates::installed_version());
            rt.spawn_blocking(move || {
                let started = match kind {
                    Kind::System => install::close_then_switch_to_user(),
                    _ => install::close_then_switch_to_system(&version),
                };
                let _ = weak.upgrade_in_event_loop(move |window| match started {
                    // the helper waits for the app to close
                    Ok(()) => {
                        tracing::info!(?kind, "closing to switch to the other install");
                        if kind == Kind::User {
                            let _ = state.settings.lock().set_background_updates(false);
                        }
                        let _ = slint::quit_event_loop();
                    }
                    Err(e) => {
                        tracing::warn!("can't switch to the other install: {e}");
                        let about = window.global::<About>();
                        about.set_busy(false);
                        about.set_install_status(t!("Couldn't switch: %{error}", error = e.to_string()).as_ref().into());
                    }
                });
            });
        });
    }

    /// Lets the helper's administrator prompt come to the front.
    fn allow_foreground() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
        // SAFETY: a plain Win32 call, with no pointer
        unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    }

    /// Does what the first argument asks instead of opening the app; whether it asked something.
    /// Only the first: a `cachemire://` link, always given first, can't ask anything.
    pub fn run_task() -> bool {
        let mut args = std::env::args_os().skip(1);
        let task = args.next();
        let mut next = || args.next().and_then(|arg| arg.into_string().ok()).unwrap_or_default();
        match task.as_deref().and_then(|task| task.to_str()) {
            Some("--check-version") => std::process::exit(i32::from(next() != VERSION)),
            Some("--switch-to-user") => {
                let _log = crate::logging::init(&crate::logging::dir());
                next()
                    .parse()
                    .map_or_else(|_| tracing::error!("no process to wait for"), |pid| reopen(install::switch_to_user(pid, VERSION)));
            }
            Some("--switch-to-system") => {
                let _log = crate::logging::init(&crate::logging::dir());
                let pid = next().parse();
                let msi = std::path::PathBuf::from(args.next().unwrap_or_default());
                pid.map_or_else(|_| tracing::error!("no process to wait for"), |pid| reopen(install::switch_to_system(pid, &msi)));
            }
            Some("--install") => {
                let _log = crate::logging::init(&crate::logging::dir());
                let (start_menu, desktop) = (next() == "1", next() == "1");
                if let Err(e) = install::install(VERSION, start_menu, desktop) {
                    tracing::error!("the install failed: {e}");
                    speak_users_language();
                    ask(&t!("Couldn't install Cachemire: %{error}", error = e.to_string()), MessageLevel::Error, MessageButtons::Ok);
                    std::process::exit(1);
                }
            }
            // the MSI's uninstall that deletes the data, before it does
            Some("--forget-secrets") => {
                let _log = crate::logging::init(&crate::logging::dir());
                install::forget_secrets();
            }
            Some("--uninstall") => {
                if !uninstall(next() == "--quiet") {
                    std::process::exit(1);
                }
            }
            _ => return false,
        }
        true
    }

    /// Opens the app a helper leaves, or tells why there is none.
    fn reopen(switched: Result<Option<Switched>, InstallError>) {
        let opened = switched.and_then(|switched| match switched {
            Some(Switched { exe, done }) => {
                tracing::info!(done, "opening {}", exe.display());
                Ok(install::start(&exe, Some(done))?)
            }
            None => {
                tracing::warn!("the app didn't close: nothing was switched");
                Ok(())
            }
        });
        if let Err(e) = opened {
            tracing::error!("the switch failed: {e}");
            speak_users_language();
            ask(&t!("Couldn't switch: %{error}", error = e.to_string()), MessageLevel::Error, MessageButtons::Ok);
        }
    }

    fn speak_users_language() {
        crate::i18n::set_locale(AppState::load().settings.lock().language().resolve());
    }

    fn ask(text: &str, level: MessageLevel, buttons: MessageButtons) -> MessageDialogResult {
        rfd::MessageDialog::new().set_title("Cachemire").set_description(text).set_level(level).set_buttons(buttons).show()
    }

    /// Removes the user install, asking first unless `quiet`, which keeps the data; whether it did.
    fn uninstall(quiet: bool) -> bool {
        if install::kind() != Kind::User {
            return false;
        }
        if !quiet {
            speak_users_language();
            let text = t!("Uninstall Cachemire?");
            if ask(&text, MessageLevel::Info, MessageButtons::YesNo) != MessageDialogResult::Yes {
                return false;
            }
        }
        let lock = loop {
            match lock_instance() {
                InstanceLock::Taken if quiet => return false,
                InstanceLock::Taken => {
                    let text = t!("Cachemire is open. Close it, then click OK.");
                    if ask(&text, MessageLevel::Warning, MessageButtons::OkCancel) != MessageDialogResult::Ok {
                        return false;
                    }
                }
                lock => break lock,
            }
        };
        let delete_data = !quiet && {
            let text = t!("Also delete your connections, settings and history? Click No to keep them for a later install.");
            ask(&text, MessageLevel::Warning, MessageButtons::YesNo) == MessageDialogResult::Yes
        };
        let removed = install::uninstall(lock, delete_data);
        if !quiet {
            match &removed {
                Ok(()) => ask(&t!("Cachemire is removed."), MessageLevel::Info, MessageButtons::Ok),
                Err(e) => ask(&t!("Couldn't remove everything: %{error}", error = e.to_string()), MessageLevel::Error, MessageButtons::Ok),
            };
        }
        install::delete_this_executable();
        removed.is_ok()
    }
}
