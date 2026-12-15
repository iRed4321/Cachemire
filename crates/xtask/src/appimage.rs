//! `cargo xtask build-appimage`: the release build as a single-file AppImage in
//! `target/appimage/`, packed by `appimagetool` (downloaded into `target/tools/` if missing).
//! It carries the build machine's glibc, its loader and every library the app links or opens.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::report;
use crate::tools::{APP_MANIFEST, Result, cargo, repo_root, run, works, zip_file};
use crate::version::{in_release, read_version};

const TOOL_VERSION: &str = "1.9.1";
const TOOL_URL: &str = "https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage";
/// The SHA-256 of that release's file: a download (or a cached copy) that differs is refused.
const TOOL_SHA256: &str = "ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0";

pub fn run_task(fast: bool, stable: bool, as_version: Option<&str>, with_zip: bool, reported: bool) -> Result<()> {
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return Err("build-appimage only runs on x86_64 Linux".into());
    }
    in_release(fast, stable, as_version, || {
        compile(fast, reported)?;
        let appimage = package(fast, with_zip)?;
        if reported {
            report::save("Release build", &[&appimage], &[], None)?;
        }
        Ok(())
    })
}

/// The release (or `fast`) build of the binary, into `target/<profile>`; `timed` with `cargo --timings`.
pub fn compile(fast: bool, timed: bool) -> Result<()> {
    let root = repo_root();
    let profile = if fast { "fast" } else { "release" };
    let version = read_version(&std::fs::read_to_string(root.join(APP_MANIFEST)).map_err(|e| e.to_string())?)?;
    println!("Building Cachemire {version} ({profile})...");
    run(cargo().current_dir(&root).args(["build", "--profile", profile, "--locked"]).args(timed.then_some("--timings")))
}

/// Packs the binary already built by [`compile`] as an AppImage, and returns its path.
pub fn package(fast: bool, with_zip: bool) -> Result<PathBuf> {
    let root = repo_root();
    let profile = if fast { "fast" } else { "release" };
    let version = read_version(&std::fs::read_to_string(root.join(APP_MANIFEST)).map_err(|e| e.to_string())?)?;
    let out = root.join(if fast { "target/appimage-fast" } else { "target/appimage" });
    let app_dir = out.join("Cachemire.AppDir");
    let _ = std::fs::remove_dir_all(&app_dir);
    stage(&root, &app_dir, profile)?;

    let output = out.join(format!("Cachemire-{version}-x86_64.AppImage"));
    let zsync = out.join(format!("Cachemire-{version}-x86_64.AppImage.zsync"));
    let _ = std::fs::remove_file(&output);
    let _ = std::fs::remove_file(&zsync);
    let update = update_information(&version);
    // extract-and-run: no FUSE needed to run appimagetool itself; it writes the .zsync in its current folder
    let mut tool = Command::new(appimagetool(&root)?);
    tool.current_dir(&out).env("APPIMAGE_EXTRACT_AND_RUN", "1").env("ARCH", "x86_64");
    if let Some(update) = &update {
        tool.args(["--updateinformation", update]);
    }
    run(tool.arg(&app_dir).arg(&output))?;
    if update.is_some() && !zsync.is_file() {
        return Err(format!("appimagetool didn't write {}: install zsyncmake (the zsync package)", zsync.display()));
    }
    println!("\nAppImage: {}", output.display());
    if with_zip {
        zip_file(&output, &output.with_extension("AppImage.zip"), 0o755)?;
    }
    Ok(output)
}

/// Where AppImageUpdate and the like find the next version: the latest stable release, or the latest
/// pre-release for a beta (`latest-all` would take it back to a fix of the older stable). None for a dev build.
fn update_information(version: &str) -> Option<String> {
    let release = match version.split_once('-') {
        None => "latest",
        Some((_, "dev")) => return None,
        Some(_) => "latest-pre",
    };
    Some(format!("gh-releases-zsync|iRed4321|Cachemire|{release}|Cachemire-*-x86_64.AppImage.zsync"))
}

/// Starts the app through the bundled loader, with the bundled libraries only (not the host's cache).
const APP_RUN: &str = r#"#!/bin/sh
here="${APPDIR:-$(dirname "$(readlink -f "$0")")}"
exec "$here/usr/lib/ld-linux-x86-64.so.2" --inhibit-cache --library-path "$here/usr/lib" \
    --argv0 "$here/usr/bin/cachemire" "$here/usr/bin/cachemire" "$@"
"#;

/// The AppDir layout: the binary, its libraries in `usr/lib`, `AppRun`, and the desktop entry and icons.
fn stage(root: &Path, app_dir: &Path, profile: &str) -> Result<()> {
    let put = |from: &str, to: &str, mode: u32| -> Result<()> {
        let to = app_dir.join(to);
        std::fs::create_dir_all(to.parent().expect("a file path")).map_err(|e| e.to_string())?;
        std::fs::copy(root.join(from), &to).map_err(|e| format!("{from}: {e}"))?;
        set_mode(&to, mode)
    };
    put(&format!("target/{profile}/cachemire"), "usr/bin/cachemire", 0o755)?;
    put("resources/cachemire.desktop", "cachemire.desktop", 0o644)?;
    put("resources/cachemire.desktop", "usr/share/applications/cachemire.desktop", 0o644)?;
    put("resources/icon.png", "cachemire.png", 0o644)?;
    put("resources/icon.png", "usr/share/icons/hicolor/256x256/apps/cachemire.png", 0o644)?;
    put("resources/icon.svg", "usr/share/icons/hicolor/scalable/apps/cachemire.svg", 0o644)?;
    bundle_libraries(app_dir, &app_dir.join("usr/bin/cachemire"))?;
    let app_run = app_dir.join("AppRun");
    std::fs::write(&app_run, APP_RUN).map_err(|e| e.to_string())?;
    set_mode(&app_run, 0o755)
}

/// Copies into `usr/lib` the libraries `binary` links (glibc and its loader too), the ones it opens
/// at run time (the sonames written in it, found by `ldconfig`), and what those link in turn.
fn bundle_libraries(app_dir: &Path, binary: &Path) -> Result<()> {
    let mut files = linked(binary)?;
    let installed = installed_libraries()?;
    for soname in opened_sonames(binary)? {
        if files.contains_key(&soname) {
            continue;
        }
        let path = installed.get(&soname).ok_or_else(|| format!("{soname}, opened by the app, isn't installed here: install it first"))?;
        files.extend(linked(path)?);
        files.insert(soname, path.clone());
    }
    let lib = app_dir.join("usr/lib");
    std::fs::create_dir_all(&lib).map_err(|e| e.to_string())?;
    for (name, from) in &files {
        std::fs::copy(from, lib.join(name)).map_err(|e| format!("{}: {e}", from.display()))?;
        set_mode(&lib.join(name), 0o755)?;
    }
    if !files.contains_key("ld-linux-x86-64.so.2") {
        return Err("ldd didn't list the loader ld-linux-x86-64.so.2".into());
    }
    println!("Bundled {} libraries: {}", files.len(), files.keys().cloned().collect::<Vec<_>>().join(" "));
    Ok(())
}

/// The libraries `ldd` lists for `file`, by soname (the loader by its file name), with their paths.
fn linked(file: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let output = Command::new("ldd").arg(file).output().map_err(|e| format!("could not run ldd: {e}"))?;
    if !output.status.success() {
        return Err(format!("ldd {} failed: {}", file.display(), String::from_utf8_lossy(&output.stderr).trim()));
    }
    let mut libraries = BTreeMap::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let line = line.trim();
        if line.contains("not found") {
            return Err(format!("{}: {line}", file.display()));
        }
        let (name, path) = match line.split_once(" => ") {
            Some((name, rest)) => (name, rest),
            None if line.starts_with('/') => (line, line),
            None => continue,
        };
        let path = PathBuf::from(path.split(" (").next().unwrap_or(path));
        // the loader shows as a path (`/lib64/ld-linux-x86-64.so.2`): keep its file name only
        let Some(name) = Path::new(name.split(" (").next().unwrap_or(name)).file_name() else { continue };
        let name = name.to_string_lossy().into_owned();
        libraries.insert(name, path);
    }
    Ok(libraries)
}

/// The 64-bit libraries in the `ldconfig` cache, by soname.
fn installed_libraries() -> Result<BTreeMap<String, PathBuf>> {
    let output = ["ldconfig", "/sbin/ldconfig", "/usr/sbin/ldconfig"]
        .iter()
        .find_map(|program| Command::new(program).arg("-p").output().ok().filter(|o| o.status.success()))
        .ok_or("could not run ldconfig -p")?;
    let mut libraries = BTreeMap::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some((left, path)) = line.trim().split_once(" => ")
            && left.contains("x86-64")
            && let Some(soname) = left.split_whitespace().next()
        {
            libraries.entry(soname.to_string()).or_insert_with(|| PathBuf::from(path));
        }
    }
    Ok(libraries)
}

/// The versioned sonames (`libfoo.so.1`) written in `binary`: the libraries it may `dlopen`.
fn opened_sonames(binary: &Path) -> Result<Vec<String>> {
    let bytes = std::fs::read(binary).map_err(|e| format!("{}: {e}", binary.display()))?;
    let name_char = |b: u8| b.is_ascii_alphanumeric() || b"_+-".contains(&b);
    let mut sonames = std::collections::BTreeSet::new();
    for (at, _) in bytes.windows(4).enumerate().filter(|(_, w)| *w == b".so.") {
        let tail = &bytes[at + 4..];
        let mut version = tail.iter().take_while(|b| b.is_ascii_digit() || **b == b'.').count();
        while version > 0 && tail[version - 1] == b'.' {
            version -= 1;
        }
        let start = (0..at).rev().take_while(|&i| name_char(bytes[i])).last().unwrap_or(at);
        let Some(lib) = bytes[start..at].windows(3).position(|w| w == b"lib") else { continue };
        if version == 0 || !tail[0].is_ascii_digit() {
            continue;
        }
        sonames.insert(String::from_utf8_lossy(&bytes[start + lib..at + 4 + version]).into_owned());
    }
    Ok(sonames.into_iter().collect())
}

/// `appimagetool` from PATH, else the pinned release kept in `target/tools/`, downloaded on
/// first use; the copy kept is checked against [`TOOL_SHA256`] every time.
fn appimagetool(root: &Path) -> Result<PathBuf> {
    if works("appimagetool", "--version") {
        return Ok("appimagetool".into());
    }
    let tool = root.join(format!("target/tools/appimagetool-{TOOL_VERSION}-x86_64.AppImage"));
    if !tool.is_file() {
        println!("appimagetool is not installed: downloading version {TOOL_VERSION} (once)...");
        std::fs::create_dir_all(tool.parent().expect("a file path")).map_err(|e| e.to_string())?;
        let partial = tool.with_extension("AppImage.part");
        run(Command::new("curl").args(["--fail", "--location", "--silent", "--show-error", "-o"]).arg(&partial).arg(TOOL_URL))?;
        if let Err(e) = check_sha256(&partial) {
            let _ = std::fs::remove_file(&partial);
            return Err(e);
        }
        std::fs::rename(&partial, &tool).map_err(|e| e.to_string())?;
    }
    check_sha256(&tool)?;
    set_mode(&tool, 0o755)?;
    Ok(tool)
}

/// Fails unless the file at `path` has the SHA-256 [`TOOL_SHA256`].
fn check_sha256(path: &Path) -> Result<()> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let found: String = Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect();
    if found == TOOL_SHA256 {
        return Ok(());
    }
    Err(format!("{} has SHA-256 {found}, not the expected {TOOL_SHA256}: refusing to run it", path.display()))
}

#[cfg(unix)]
pub fn set_mode(path: &Path, mode: u32) -> Result<()> {
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode)).map_err(|e| e.to_string())
}

#[cfg(not(unix))]
pub fn set_mode(_: &Path, _: u32) -> Result<()> {
    Ok(())
}
