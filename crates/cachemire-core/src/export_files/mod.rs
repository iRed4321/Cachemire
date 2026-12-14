//! Writes keys to JSON files in a folder: one file per folder of keys (`redis-folder-*.json`,
//! its items streamed in), and one per lone key (`redis-key-*.json`), or per parent folder when grouping.

use std::collections::BTreeMap;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use rustc_hash::FxHashSet;
use serde_json::{Value, json};

use crate::error::{Error, ErrorKind, FileError};
use crate::explorer::{self, ExportedKey};
use crate::key_name::KeyName;
use crate::session::Session;
use crate::state::AppState;

/// What to export, as key ids: whole folders (their prefix and every key under it) and lone keys.
#[derive(Clone)]
pub struct Plan {
    pub folders: Vec<(String, Vec<String>)>,
    pub keys: Vec<String>,
    /// lone keys go into one file per parent folder instead of one file each
    pub group: bool,
}

impl Plan {
    pub fn total(&self) -> usize {
        self.folders.iter().map(|(_, keys)| keys.len()).sum::<usize>() + self.keys.len()
    }

    /// The name of the file the plan writes, when it writes just one.
    pub fn sole_file(&self) -> Option<String> {
        let mut files = outputs(self.clone()).into_iter().map(|output| match output {
            Output::Items { file, .. } | Output::Single { file, .. } => file,
        });
        files.next().filter(|_| files.next().is_none())
    }
}

/// How an export ended.
pub struct Outcome {
    pub keys: usize,
    pub cancelled: bool,
    /// keys the server wouldn't give (changed type meanwhile, not allowed): left out
    pub skipped: usize,
}

/// One file to write: many keys under a folder prefix, or a single key.
enum Output {
    Items { file: String, prefix: String, keys: Vec<String> },
    Single { file: String, key: String },
}

/// `value` as a file name's stem: characters a file name can't hold become `_`.
fn file_safe(value: &str) -> String {
    let mut out = String::new();
    for c in value.chars() {
        let bad = matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control();
        if !bad {
            out.push(c);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let out: String = out.trim().chars().take(120).collect();
    if out.is_empty() { "export".to_string() } else { out }
}

/// `dir/file`, or `dir/stem (2).json` and so on when a file already has that name.
fn free_path(dir: &Path, file: &str) -> PathBuf {
    let stem = file.strip_suffix(".json").unwrap_or(file);
    let mut path = dir.join(file);
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{stem} ({n}).json"));
        n += 1;
    }
    path
}

/// `stem` plus `.json`, numbered when another file of this export already has that name,
/// whatever its case (Windows' and macOS' file names ignore it).
fn unique_name(used: &mut FxHashSet<String>, stem: String) -> String {
    let mut name = format!("{stem}.json");
    let mut n = 2;
    while !used.insert(name.to_lowercase()) {
        name = format!("{stem}-{n}.json");
        n += 1;
    }
    name
}

/// The folder a key sits in: its id up to the last `:` (empty for a key at the root).
fn parent_folder(key: &str) -> &str {
    key.rfind(':').map_or("", |i| &key[..=i])
}

fn outputs(plan: Plan) -> Vec<Output> {
    let mut used = FxHashSet::default();
    let mut out = Vec::new();
    let one_lone_key = plan.folders.is_empty() && plan.keys.len() == 1;
    for (prefix, keys) in plan.folders {
        let file = unique_name(&mut used, format!("redis-folder-{}", file_safe(if prefix.is_empty() { "root" } else { &prefix })));
        out.push(Output::Items { file, prefix, keys });
    }
    if plan.group && !one_lone_key {
        let mut buckets: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for key in plan.keys {
            buckets.entry(parent_folder(&key).to_string()).or_default().push(key);
        }
        for (prefix, keys) in buckets {
            let file = unique_name(&mut used, format!("redis-folder-{}", file_safe(if prefix.is_empty() { "root-keys" } else { &prefix })));
            out.push(Output::Items { file, prefix, keys });
        }
    } else {
        for key in plan.keys {
            let file = unique_name(&mut used, format!("redis-key-{}", file_safe(&key)));
            out.push(Output::Single { file, key });
        }
    }
    out
}

fn io_error(e: std::io::Error) -> Error {
    FileError::from(e).into()
}

/// The key as the `{key, type, ttl, value}` object a file holds.
fn item(key: &str, read: &ExportedKey) -> Value {
    let mut item = json!({ "key": KeyName::display_id(key), "type": read.key_type.as_str(), "ttl": read.ttl, "value": read.value });
    if read.truncated {
        item["truncated"] = Value::Bool(true);
    }
    item
}

/// How many chunks wait for the file's thread before the export waits for it.
const SINK_QUEUE: usize = 32;

/// A file written on a blocking thread, fed chunks through a bounded channel: the thread
/// writes `<path>.partial`, stopping at the first error, and [`Sink::finish`] renames it to `path`.
struct Sink {
    sender: Option<tokio::sync::mpsc::Sender<Vec<u8>>>,
    thread: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    // set once the thread has the file open, so `discard` never removes one it didn't make
    created: std::sync::Arc<AtomicBool>,
    path: PathBuf,
    partial: PathBuf,
}

impl Sink {
    fn start(path: &Path) -> Self {
        let (sender, mut receiver) = tokio::sync::mpsc::channel::<Vec<u8>>(SINK_QUEUE);
        let partial = path.with_added_extension("partial");
        let created = std::sync::Arc::new(AtomicBool::new(false));
        let opened = created.clone();
        let writing = partial.clone();
        let thread = tokio::task::spawn_blocking(move || {
            let mut file = BufWriter::new(crate::persist::create_private(&writing)?);
            opened.store(true, Ordering::Relaxed);
            while let Some(chunk) = receiver.blocking_recv() {
                file.write_all(&chunk)?;
            }
            file.flush()?;
            file.get_ref().sync_all()
        });
        Self { sender: Some(sender), thread: Some(thread), created, path: path.to_path_buf(), partial }
    }

    /// Hands `chunk` to the thread; the error that stopped it if it has stopped.
    async fn write(&mut self, chunk: Vec<u8>) -> Result<(), Error> {
        if let Some(sender) = &self.sender
            && sender.send(chunk).await.is_ok()
        {
            return Ok(());
        }
        self.join().await?;
        Err(io_error(std::io::ErrorKind::BrokenPipe.into()))
    }

    /// Waits for the thread to end: after the last chunk is flushed, or with the error it met.
    async fn join(&mut self) -> Result<(), Error> {
        match self.thread.take() {
            Some(thread) => Ok(thread.await?.map_err(io_error)?),
            None => Ok(()),
        }
    }

    /// Writes what is queued, flushes and closes the file, then puts it in place of `path`.
    async fn finish(&mut self) -> Result<(), Error> {
        self.sender = None;
        self.join().await?;
        tokio::fs::rename(&self.partial, &self.path).await.map_err(io_error)
    }

    /// Stops the thread and removes the partial file it made; `path` stays as it was.
    async fn discard(mut self) {
        self.sender = None;
        let _ = self.join().await;
        if self.created.load(Ordering::Relaxed) {
            let _ = tokio::fs::remove_file(&self.partial).await;
        }
    }
}

/// The start of `output`'s file: its prefix and the opening of its items, none for a lone key.
fn file_head(output: &Output) -> Option<Vec<u8>> {
    match output {
        Output::Items { prefix, .. } => Some(format!("{{\n  \"prefix\": {},\n  \"items\": [", Value::from(prefix.as_str())).into_bytes()),
        Output::Single { .. } => None,
    }
}

/// Writes `plan`'s files into `dir`, reading each key off `connection_id`'s server; `progress` gets
/// the keys done so far and the total after each one. A plan writing a single file names it
/// `file_name` when given. Stops at once, leaving the file it was writing out, if `cancel` is set.
pub async fn run(
    state: &AppState,
    connection_id: &str,
    plan: Plan,
    dir: &Path,
    file_name: Option<&str>,
    cancel: &AtomicBool,
    mut progress: impl FnMut(usize, usize),
) -> Result<Outcome, Error> {
    let total = plan.total();
    let mut session = Session::open_background(state, Some(connection_id)).await?;
    tokio::fs::create_dir_all(dir).await.map_err(io_error)?;
    let (mut done, mut skipped) = (0, 0);
    let sole = plan.sole_file().and(file_name);
    for output in outputs(plan) {
        let (file, keys): (&str, &[String]) = match &output {
            Output::Items { file, keys, .. } => (file, keys),
            Output::Single { file, key } => (file, std::slice::from_ref(key)),
        };
        // the file picked in the dialog is replaced; the others never replace one already there
        let path = match sole {
            Some(name) => dir.join(name),
            None => free_path(dir, file),
        };
        let mut writer: Option<Sink> = None;
        let mut written = 0;
        // whether the export was cancelled, or why it failed; the partial file is removed in both cases
        let result: Result<bool, Error> = async {
            for key in keys {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(true);
                }
                let read = match explorer::read_for_export(&mut session, &KeyName::from_id(key)).await {
                    Ok(read) => read,
                    Err(e) if matches!(e.kind(), ErrorKind::Redis | ErrorKind::Denied) => {
                        tracing::warn!(key = %KeyName::display_id(key), "key couldn't be read ({e}); left out");
                        skipped += 1;
                        done += 1;
                        progress(done, total);
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                match read {
                    Some(read) => {
                        let writer = match &mut writer {
                            Some(writer) => writer,
                            None => {
                                let sink = writer.insert(Sink::start(&path));
                                if let Some(head) = file_head(&output) {
                                    sink.write(head).await?;
                                }
                                sink
                            }
                        };
                        let json = item(key, &read);
                        if matches!(output, Output::Single { .. }) {
                            writer.write(serde_json::to_vec_pretty(&json).map_err(FileError::from)?).await?;
                        } else {
                            let text = serde_json::to_string_pretty(&json).map_err(FileError::from)?;
                            writer.write(if written == 0 { b"\n    ".to_vec() } else { b",\n    ".to_vec() }).await?;
                            writer.write(text.replace('\n', "\n    ").into_bytes()).await?;
                        }
                        written += 1;
                    }
                    None => tracing::warn!(key = %KeyName::display_id(key), "key gone before it could be exported; left out"),
                }
                done += 1;
                progress(done, total);
            }
            // no file at all when every key of it was gone
            if let Some(writer) = &mut writer {
                if matches!(output, Output::Items { .. }) {
                    writer.write(format!("\n  ],\n  \"totalKeys\": {written}\n}}").into_bytes()).await?;
                }
                writer.finish().await?;
            }
            Ok(false)
        }
        .await;
        match result {
            Ok(false) => {}
            Ok(true) | Err(_) => {
                if let Some(writer) = writer.take() {
                    writer.discard().await;
                }
                return result.map(|_| Outcome { keys: done, cancelled: true, skipped });
            }
        }
    }
    Ok(Outcome { keys: done, cancelled: false, skipped })
}

#[cfg(test)]
mod tests;
