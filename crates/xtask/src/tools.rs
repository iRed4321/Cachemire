//! Helpers shared by the tasks: running commands and finding the repository.

use std::path::{Path, PathBuf};
use std::process::Command;

pub type Result<T> = std::result::Result<T, String>;

/// The repository root (the folder holding the workspace's `Cargo.toml`).
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().and_then(Path::parent).expect("xtask sits in crates/ of the repository").to_path_buf()
}

/// The `cargo` that is running this task.
pub fn cargo() -> Command {
    Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
}

/// Whether `program` starts and succeeds with `arg` (e.g. `--version`).
pub fn works(program: impl AsRef<std::ffi::OsStr>, arg: &str) -> bool {
    Command::new(program).arg(arg).output().is_ok_and(|o| o.status.success())
}

/// Runs `command` with its output shown, failing if it can't start or exits non-zero.
pub fn run(command: &mut Command) -> Result<()> {
    let shown = format!("{command:?}").replace('"', "");
    println!("> {shown}");
    let status = command.status().map_err(|e| format!("could not run `{shown}`: {e}"))?;
    status.success().then_some(()).ok_or_else(|| format!("`{shown}` failed ({status})"))
}
