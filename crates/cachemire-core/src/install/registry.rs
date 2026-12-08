//! What Windows knows of the install: a user install's keys in HKCU, the same as the MSI's in
//! HKLM (resources/cachemire.wxs), and its entry in the list of installed apps.

use std::path::{Path, PathBuf};

use windows_registry::{CURRENT_USER, LOCAL_MACHINE};

use super::{EXE, InstallError, Kind, user_dir};

const APP: &str = r"Software\Cachemire";
const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Cachemire";
const APP_PATHS: &str = r"Software\Microsoft\Windows\CurrentVersion\App Paths\cachemire.exe";
const REGISTERED_APPS: &str = r"Software\RegisteredApplications";
const SCHEME: &str = r"Software\Classes\cachemire";
const PROG_ID: &str = r"Software\Classes\Cachemire.Link";
const DESCRIPTION: &str = "Knit-pick your Redis keys!";

/// The install the MSI made for every user.
pub struct SystemInstall {
    pub exe: PathBuf,
    /// what `msiexec /x` removes
    pub(super) product_code: String,
    /// whether it has its Start menu entry
    pub(super) start_menu: bool,
}

/// The MSI's install, when there is one that tells where it is.
pub fn system_install() -> Option<SystemInstall> {
    let key = LOCAL_MACHINE.open(APP).ok()?;
    let exe = Path::new(&key.get_string("InstallFolder").ok()?).join(EXE);
    let product_code = key.get_string("ProductCode").ok()?;
    let is_guid = product_code.strip_prefix('{').and_then(|c| c.strip_suffix('}')).is_some_and(|c| uuid::Uuid::try_parse(c).is_ok());
    (is_guid && exe.is_file()).then(|| SystemInstall { exe, product_code, start_menu: key.get_string("StartMenuShortcut").is_ok() })
}

/// Whether both paths lead to the same file.
fn same_file(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// Whether a user install is registered.
pub(super) fn is_registered() -> bool {
    CURRENT_USER.open(APP).and_then(|key| key.get_string("Exe")).is_ok()
}

pub(super) fn kind() -> Kind {
    let Ok(exe) = std::env::current_exe() else { return Kind::Other };
    if crate::state::is_portable() {
        Kind::Portable
    } else if is_registered() && user_dir().is_ok_and(|dir| same_file(&dir.join(EXE), &exe)) {
        Kind::User
    } else if system_install().is_some_and(|system| same_file(&system.exe, &exe)) {
        Kind::System
    } else {
        Kind::Other
    }
}

/// Writes the keys of a user install in `dir`: the app's own, `cachemire://` links, Win+R, the
/// default apps and the list of installed apps.
pub(super) fn register(dir: &Path, version: &str) -> Result<(), InstallError> {
    let path = dir.join(EXE);
    let exe = path.to_string_lossy();
    let folder = dir.to_string_lossy();
    let icon = format!("\"{exe}\",0");
    let open = format!("\"{exe}\" \"%1\"");
    let set = |key: &str, name: &str, value: &str| CURRENT_USER.create(key).and_then(|key| key.set_string(name, value));

    for (class, name) in [(SCHEME, "URL:Cachemire link"), (PROG_ID, "Cachemire link")] {
        set(class, "", name)?;
        set(&format!(r"{class}\DefaultIcon"), "", &icon)?;
        set(&format!(r"{class}\shell\open\command"), "", &open)?;
    }
    set(SCHEME, "URL Protocol", "")?;

    let capabilities = format!(r"{APP}\Capabilities");
    set(&capabilities, "ApplicationName", "Cachemire")?;
    set(&capabilities, "ApplicationDescription", DESCRIPTION)?;
    set(&capabilities, "ApplicationIcon", &icon)?;
    set(&format!(r"{capabilities}\URLAssociations"), "cachemire", "Cachemire.Link")?;
    set(REGISTERED_APPS, "Cachemire", &capabilities)?;
    set(APP_PATHS, "", &exe)?;
    set(APP_PATHS, "Path", &folder)?;

    let repo = crate::updates::repo_url();
    for (name, value) in [
        ("DisplayName", "Cachemire"),
        ("DisplayIcon", &*exe),
        ("Publisher", "Léo Parent"),
        ("InstallLocation", &*folder),
        ("Comments", &format!("{DESCRIPTION} (Cachemire {version})")),
        ("URLInfoAbout", &repo),
        ("HelpLink", &format!("{repo}/issues")),
        ("URLUpdateInfo", &format!("{repo}/releases")),
        ("UninstallString", &format!("\"{exe}\" --uninstall")),
        ("QuietUninstallString", &format!("\"{exe}\" --uninstall --quiet")),
    ] {
        set(UNINSTALL, name, value)?;
    }
    let uninstall = CURRENT_USER.create(UNINSTALL)?;
    uninstall.set_u32("NoModify", 1)?;
    uninstall.set_u32("NoRepair", 1)?;
    let size = std::fs::metadata(&path)?.len() / 1024;
    uninstall.set_u32("EstimatedSize", u32::try_from(size).unwrap_or(u32::MAX))?;
    // last, as what tells that the rest was written
    uninstall.set_string("DisplayVersion", version)?;
    set(APP, "Exe", &exe)?;
    Ok(())
}

/// Writes a user install's keys again when they name another version than the one running, as
/// after an update.
pub fn keep_registered(version: &str) -> Result<(), InstallError> {
    let known = CURRENT_USER.open(UNINSTALL).and_then(|key| key.get_string("DisplayVersion"));
    if known.is_ok_and(|known| known == version) {
        return Ok(());
    }
    register(&user_dir()?, version)
}

/// Removes every key of a user install.
pub(super) fn unregister() {
    for key in [UNINSTALL, APP_PATHS, SCHEME, PROG_ID, APP] {
        if CURRENT_USER.open(key).is_ok()
            && let Err(e) = CURRENT_USER.remove_tree(key)
        {
            tracing::warn!("can't remove the key {key}: {e}");
        }
    }
    if let Ok(apps) = CURRENT_USER.options().read().write().open(REGISTERED_APPS) {
        let _ = apps.remove_value("Cachemire");
    }
}
