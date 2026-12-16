//! Listing the keyspace: a level at a time into folders (`scan_namespaces`), or walked whole.

use rustc_hash::FxHashSet;

use crate::error::Error;
use crate::key_name::KeyName;

use crate::session::{KeyScan, Session, TypedKey};
use crate::state::AppState;

/// One increment of a level listing from [`scan_namespaces`]. `folders`
/// holds only prefixes first seen this batch; `keys` may repeat (per SCAN's
/// guarantees) — consumers dedupe by name.
pub struct NamespaceBatch {
    pub folders: Vec<KeyName>,
    pub keys: Vec<TypedKey>,
}

/// `bytes` as a MATCH pattern matching exactly itself: the glob's special
/// characters are backslash-escaped.
pub(super) fn glob_escape(bytes: &[u8]) -> Vec<u8> {
    let mut escaped = Vec::with_capacity(bytes.len());
    for &b in bytes {
        if matches!(b, b'*' | b'?' | b'[' | b']' | b'\\') {
            escaped.push(b'\\');
        }
        escaped.push(b);
    }
    escaped
}

/// Lists one "level" of the keyspace under `prefix` into `delimiter`-folders,
/// streaming through `on_batch` as SCAN advances (uncapped — a partial
/// listing can't be topped up later). `keep_going` stops it quietly if reset.
pub async fn scan_namespaces(
    state: &AppState,
    connection_id: &str,
    prefix: &KeyName,
    delimiter: &str,
    keep_going: impl Fn() -> bool,
    mut on_batch: impl FnMut(NamespaceBatch),
) -> Result<(), Error> {
    let mut session = Session::open(state, connection_id).await?;

    // SCAN cursors the whole keyspace regardless of MATCH, so a prefix's
    // cost is round trips, not results — a bigger COUNT there skips more
    // server-side per trip; with no prefix a smaller COUNT bounds each reply.
    let prefix = prefix.as_bytes();
    let delimiter = delimiter.as_bytes();
    let (match_pattern, count) =
        if prefix.is_empty() { (b"*".to_vec(), 1000) } else { ([glob_escape(prefix), b"*".to_vec()].concat(), 10_000) };

    let mut seen_folders: FxHashSet<Vec<u8>> = FxHashSet::default();
    let mut scan = KeyScan::new(Some(match_pattern), count);

    while keep_going() {
        let Some(batch) = scan.next(&mut session).await? else { break };

        let mut folders: Vec<KeyName> = Vec::new();
        let mut leaf_keys: Vec<KeyName> = Vec::new();
        for key in batch {
            let bytes = key.as_bytes();
            if !bytes.starts_with(prefix) {
                continue;
            }

            let remainder = &bytes[prefix.len()..];
            let delimiter_at = if delimiter.is_empty() { None } else { remainder.windows(delimiter.len()).position(|w| w == delimiter) };
            match delimiter_at {
                Some(at) => {
                    // the folder's full name is a prefix of the key itself, so
                    // nothing is allocated for keys under an already-seen folder
                    let end = prefix.len() + at + delimiter.len();
                    if !seen_folders.contains(&bytes[..end]) {
                        seen_folders.insert(bytes[..end].to_vec());
                        folders.push(key.prefix(end));
                    }
                }
                None => leaf_keys.push(key),
            }
        }

        let keys = session.types(leaf_keys).await?;
        if !folders.is_empty() || !keys.is_empty() {
            on_batch(NamespaceBatch { folders, keys });
        }
    }
    Ok(())
}

/// One page of [`walk_keyspace`]: the keys of one SCAN page, typed (SCAN may
/// repeat a key already delivered — consumers dedupe by name).
pub struct WalkBatch {
    pub keys: Vec<TypedKey>,
    /// keys walked so far, and how many the database held when the walk began
    /// (`DBSIZE`, 0 if that couldn't be told)
    pub scanned: usize,
    pub total: usize,
    /// the walk is over: the cursor came back to 0, or `max_keys` were walked
    pub done: bool,
    pub capped: bool,
}

/// Walks every key of the keyspace once with SCAN, a typed page at a time through `on_batch`
/// (whose future is awaited before the next page), stopping after `max_keys`. `keep_going`
/// stops it quietly once false (a reload, another connection).
pub async fn walk_keyspace<F: std::future::Future<Output = ()>>(
    state: &AppState,
    connection_id: &str,
    max_keys: usize,
    keep_going: impl Fn() -> bool,
    mut on_batch: impl FnMut(WalkBatch) -> F,
) -> Result<(), Error> {
    let mut session = Session::open_background(state, connection_id).await?;
    let total = session.dbsize().await.unwrap_or(0);
    let (mut scan, mut scanned) = (KeyScan::new(None, 1000), 0usize);
    while keep_going() {
        let Some(names) = scan.next(&mut session).await? else { break };
        scanned += names.len();
        let keys = session.types(names).await?;
        let capped = !scan.finished() && scanned >= max_keys;
        let done = scan.finished() || capped;
        on_batch(WalkBatch { keys, scanned, total, done, capped }).await;
        if done {
            break;
        }
    }
    Ok(())
}
