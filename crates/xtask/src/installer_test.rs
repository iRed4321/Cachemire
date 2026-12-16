//! `cargo xtask build-installer-test`: the real MSI (`cargo lacet msi`) around the stand-in app of
//! `installer-test`, built as a given version, in target/installer-test. Quick to build, for trying
//! installs, updates and removals.

use std::process::Command;

use crate::tools::{Result, cargo, repo_root, run, works};

pub fn run_task(version: &str) -> Result<()> {
    if cfg!(not(windows)) {
        return Err("the installer test is an MSI: it can only be built on Windows".into());
    }
    let version = semver::Version::parse(version).map_err(|e| format!("{version} is not a version: {e}"))?.to_string();
    let root = repo_root();
    println!("Building the installer test of Cachemire {version}...");
    run(cargo()
        .current_dir(&root)
        .args(["build", "--release", "--locked", "--package", "installer-test"])
        .env("CACHEMIRE_VERSION", &version))?;
    let exe = root.join("target/release").join(format!("installer-test{}", std::env::consts::EXE_SUFFIX));
    let msi = root.join(format!("target/installer-test/Cachemire-{version}-installer-test-x64.msi"));
    // cargo-lacet: on the PATH in CI (lacet action), else `cargo lacet` once installed
    let mut lacet = if works("cargo-lacet", "--version") {
        Command::new("cargo-lacet")
    } else {
        let mut cargo = cargo();
        cargo.arg("lacet");
        cargo
    };
    run(lacet.current_dir(&root).arg("msi").arg("--exe").arg(&exe).args(["--version", &version]).arg("--out").arg(&msi))
}
