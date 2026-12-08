//! The user's shortcuts to the app: the Start menu, the desktop and the taskbar.

use std::path::{Path, PathBuf};

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile, STGM_READWRITE,
};
use windows::Win32::UI::Shell::{FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellLink};
use windows::core::{HSTRING, Interface, Result};

/// The Start menu entry of a user install, the MSI's being every user's.
pub fn start_menu() -> Option<PathBuf> {
    // SAFETY: the folder id is a static; the text Windows allocates is read, then freed once
    let programs = unsafe {
        let text = SHGetKnownFolderPath(&FOLDERID_Programs, KF_FLAG_DEFAULT, None).ok()?;
        let path = text.to_string();
        CoTaskMemFree(Some(text.as_ptr().cast()));
        path.ok()?
    };
    Some(Path::new(&programs).join("Cachemire.lnk"))
}

/// The shortcuts the user may have: on the desktop, in the Start menu, pinned to the taskbar.
fn all() -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = dirs::desktop_dir().into_iter().collect();
    folders.extend(start_menu().and_then(|entry| entry.parent().map(Path::to_path_buf)));
    if let Some(data) = dirs::data_dir() {
        let quick_launch = data.join(r"Microsoft\Internet Explorer\Quick Launch");
        let pinned = quick_launch.join("User Pinned");
        folders.extend([quick_launch, pinned.join("TaskBar"), pinned.join("StartMenu")]);
        // an app pinned without a shortcut of its own gets one in a folder there
        let implicit = std::fs::read_dir(pinned.join("ImplicitAppShortcuts"));
        folders.extend(implicit.into_iter().flatten().flatten().map(|entry| entry.path()));
    }
    let files = folders.into_iter().filter_map(|folder| std::fs::read_dir(folder).ok()).flatten().flatten().map(|entry| entry.path());
    files.filter(|path| path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))).collect()
}

/// Gets this thread ready for the shell's shortcuts.
fn new_link() -> Result<IShellLinkW> {
    // SAFETY: plain COM calls; COM stays on for this thread, which ends with its short-lived process
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
    }
}

fn text(buffer: &[u16]) -> String {
    String::from_utf16_lossy(buffer.split(|unit| *unit == 0).next().unwrap_or_default())
}

fn is(path: &Path, text: &str) -> bool {
    path.to_string_lossy().to_lowercase() == text.to_lowercase()
}

/// Opens the shortcut at `path`, if it leads to `exe`.
fn open(path: &Path, exe: &Path) -> Result<Option<IShellLinkW>> {
    let link = new_link()?;
    let mut target = [0; 1024];
    // SAFETY: the buffer and the path outlive the calls; no file data is asked for
    unsafe {
        link.cast::<IPersistFile>()?.Load(&HSTRING::from(path), STGM_READWRITE)?;
        link.GetPath(&mut target, std::ptr::null_mut(), 0)?;
    }
    Ok(is(exe, &text(&target)).then_some(link))
}

/// Points `link` at `exe` and writes it to `path`.
fn save(link: &IShellLinkW, exe: &Path, path: &Path) -> Result<()> {
    // SAFETY: every text outlives the call it is given to
    unsafe {
        link.SetPath(&HSTRING::from(exe))?;
        link.SetWorkingDirectory(&HSTRING::from(exe.parent().unwrap_or(exe)))?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(path), true)
    }
}

/// Creates the shortcut `path` to `exe`.
pub fn create(path: &Path, exe: &Path) -> Result<()> {
    let link = new_link()?;
    // SAFETY: the text outlives the call
    unsafe { link.SetDescription(&HSTRING::from("Knit-pick your Redis keys!"))? };
    save(&link, exe, path)
}

/// Points the user's shortcuts to `from` at `to`, wherever they are and whatever their name.
pub fn retarget(from: &Path, to: &Path) {
    for path in all() {
        let moved = open(&path, from).and_then(|link| {
            let Some(link) = link else { return Ok(false) };
            let (mut icon, mut index) = ([0; 1024], 0);
            // SAFETY: the buffer, the index and the text outlive the calls
            unsafe {
                link.GetIconLocation(&mut icon, &mut index)?;
                if is(from, &text(&icon)) {
                    link.SetIconLocation(&HSTRING::from(to), index)?;
                }
            }
            save(&link, to, &path).map(|()| true)
        });
        match moved {
            Ok(true) => tracing::info!("shortcut moved to {}: {}", to.display(), path.display()),
            Ok(false) => {}
            Err(e) => tracing::warn!("can't read or move the shortcut {}: {e}", path.display()),
        }
    }
}

/// Deletes the user's shortcuts to `exe`.
pub fn remove(exe: &Path) {
    for path in all() {
        if matches!(open(&path, exe), Ok(Some(_))) {
            let _ = std::fs::remove_file(path);
        }
    }
}
