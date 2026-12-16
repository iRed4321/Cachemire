//! How the app is installed on Windows: for every user by the MSI, in Program Files, or for one
//! user in their own folder, where the app registers, updates and removes itself.

#[cfg(windows)]
mod registry;
#[cfg(windows)]
mod shortcuts;
#[cfg(windows)]
mod switch;
#[cfg(windows)]
mod update;

#[cfg(windows)]
pub use registry::{keep_registered, system_install};
#[cfg(windows)]
pub use switch::{
    Switched, clean_leftovers, close_then_switch_to_system, close_then_switch_to_user, close_then_update_system, delete_this_executable,
    forget_secrets, install, start, start_after_update, switch_to_system, switch_to_user, switched, uninstall, update_failed,
    update_system,
};
#[cfg(windows)]
pub use update::update;

/// How the running executable is installed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// in the user's own folder, for them only
    User,
    /// in Program Files by the MSI, for every user
    System,
    /// anywhere, with its data beside it
    Portable,
    /// a package of another system, a development build, an executable copied by hand
    Other,
}

impl Kind {
    /// Whether the app may replace its own executable: no administrator is needed for it.
    pub fn updates_itself(self) -> bool {
        matches!(self, Self::User | Self::Portable)
    }
}

/// How the running executable is installed; always `Other` outside Windows.
pub fn kind() -> Kind {
    #[cfg(windows)]
    {
        registry::kind()
    }
    #[cfg(not(windows))]
    {
        Kind::Other
    }
}

/// Why installing, switching or updating failed.
#[cfg(windows)]
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Windows(#[from] windows::core::Error),
    #[error(transparent)]
    Download(#[from] crate::updates::UpdateError),
    #[error(transparent)]
    Zip(#[from] zip::result::ZipError),
    #[error("{0}")]
    Other(&'static str),
}

/// The name of the installed executable.
#[cfg(windows)]
const EXE: &str = "cachemire.exe";

/// The folder of a user install: `%LOCALAPPDATA%\Programs\Cachemire`.
#[cfg(windows)]
fn user_dir() -> Result<std::path::PathBuf, InstallError> {
    Ok(dirs::data_local_dir().ok_or(InstallError::Other("no local data folder"))?.join("Programs").join("Cachemire"))
}
