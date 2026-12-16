//! `cargo xtask build-deb`: a Debian package in `target/debian/`, laid out by the
//! `[package.metadata.deb]` table of the app's `Cargo.toml` and built by `cargo-deb` (installed if missing).

use std::path::PathBuf;
use std::process::Command;

use crate::tools::{Result, cargo, repo_root, run, works, zip_file};
use crate::version::in_release;

pub fn run_task(fast: bool, stable: bool, as_version: Option<&str>, with_zip: bool) -> Result<()> {
    if !cfg!(target_os = "linux") {
        return Err("build-deb only runs on Linux".into());
    }
    in_release(fast, stable, as_version, || build(fast, with_zip, false).map(drop))
}

/// Packages the .deb and returns its path; with `no_build`, from the binary already in `target/<profile>`.
pub fn build(fast: bool, with_zip: bool, no_build: bool) -> Result<PathBuf> {
    if !works("cargo-deb", "--version") {
        println!("cargo-deb is not installed: installing it (once)...");
        run(cargo().args(["install", "cargo-deb", "--locked"]))?;
    }
    // without dpkg-shlibdeps the package names no glibc version: it would install where the binary can't start
    if Command::new("dpkg-shlibdeps").arg("--version").output().is_err() {
        if std::env::var_os("GITHUB_ACTIONS").is_some() {
            return Err("dpkg-shlibdeps is missing (package dpkg-dev): the .deb would name no library versions".into());
        }
        println!("dpkg-shlibdeps is missing (package dpkg-dev): this .deb names no library versions");
    }
    let out = repo_root().join("target/debian");
    let profile = if fast { "fast" } else { "release" };
    run(cargo()
        .current_dir(repo_root())
        .args(["deb", "--package", "cachemire", "--locked", "--profile", profile])
        .args(no_build.then_some("--no-build")))?;
    println!("\nPackage written under {}", out.display());
    // the package cargo-deb just wrote: the newest .deb of the folder
    let newest = std::fs::read_dir(&out)
        .map_err(|e| e.to_string())?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "deb"))
        .max_by_key(|path| std::fs::metadata(path).and_then(|m| m.modified()).ok())
        .ok_or("no .deb package found")?;
    if with_zip {
        zip_file(&newest, &newest.with_extension("deb.zip"), 0o644)?;
    }
    Ok(newest)
}
