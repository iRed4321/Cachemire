//! The app's log: a file per day in `logs/` beside the saved data (the last week is
//! kept), and stderr in debug builds. `CACHEMIRE_LOG` sets the levels, as `warn,cachemire=debug`.

use std::path::{Path, PathBuf};

use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::filter::Targets;
use tracing_subscriber::prelude::*;

const DEFAULT_FILTER: &str = "warn,cachemire=info";

/// The folder of the log files.
pub fn dir() -> PathBuf {
    cachemire_core::state::resolve_data_file().with_file_name("logs")
}

/// Opens the log folder in the user's file explorer, made first if it isn't there.
pub fn open_dir() -> std::io::Result<()> {
    let dir = dir();
    cachemire_core::persist::ensure_private_dir(&dir)?;
    open::that_detached(dir)
}

/// Makes `dir` owner-only, and on Unix the log files already in it too.
fn private_logs(dir: &Path) -> std::io::Result<()> {
    cachemire_core::persist::ensure_private_dir(dir)?;
    #[cfg(unix)]
    for entry in std::fs::read_dir(dir)?.flatten() {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(entry.path(), std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Starts logging into `dir`; the guard flushes the file when dropped, so it is kept
/// until the app ends. Panics are logged too, then reported as before.
pub fn init(dir: &Path) -> Option<WorkerGuard> {
    let parse = |text: &str| text.parse::<Targets>().ok();
    let filter = std::env::var("CACHEMIRE_LOG").ok().and_then(|text| parse(&text)).or_else(|| parse(DEFAULT_FILTER)).unwrap_or_default();
    if let Err(e) = private_logs(dir) {
        eprintln!("couldn't make the log folder {} private: {e}", dir.display());
    }
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("cachemire")
        .filename_suffix("log")
        .max_log_files(7)
        .build(dir);
    let (file, guard) = match appender {
        Ok(appender) => {
            let (writer, guard) = tracing_appender::non_blocking(appender);
            (Some(tracing_subscriber::fmt::layer().with_ansi(false).with_writer(writer)), Some(guard))
        }
        Err(e) => {
            eprintln!("can't write the log to {}: {e}", dir.display());
            (None, None)
        }
    };
    let stderr = cfg!(debug_assertions).then(|| tracing_subscriber::fmt::layer().with_writer(std::io::stderr));
    tracing_subscriber::registry().with(filter).with(file).with(stderr).init();

    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("{info}\n{}", std::backtrace::Backtrace::force_capture());
        report(info);
    }));
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "Cachemire starting");
    guard
}
