//! Writing: values and hash fields, keys and whole folders, refused on a read-only connection.

use rustc_hash::FxHashSet;

use crate::error::Error;
use crate::key_name::{KeyName, is_text_field};

use crate::session::Checked;
use crate::session::{KeyScan, Session};
use crate::state::{AppState, ensure_writable};

use super::browse::glob_escape;

/// Refuses a hash field whose name isn't UTF-8 text: it is shown, never written.
fn ensure_text_field(field: Option<&str>) -> Result<(), Error> {
    if field.is_some_and(|field| !is_text_field(field)) { Err(Error::BinaryData) } else { Ok(()) }
}

/// A session for a write: refused when the connection is read-only.
async fn write_session(state: &AppState, connection_id: &str) -> Result<Session, Error> {
    ensure_writable(state, connection_id)?;
    Session::open(state, connection_id).await
}

/// [`write_session`] on the connection kept for long reads.
async fn write_background_session(state: &AppState, connection_id: &str) -> Result<Session, Error> {
    ensure_writable(state, connection_id)?;
    Session::open_background(state, connection_id).await
}

/// Writes `value` as what `key` holds: the value of its field `field` for a hash
/// (`Some`), its whole value, TTL kept, for a string (`None`). With `expected` (the
/// value the writer saw), nothing is written when the stored value is another one.
pub async fn write_value(
    state: &AppState,
    connection_id: &str,
    key: &KeyName,
    field: Option<&str>,
    value: &str,
    expected: Option<&str>,
) -> Result<Checked, Error> {
    ensure_text_field(field)?;
    let mut session = write_session(state, connection_id).await?;
    match (field, expected) {
        (Some(field), Some(expected)) => session.hash_set_checked(key, field, expected, value).await,
        (None, Some(expected)) => session.string_set_checked(key, expected, value).await,
        (Some(field), None) => session.hash_set(key, field, value).await.map(|()| Checked::Done),
        (None, None) => session.string_set(key, value).await.map(|()| Checked::Done),
    }
}

/// Moves hash `key`'s field `from` to the new name `to`, with `value` as its value:
/// [`Checked::Taken`], nothing changed, when the hash has a field `to` already. With
/// `expected`, nothing moves when `from` holds another value.
pub async fn rename_hash_field(
    state: &AppState,
    connection_id: &str,
    key: &KeyName,
    from: &str,
    to: &str,
    value: &str,
    expected: Option<&str>,
) -> Result<Checked, Error> {
    ensure_text_field(Some(from))?;
    ensure_text_field(Some(to))?;
    let mut session = write_session(state, connection_id).await?;
    match expected {
        Some(expected) => session.hash_rename_checked(key, from, to, expected, value).await,
        None => Ok(if session.hash_rename(key, from, to, value).await? { Checked::Done } else { Checked::Taken }),
    }
}

/// Writes `value` into a new field `field` of hash `key` (making the hash if there is
/// none): false, nothing changed, when it has that field already.
pub async fn write_new_hash_field(state: &AppState, connection_id: &str, key: &KeyName, field: &str, value: &str) -> Result<bool, Error> {
    ensure_text_field(Some(field))?;
    write_session(state, connection_id).await?.hash_set_new(key, field, value).await
}

/// Removes field `field` from hash `key`.
pub async fn delete_hash_field(state: &AppState, connection_id: &str, key: &KeyName, field: &str) -> Result<(), Error> {
    ensure_text_field(Some(field))?;
    write_session(state, connection_id).await?.hash_delete(key, field).await
}

/// Whether `key` exists.
pub async fn key_exists(state: &AppState, connection_id: &str, key: &KeyName) -> Result<bool, Error> {
    let mut session = Session::open(state, connection_id).await?;
    Ok(session.existing(std::slice::from_ref(key)).await?.first().copied().unwrap_or(false))
}

/// Removes `key`.
pub async fn delete_key(state: &AppState, connection_id: &str, key: &KeyName) -> Result<(), Error> {
    write_session(state, connection_id).await?.unlink(std::slice::from_ref(key)).await
}

/// Renames `from` to `to`: false, nothing changed, when a key `to` exists already.
pub async fn rename_key(state: &AppState, connection_id: &str, from: &KeyName, to: &KeyName) -> Result<bool, Error> {
    write_session(state, connection_id).await?.rename_new(from, to).await
}

/// Every key whose name starts with `prefix`.
async fn keys_under(session: &mut Session, prefix: &KeyName) -> Result<Vec<KeyName>, Error> {
    let mut pattern = glob_escape(prefix.as_bytes());
    pattern.push(b'*');
    let (mut scan, mut keys) = (KeyScan::new(Some(pattern), 1000), FxHashSet::default());
    while let Some(names) = scan.next(session).await? {
        keys.extend(names);
    }
    Ok(keys.into_iter().collect())
}

/// How many keys have a name starting with `prefix` (a folder's keys).
pub async fn count_keys_under(state: &AppState, connection_id: &str, prefix: &KeyName) -> Result<usize, Error> {
    let mut session = Session::open_background(state, connection_id).await?;
    Ok(keys_under(&mut session, prefix).await?.len())
}

/// How many keys one `UNLINK` or one round of renames takes.
const KEYS_PER_WRITE: usize = 500;

/// Removes every key whose name starts with `prefix` (a folder); how many there were.
pub async fn delete_folder(state: &AppState, connection_id: &str, prefix: &KeyName) -> Result<usize, Error> {
    let mut session = write_background_session(state, connection_id).await?;
    let keys = keys_under(&mut session, prefix).await?;
    for chunk in keys.chunks(KEYS_PER_WRITE) {
        session.unlink(chunk).await?;
    }
    Ok(keys.len())
}

/// What moving a folder's keys did.
pub enum FolderMove {
    /// the keys moved, as (old name, new name); with why it stopped when they aren't all
    Moved { moves: Vec<(KeyName, KeyName)>, failed: Option<Error> },
    /// nothing, since this new name is a key already
    Taken(KeyName),
}

/// Moves every key whose name starts with `from` to the same name starting with `to`,
/// once none of the new names is taken.
pub async fn rename_folder(state: &AppState, connection_id: &str, from: &KeyName, to: &KeyName) -> Result<FolderMove, Error> {
    let mut session = write_background_session(state, connection_id).await?;
    let renamed = |key: &KeyName| {
        let mut name = to.as_bytes().to_vec();
        name.extend_from_slice(&key.as_bytes()[from.as_bytes().len()..]);
        KeyName::from(name)
    };
    let moves: Vec<(KeyName, KeyName)> = keys_under(&mut session, from)
        .await?
        .into_iter()
        .map(|key| {
            let new = renamed(&key);
            (key, new)
        })
        .collect();
    for chunk in moves.chunks(KEYS_PER_WRITE) {
        let targets: Vec<KeyName> = chunk.iter().map(|(_, new)| new.clone()).collect();
        if let Some(i) = session.existing(&targets).await?.iter().position(|taken| *taken) {
            return Ok(FolderMove::Taken(targets[i].clone()));
        }
    }
    let mut moved = Vec::with_capacity(moves.len());
    for chunk in moves.chunks(KEYS_PER_WRITE) {
        let mut failed = None;
        match session.rename_new_many(chunk).await {
            Ok(renamed) => {
                for (pair, renamed) in chunk.iter().zip(renamed) {
                    match renamed {
                        Ok(true) => moved.push(pair.clone()),
                        Ok(false) => {}
                        Err(e) => failed = failed.or(Some(e)),
                    }
                }
            }
            Err(e) => failed = Some(e),
        }
        if failed.is_some() {
            return Ok(FolderMove::Moved { moves: moved, failed });
        }
    }
    Ok(FolderMove::Moved { moves: moved, failed: None })
}
