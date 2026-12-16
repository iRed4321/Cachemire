//! `cargo xtask build-flatpak`: the release build as a Flatpak bundle in `target/flatpak/`, on the
//! Freedesktop runtime. The binary built here is laid out and exported with `flatpak` itself: no SDK
//! nor flatpak-builder. `appstreamcli compose` (appstream-compose) adds what software centers show.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::appimage::{compile, set_mode};
use crate::changelog::today;
use crate::report;
use crate::tools::{APP_MANIFEST, Result, repo_root, run, works};
use crate::version::{in_release, read_version};

/// The Flatpak's id: its desktop entry, icon and metadata are named after it.
pub const APP_ID: &str = "io.github.ired4321.Cachemire";
/// The Freedesktop runtime it runs on, and where installing the bundle finds it.
const RUNTIME: &str = "org.freedesktop.Platform/x86_64/26.08";
const SDK: &str = "org.freedesktop.Sdk/x86_64/26.08";
const RUNTIME_REPO: &str = "https://dl.flathub.org/repo/flathub.flatpakrepo";
/// The one branch of every bundle: installing a newer one, beta or stable, updates the app.
const BRANCH: &str = "stable";

/// What the sandbox lets through: the network, the display, the keyring (Secret Service), and the
/// SSH, AWS and Kubernetes files the app reads (AWS's SSO cache is written). Files picked in a
/// dialog go through the portal.
const FINISH_ARGS: &[&str] = &[
    "--share=network",
    "--share=ipc",
    "--socket=wayland",
    "--socket=fallback-x11",
    "--talk-name=org.freedesktop.secrets",
    "--filesystem=~/.ssh:ro",
    "--filesystem=~/.aws:create",
    "--filesystem=~/.kube:ro",
];

pub fn run_task(fast: bool, stable: bool, as_version: Option<&str>, reported: bool) -> Result<()> {
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return Err("build-flatpak only runs on x86_64 Linux".into());
    }
    in_release(fast, stable, as_version, || {
        compile(fast, reported)?;
        let bundle = package(fast)?;
        if reported {
            report::save("Release build", &[&bundle], &[], None)?;
        }
        Ok(())
    })
}

/// Packs the binary already built by [`compile`] as a Flatpak bundle, and returns its path.
pub fn package(fast: bool) -> Result<PathBuf> {
    if !works("flatpak", "--version") {
        return Err("flatpak is not installed: install it first (package flatpak)".into());
    }
    let root = repo_root();
    let profile = if fast { "fast" } else { "release" };
    let version = read_version(&std::fs::read_to_string(root.join(APP_MANIFEST)).map_err(|e| e.to_string())?)?;
    let out = root.join(if fast { "target/flatpak-fast" } else { "target/flatpak" });
    let (build, repo) = (out.join("build"), out.join("repo"));
    let _ = std::fs::remove_dir_all(&build);
    let _ = std::fs::remove_dir_all(&repo);
    stage(&root, &build, profile, &version)?;
    compose(&build)?;

    run(Command::new("flatpak").arg("build-finish").arg(&build).args(["--command=cachemire"]).args(FINISH_ARGS))?;
    run(Command::new("flatpak").args(["build-export", "--arch=x86_64"]).arg(&repo).arg(&build).arg(BRANCH))?;
    let bundle = out.join(format!("Cachemire-{version}-x86_64.flatpak"));
    let _ = std::fs::remove_file(&bundle);
    run(Command::new("flatpak")
        .args(["build-bundle", "--arch=x86_64", &format!("--runtime-repo={RUNTIME_REPO}")])
        .arg(&repo)
        .arg(&bundle)
        .args([APP_ID, BRANCH]))?;
    println!("\nFlatpak: {}", bundle.display());
    Ok(bundle)
}

/// The build folder `flatpak build-finish` expects: `metadata`, and under `files/` (the app's `/app`)
/// the binary, the desktop entry and icons named after [`APP_ID`], and the AppStream metadata.
fn stage(root: &Path, build: &Path, profile: &str, version: &str) -> Result<()> {
    let files = build.join("files");
    let write = |to: &str, text: &str, mode: u32| -> Result<()> {
        let to = files.join(to);
        std::fs::create_dir_all(to.parent().expect("a file path")).map_err(|e| e.to_string())?;
        std::fs::write(&to, text).map_err(|e| format!("{}: {e}", to.display()))?;
        set_mode(&to, mode)
    };
    let put = |from: &str, to: &str, mode: u32| -> Result<()> {
        let to = files.join(to);
        std::fs::create_dir_all(to.parent().expect("a file path")).map_err(|e| e.to_string())?;
        std::fs::copy(root.join(from), &to).map_err(|e| format!("{from}: {e}"))?;
        set_mode(&to, mode)
    };
    let read = |from: &str| std::fs::read_to_string(root.join(from)).map_err(|e| format!("{from}: {e}"));

    put(&format!("target/{profile}/cachemire"), "bin/cachemire", 0o755)?;
    let desktop = read("resources/cachemire.desktop")?
        .replace("Icon=cachemire", &format!("Icon={APP_ID}"))
        .replace("StartupWMClass=cachemire", &format!("StartupWMClass={APP_ID}"));
    write(&format!("share/applications/{APP_ID}.desktop"), &desktop, 0o644)?;
    put("resources/icon.png", &format!("share/icons/hicolor/256x256/apps/{APP_ID}.png"), 0o644)?;
    put("resources/icon.svg", &format!("share/icons/hicolor/scalable/apps/{APP_ID}.svg"), 0o644)?;
    // a beta is a development release, which software centers don't offer as the latest stable one
    let kind = if version.contains('-') { " type=\"development\"" } else { "" };
    let release = format!("<releases>\n    <release version=\"{version}\" date=\"{}\"{kind}/>\n  </releases>", today());
    let metainfo = read("resources/cachemire.metainfo.xml")?.replace("<releases/>", &release);
    write(&format!("share/metainfo/{APP_ID}.metainfo.xml"), &metainfo, 0o644)?;

    let metadata = format!("[Application]\nname={APP_ID}\nruntime={RUNTIME}\nsdk={SDK}\ncommand=cachemire\n");
    std::fs::write(build.join("metadata"), metadata).map_err(|e| e.to_string())
}

/// Composes the AppStream catalog software centers read from the bundle, as flatpak-builder does;
/// without `appstreamcli compose` the bundle still installs, with less shown (an error in CI).
fn compose(build: &Path) -> Result<()> {
    let files = build.join("files");
    let composed = Command::new("appstreamcli")
        .args(["compose", "--prefix=/"])
        .arg(format!("--origin={APP_ID}"))
        .arg(format!("--result-root={}", files.display()))
        .arg(format!("--data-dir={}", files.join("share/app-info/xmls").display()))
        .arg(format!("--icons-dir={}", files.join("share/app-info/icons/flatpak").display()))
        .arg(format!("--components={APP_ID}"))
        .arg(&files)
        .status();
    let problem = match composed {
        Ok(status) if status.success() => return Ok(()),
        Ok(status) => format!("appstreamcli compose failed ({status})"),
        Err(e) => format!("appstreamcli compose is missing ({e}; package appstream-compose)"),
    };
    if std::env::var_os("GITHUB_ACTIONS").is_some() {
        return Err(format!("{problem}: the bundle would carry no AppStream catalog"));
    }
    println!("{problem}: this bundle carries no AppStream catalog");
    Ok(())
}
