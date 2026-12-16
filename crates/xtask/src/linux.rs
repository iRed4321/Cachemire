//! `cargo xtask build-linux`: the .deb, the AppImage and the Flatpak from a single release build (see
//! `build-deb`, `build-appimage` and `build-flatpak`), in `target/debian/`, `target/appimage/` and `target/flatpak/`.

use crate::tools::Result;
use crate::version::in_release;
use crate::{appimage, deb, flatpak, report};

pub fn run_task(fast: bool, stable: bool, as_version: Option<&str>, with_zip: bool, reported: bool) -> Result<()> {
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return Err("build-linux only runs on x86_64 Linux".into());
    }
    in_release(fast, stable, as_version, || {
        appimage::compile(fast, reported)?;
        let appimage = appimage::package(fast, with_zip)?;
        let deb = deb::build(fast, with_zip, true)?;
        let flatpak = flatpak::package(fast)?;
        if reported {
            report::save("Release build", &[&appimage, &deb, &flatpak], &[], None)?;
        }
        Ok(())
    })
}
