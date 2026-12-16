//! Making a user install, switching between it and the system one, and removing it. To switch, the
//! app starts the user install's executable as a helper and closes; the helper runs the Windows
//! Installer, then opens the app again, as it was if that failed.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use semver::Version;
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

use super::registry::{is_registered, register, system_install, unregister};
use super::update::{NEW, OLD, replace};
use super::{EXE, InstallError, shortcuts, user_dir};
use crate::state::{InstanceLock, lock_instance};

/// How long the app may take to close, then its lock to be free.
const CLOSE_LIMIT: Duration = Duration::from_secs(60);
/// How the executables moved out of a removed folder start.
const REMOVED: &str = "cachemire-removed-";

/// The environment variable that tells the app opened after a switch how it went.
const SWITCHED: &str = "CACHEMIRE_SWITCHED";
/// The environment variable that tells the app opened after a failed MSI update the installer's code.
const UPDATE_FAILED: &str = "CACHEMIRE_UPDATE_FAILED";
/// The copy of the app that installs an MSI update, in the download's folder.
const UPDATE_HELPER: &str = "cachemire-update-helper.exe";

/// What a helper leaves to open: the app, and whether it switched.
pub struct Switched {
    pub exe: PathBuf,
    pub done: bool,
}

/// From a system install: copies the app to the user's folder and starts it there as the helper
/// of [`switch_to_user`]. The app must close next.
pub fn close_then_switch_to_user() -> Result<(), InstallError> {
    if system_install().is_none() {
        return Err(InstallError::Other("the installed version wasn't found"));
    }
    let dir = user_dir()?;
    std::fs::create_dir_all(&dir)?;
    let (new, exe) = (dir.join(NEW), dir.join(EXE));
    let started = std::fs::copy(std::env::current_exe()?, &new)
        .and_then(|_| replace(&new, &exe))
        .map_err(InstallError::from)
        .and_then(|()| start_helper(&exe, "--switch-to-user", None));
    if started.is_err() && !is_registered() {
        remove_user_folder();
    }
    started
}

/// From a user install: downloads the MSI of `version` and starts the helper of
/// [`switch_to_system`]. The app must close next.
pub fn close_then_switch_to_system(version: &Version) -> Result<(), InstallError> {
    let msi = crate::updates::download(version, &format!("Cachemire-{version}-x64.msi"))?;
    start_helper(&user_dir()?.join(EXE), "--switch-to-system", Some(&msi))
}

/// From a system install: downloads the MSI of `version`, checked against the release's `SHA256SUMS`,
/// and starts a copy of the app beside it as the helper of [`update_system`] (the MSI replaces the
/// installed executable). The app must close next.
pub fn close_then_update_system(version: &Version) -> Result<(), InstallError> {
    if system_install().is_none() {
        return Err(InstallError::Other("the installed version wasn't found"));
    }
    let msi = crate::updates::download(version, &format!("Cachemire-{version}-x64.msi"))?;
    let helper = msi.with_file_name(UPDATE_HELPER);
    std::fs::copy(std::env::current_exe()?, &helper)?;
    start_helper(&helper, "--update-system", Some(&msi))
}

/// Starts `exe` as the helper of `task`, with this process to wait for. It works from the
/// temporary folder: the folder a process works from can't be removed.
fn start_helper(exe: &Path, task: &str, msi: Option<&Path>) -> Result<(), InstallError> {
    Command::new(exe).arg(task).arg(std::process::id().to_string()).args(msi).current_dir(std::env::temp_dir()).spawn()?;
    Ok(())
}

/// Makes a user install of the running executable, which the MSI unpacked in a folder of its own
/// (`<folder>\PFiles64\Cachemire`), removed here; all undone if it fails.
pub fn install(version: &str, start_menu: bool, desktop: bool) -> Result<(), InstallError> {
    let unpacked = std::env::current_exe()?;
    std::env::set_current_dir(std::env::temp_dir())?;
    let dir = user_dir()?;
    std::fs::create_dir_all(&dir)?;
    let (new, exe) = (dir.join(NEW), dir.join(EXE));
    // moved even while it runs, or copied from another drive
    let installed = std::fs::rename(&unpacked, &new)
        .or_else(|_| std::fs::copy(&unpacked, &new).map(drop))
        .and_then(|()| replace(&new, &exe))
        .map_err(InstallError::from)
        .and_then(|()| register(&dir, version));
    if installed.is_err() {
        unregister();
        remove_user_folder();
        return installed;
    }
    let entries =
        [shortcuts::start_menu().filter(|_| start_menu), dirs::desktop_dir().filter(|_| desktop).map(|dir| dir.join("Cachemire.lnk"))];
    for entry in entries.into_iter().flatten() {
        if let Err(e) = shortcuts::create(&entry, &exe) {
            tracing::warn!("can't create the shortcut {}: {e}", entry.display());
        }
    }
    if let Some(folder) = unpacked.ancestors().nth(3).filter(|folder| is_unpacked(folder)) {
        let _ = std::fs::remove_dir_all(folder);
    }
    Ok(())
}

/// Whether `folder` is one the MSI unpacks itself in: `Cachemire-{product code}`.
fn is_unpacked(folder: &Path) -> bool {
    folder.file_name().is_some_and(|name| name.to_string_lossy().starts_with("Cachemire-{"))
}

/// Waits for the app `pid` to close, then takes its instance lock, so that none opens meanwhile.
fn wait_for_app(pid: u32) -> Option<InstanceLock> {
    // SAFETY: plain Win32 calls; the handle is closed once
    let closed = unsafe {
        // no such process: it closed already
        OpenProcess(PROCESS_SYNCHRONIZE, false, pid).map_or(true, |process| {
            let waited = WaitForSingleObject(process, CLOSE_LIMIT.as_millis() as u32);
            let _ = CloseHandle(process);
            waited == WAIT_OBJECT_0
        })
    };
    let started = Instant::now();
    while closed && started.elapsed() < CLOSE_LIMIT {
        match lock_instance() {
            InstanceLock::Taken => std::thread::sleep(Duration::from_millis(200)),
            lock => return Some(lock),
        }
    }
    None
}

/// Runs the Windows Installer with a progress bar only, and waits for it; whether it succeeded.
fn msiexec(args: &[&std::ffi::OsStr]) -> bool {
    msiexec_failure(args).is_none()
}

/// [`msiexec`], with the installer's code when it failed (-1: it couldn't start).
fn msiexec_failure(args: &[&std::ffi::OsStr]) -> Option<i32> {
    let system = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    let status = Command::new(system.join(r"System32\msiexec.exe")).args(args).args(["/passive", "/norestart"]).status();
    tracing::info!("msiexec {args:?}: {status:?}");
    match status.map(|status| status.code()) {
        // done, or done once Windows restarts
        Ok(Some(0 | 1641 | 3010)) => None,
        Ok(code) => Some(code.unwrap_or(-1)),
        Err(_) => Some(-1),
    }
}

/// The helper's work, from a copy of the app: installs `msi` once the app `pid` closed, its lock
/// held so that none opens meanwhile. The app to open, with the installer's code if it failed;
/// `None` if the app `pid` stays open.
pub fn update_system(pid: u32, msi: &Path) -> Result<Option<(PathBuf, Option<i32>)>, InstallError> {
    let system = system_install().ok_or(InstallError::Other("the installed version wasn't found"))?;
    let Some(_lock) = wait_for_app(pid) else { return Ok(None) };
    let failure = msiexec_failure(&["/i".as_ref(), msi.as_os_str()]);
    let _ = std::fs::remove_file(msi);
    Ok(Some((system.exe, failure)))
}

/// Opens the app `exe` from its folder after an MSI update, told the installer's code if it failed.
pub fn start_after_update(exe: &Path, failure: Option<i32>) -> std::io::Result<()> {
    let note = failure.map(|code| (UPDATE_FAILED, code.to_string()));
    Command::new(exe).env_remove(UPDATE_FAILED).env_remove(SWITCHED).envs(note).current_dir(exe.parent().unwrap_or(exe)).spawn().map(drop)
}

/// The Windows Installer's code if the MSI update this process was opened after failed.
pub fn update_failed() -> Option<i32> {
    std::env::var(UPDATE_FAILED).ok().and_then(|code| code.parse().ok())
}

/// The helper's work, from the user's folder: registers the user install, moves the shortcuts to
/// it and removes the system one; all undone if that isn't removed. `None` if the app `pid` stays open.
pub fn switch_to_user(pid: u32, version: &str) -> Result<Option<Switched>, InstallError> {
    let was_registered = is_registered();
    let Some(_lock) = wait_for_app(pid) else {
        if !was_registered {
            remove_user_folder();
        }
        return Ok(None);
    };
    let system = system_install().ok_or(InstallError::Other("the installed version wasn't found"))?;
    let dir = user_dir()?;
    let exe = dir.join(EXE);
    let entry = shortcuts::start_menu().filter(|entry| system.start_menu && !entry.exists());

    let ready = register(&dir, version).and_then(|()| entry.as_ref().map_or(Ok(()), |entry| Ok(shortcuts::create(entry, &exe)?)));
    if let Err(e) = &ready {
        tracing::error!("can't register the user install: {e}");
    }
    if ready.is_ok() {
        shortcuts::retarget(&system.exe, &exe);
        let removed = msiexec(&["/x".as_ref(), system.product_code.as_ref(), "KEEPSHORTCUTS=1".as_ref()]);
        if removed || !system.exe.exists() {
            if let Some(folder) = system.exe.parent().filter(|folder| folder.exists()) {
                tracing::warn!("{} is still there: it holds other files, or goes once Windows restarts", folder.display());
            }
            return Ok(Some(Switched { exe, done: true }));
        }
        shortcuts::retarget(&exe, &system.exe);
    }
    if let Some(entry) = entry {
        let _ = std::fs::remove_file(entry);
    }
    if !was_registered {
        unregister();
        remove_user_folder();
    }
    Ok(Some(Switched { exe: system.exe, done: false }))
}

/// The helper's work, from the user's folder: runs `msi`, then moves the shortcuts to the system
/// install and removes the user one, only once the other is there. `None` if the app `pid` stays open.
pub fn switch_to_system(pid: u32, msi: &Path) -> Result<Option<Switched>, InstallError> {
    let Some(_lock) = wait_for_app(pid) else { return Ok(None) };
    let exe = user_dir()?.join(EXE);
    let entry = shortcuts::start_menu().filter(|entry| entry.exists());
    let start_menu = if entry.is_some() { "ADDSTARTMENU=1" } else { "ADDSTARTMENU=0" };
    let args = ["/i".as_ref(), msi.as_os_str(), "SWITCHINGTOSYSTEM=1".as_ref(), start_menu.as_ref(), "ADDDESKTOP=0".as_ref()];
    let installed = msiexec(&args);
    let _ = std::fs::remove_file(msi);
    let Some(system) = system_install().filter(|_| installed) else { return Ok(Some(Switched { exe, done: false })) };
    if let Some(entry) = entry {
        let _ = std::fs::remove_file(entry);
    }
    shortcuts::retarget(&exe, &system.exe);
    unregister();
    remove_user_folder();
    Ok(Some(Switched { exe: system.exe, done: true }))
}

/// Opens the app `exe` from its folder, as its shortcuts do; after a switch, it is told whether
/// that was `done`.
pub fn start(exe: &Path, done: Option<bool>) -> std::io::Result<()> {
    let note = done.map(|done| (SWITCHED, if done { "done" } else { "failed" }));
    Command::new(exe).env_remove(SWITCHED).envs(note).current_dir(exe.parent().unwrap_or(exe)).spawn().map(drop)
}

/// Whether the switch this process was opened after was done; `None` if it wasn't opened by one.
pub fn switched() -> Option<bool> {
    std::env::var(SWITCHED).ok().map(|note| note == "done")
}

/// Removes the user install this process runs from, and with `delete_data` the data folder
/// and the secrets in the credential store: `lock` is let go before that.
pub fn uninstall(lock: InstanceLock, delete_data: bool) -> Result<(), InstallError> {
    let exe = user_dir()?.join(EXE);
    std::env::set_current_dir(std::env::temp_dir())?;
    shortcuts::remove(&exe);
    unregister();
    remove_user_folder();
    drop(lock);
    if delete_data {
        forget_secrets();
    }
    let data = crate::state::resolve_data_file().parent().map(Path::to_path_buf);
    // never another folder than the app's own in %APPDATA%
    if let Some(data) = data.filter(|data| delete_data && dirs::data_dir().is_some_and(|parent| *data == parent.join("Cachemire"))) {
        std::fs::remove_dir_all(data)?;
    }
    Ok(())
}

/// Deletes the secrets the saved data has in the credential store, before the data goes.
pub fn forget_secrets() {
    let failed = crate::state::AppState::load().delete_vault_secrets();
    if failed > 0 {
        tracing::warn!(failed, "some secrets couldn't be deleted from the credential store");
    }
}

/// Where the executables that can't be deleted yet go: on the same drive as the user's folder.
fn removed_dir() -> Option<PathBuf> {
    dirs::data_local_dir().map(|dir| dir.join("Temp"))
}

/// The files of `dir` whose name starts with `prefix`.
fn starting_with(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    entries.filter(|entry| entry.file_name().to_string_lossy().starts_with(prefix)).map(|entry| entry.path()).collect()
}

/// Deletes the user install's executables, then its folder if nothing else is in it. A running
/// one, such as this process's own, is moved to the temporary folder instead.
fn remove_user_folder() {
    let Ok(dir) = user_dir() else { return };
    let mut files = starting_with(&dir, OLD);
    files.extend([dir.join(NEW), dir.join(EXE)].into_iter().filter(|file| file.exists()));
    for file in files {
        if std::fs::remove_file(&file).is_err()
            && let Some(temp) = removed_dir()
        {
            let _ = std::fs::create_dir_all(&temp);
            let moved = super::update::rename(&file, &temp.join(format!("{REMOVED}{}.exe", uuid::Uuid::new_v4().simple())));
            if let Err(e) = moved {
                tracing::warn!("can't remove {}: {e}", file.display());
            }
        }
    }
    if let Err(e) = std::fs::remove_dir(&dir) {
        tracing::warn!("can't remove {}: {e}", dir.display());
    }
}

/// Deletes, once this process has ended, the executable [`uninstall`] moved to the temporary folder.
pub fn delete_this_executable() {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Some(temp) = removed_dir().filter(|dir| !starting_with(dir, REMOVED).is_empty()) else { return };
    // a fixed text: the folder is only given as the one to work from
    let command = format!("/d /c ping -n 4 127.0.0.1 >nul & del /q {REMOVED}*.exe");
    let _ = Command::new("cmd.exe").raw_arg(command).current_dir(temp).creation_flags(CREATE_NO_WINDOW).spawn();
}

/// Deletes the executables earlier updates and switches left, those no longer running.
pub fn clean_leftovers() {
    let mut files = removed_dir().map_or_else(Vec::new, |dir| starting_with(&dir, REMOVED));
    if let Some(dir) = std::env::current_exe().ok().as_deref().and_then(Path::parent).filter(|_| super::kind().updates_itself()) {
        files.extend(starting_with(dir, OLD));
    }
    files.push(crate::updates::download_dir().join(UPDATE_HELPER));
    for file in files {
        let _ = std::fs::remove_file(file);
    }
}
