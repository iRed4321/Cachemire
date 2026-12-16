//! Reading and writing the app's JSON files (`databases.json`, `settings.json`)
//! so that a crash or a bad file can't cost the user what they saved.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};

use parking_lot::{Condvar, Mutex};
use rustc_hash::FxHashMap;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::{Error, FileError};

/// What reading a file gave.
pub enum Loaded<T> {
    /// there is no file: a first run
    Missing,
    Read(T),
    /// the file is there but can't be used (not valid JSON, an unknown shape,
    /// unreadable); why, for the log
    Unusable(String),
}

/// What `path` holds, once the saves queued for it (see [`save_later`]) are written.
pub fn load<T: DeserializeOwned>(path: &Path) -> Loaded<T> {
    flush(Some(path), None);
    match fs::read_to_string(path) {
        Ok(json) => match serde_json::from_str(&json) {
            Ok(value) => Loaded::Read(value),
            Err(e) => Loaded::Unusable(e.to_string()),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Loaded::Missing,
        Err(e) => Loaded::Unusable(e.to_string()),
    }
}

/// Moves a file that can't be used out of the way, keeping it (`<name>.unusable-<ms>`
/// next to it), so that starting again from defaults, and saving those, doesn't
/// destroy what was in it. Returns where it went.
pub fn set_aside(path: &Path) -> Option<PathBuf> {
    let stamp = crate::now_ms();
    let name = path.file_name()?.to_string_lossy().into_owned();
    let target = path.with_file_name(format!("{name}.unusable-{stamp}"));
    fs::rename(path, &target).ok().map(|()| target)
}

/// Creates (or truncates) `path` readable by its owner only, since the app's files can
/// hold passwords; the rename in [`save`] keeps that.
pub fn create_private(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Creates `dir` and its missing parents, those it creates open to their owner only.
pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// [`create_private_dir`], and on Unix `dir` itself made owner-only if an earlier run made it open.
pub fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    create_private_dir(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::metadata(dir)?.permissions().mode() & 0o077 != 0 {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

/// A store's file read at startup: what it holds (`None` with no file), and whether the
/// store may save over it. A file that can't be used is moved aside first (see
/// [`set_aside`]); one that can't be moved is never written over this run.
pub fn load_store<T: DeserializeOwned>(path: &Path) -> (Option<T>, bool) {
    match load(path) {
        Loaded::Read(value) => (Some(value), true),
        Loaded::Missing => (None, true),
        Loaded::Unusable(why) => match set_aside(path) {
            Some(kept) => {
                tracing::error!("{} can't be read ({why}); kept as {}", path.display(), kept.display());
                (None, true)
            }
            None => {
                tracing::error!("{} can't be read ({why}) nor moved aside: nothing is saved over it", path.display());
                (None, false)
            }
        },
    }
}

/// Writes `value` as pretty JSON via a temp file, flushed then renamed over
/// the original, so the file is always the old content or the whole new one
/// — writing in place would truncate first, risking an unparseable half-write.
pub fn save<T: Serialize>(path: &Path, value: &T) -> Result<(), Error> {
    write_whole(path, &serde_json::to_vec_pretty(value).map_err(FileError::from)?)
}

/// Writes `json` to `path` as [`save`] does.
fn write_whole(path: &Path, json: &[u8]) -> Result<(), Error> {
    if let Some(dir) = path.parent() {
        create_private_dir(dir).map_err(FileError::from)?;
    }
    let name = path.file_name().ok_or_else(|| FileError::NoFileName(path.to_path_buf()))?.to_string_lossy().into_owned();
    let temporary = path.with_file_name(format!("{name}.tmp"));
    let written = (|| -> std::io::Result<()> {
        let mut file = create_private(&temporary)?;
        file.write_all(json)?;
        file.sync_all()?;
        fs::rename(&temporary, path)
    })();
    written.map_err(|e| {
        let _ = fs::remove_file(&temporary);
        FileError::from(e).into()
    })
}

/// The files a writer thread is on, each with the contents to write after (only the last asked for).
static QUEUES: LazyLock<Mutex<FxHashMap<PathBuf, Option<Vec<u8>>>>> = LazyLock::new(Mutex::default);

/// Signalled each time a writer thread is done with its file.
static DONE: Condvar = Condvar::new();

/// What is told of a save [`save_later`] couldn't make.
type Report = Box<dyn Fn(&Path, &Error) + Send + Sync>;

/// Told of a save [`save_later`] couldn't make; logged if nothing is set.
static ON_FAILURE: OnceLock<Report> = OnceLock::new();

/// Sets what is told of a failed [`save_later`] (once; later calls are ignored).
pub fn on_save_failure(report: impl Fn(&Path, &Error) + Send + Sync + 'static) {
    let _ = ON_FAILURE.set(Box::new(report));
}

/// [`save`] on a thread of the file's own: `value` is serialized here, written there. Saves
/// asked while one is written coalesce: only the last is written next. A failure goes to
/// [`on_save_failure`]'s report.
pub fn save_later<T: Serialize>(path: &Path, value: &T) -> Result<(), Error> {
    let json = serde_json::to_vec_pretty(value).map_err(FileError::from)?;
    let mut queues = QUEUES.lock();
    if let Some(next) = queues.get_mut(path) {
        *next = Some(json);
        return Ok(());
    }
    queues.insert(path.to_path_buf(), None);
    let file = path.to_path_buf();
    let started = std::thread::Builder::new().name("save".into()).spawn(move || {
        let mut json = json;
        loop {
            if let Err(error) = write_whole(&file, &json) {
                match ON_FAILURE.get() {
                    Some(report) => report(&file, &error),
                    None => tracing::error!("couldn't save {}: {error}", file.display()),
                }
            }
            let mut queues = QUEUES.lock();
            match queues.get_mut(&file).and_then(Option::take) {
                Some(next) => json = next,
                None => {
                    queues.remove(&file);
                    DONE.notify_all();
                    return;
                }
            }
        }
    });
    if let Err(e) = started {
        queues.remove(path);
        drop(queues);
        tracing::warn!("no thread to save {} on ({e}): saved here", path.display());
        return save(path, value);
    }
    Ok(())
}

/// Waits until the saves queued for `path` (every file's with `None`) are written, at most `limit`.
pub fn flush(path: Option<&Path>, limit: Option<std::time::Duration>) {
    let deadline = limit.map(|limit| std::time::Instant::now() + limit);
    let mut queues = QUEUES.lock();
    while path.map_or(!queues.is_empty(), |path| queues.contains_key(path)) {
        match deadline {
            Some(deadline) => {
                if DONE.wait_until(&mut queues, deadline).timed_out() {
                    tracing::warn!("saves still waiting to be written: {}", queues.len());
                    return;
                }
            }
            None => DONE.wait(&mut queues),
        }
    }
}

/// What `path` holds once the saves queued for it are written: for tests.
#[cfg(test)]
pub(crate) fn read_saved(path: &Path) -> std::io::Result<String> {
    flush(Some(path), None);
    fs::read_to_string(path)
}

#[cfg(test)]
mod tests;
