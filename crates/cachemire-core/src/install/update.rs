//! Replacing the running executable: Windows lets it be renamed, so the new one takes its place
//! and the next start runs it.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use semver::Version;

use super::{EXE, InstallError};

/// The next executable, until it takes its place.
pub(super) const NEW: &str = "cachemire-new.exe";
/// How the executables moved aside start, deleted at a later start.
pub(super) const OLD: &str = "cachemire-old-";
/// How long a new version may take to tell its version.
const CHECK_LIMIT: Duration = Duration::from_secs(30);

/// Downloads `version` and puts it in the running executable's place, from its next start on.
pub fn update(version: &Version) -> Result<(), InstallError> {
    let exe = std::env::current_exe()?;
    let zip = crate::updates::download(version, &format!("Cachemire-Portable-{version}-x64.zip"))?;
    let installed = install_zip(&zip, &exe, version);
    let _ = std::fs::remove_file(&zip);
    installed
}

/// Puts the executable of `zip` in the place of `exe`, once it proved to start and to be `version`.
pub(super) fn install_zip(zip: &Path, exe: &Path, version: &Version) -> Result<(), InstallError> {
    let new = exe.with_file_name(NEW);
    let checked = extract(zip, &new).and_then(|()| check(&new, version)).and_then(|()| Ok(replace(&new, exe)?));
    if checked.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    checked
}

fn extract(zip: &Path, to: &Path) -> Result<(), InstallError> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(zip)?)?;
    let mut file = std::fs::File::create(to)?;
    io::copy(&mut archive.by_name(EXE)?, &mut file)?;
    Ok(file.sync_all()?)
}

/// Runs `exe --check-version`, which answers without opening anything.
fn check(exe: &Path, version: &Version) -> Result<(), InstallError> {
    let mut child = Command::new(exe).arg("--check-version").arg(version.to_string()).spawn()?;
    let started = Instant::now();
    while started.elapsed() < CHECK_LIMIT {
        match child.try_wait()? {
            Some(status) if status.success() => return Ok(()),
            Some(_) => return Err(InstallError::Other("the new version doesn't start, or isn't the one expected")),
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(InstallError::Other("the new version doesn't answer"))
}

/// Puts `new` in the place of `exe`, which may be running and is moved aside; it comes back if
/// `new` can't take its place.
pub(super) fn replace(new: &Path, exe: &Path) -> io::Result<()> {
    if !exe.exists() {
        return rename(new, exe);
    }
    let old = aside(exe);
    rename(exe, &old)?;
    rename(new, exe).inspect_err(|_| {
        if let Err(e) = rename(&old, exe) {
            tracing::error!("{} is now {}: {e}", exe.display(), old.display());
        }
    })
}

/// A free name beside `exe` to move it to.
fn aside(exe: &Path) -> PathBuf {
    exe.with_file_name(format!("{OLD}{}.exe", uuid::Uuid::new_v4().simple()))
}

/// Renames a file, again for a few seconds while an antivirus holds it.
pub(super) fn rename(from: &Path, to: &Path) -> io::Result<()> {
    let started = Instant::now();
    loop {
        match std::fs::rename(from, to) {
            Err(e) if e.kind() == io::ErrorKind::NotFound || started.elapsed() > Duration::from_secs(5) => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
            Ok(()) => return Ok(()),
        }
    }
}
