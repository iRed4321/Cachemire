//! Reading a single key's value: whole, a part at a time, a hash a page at a time, or for export.

use rustc_hash::{FxHashMap, FxHashSet};

use crate::error::{Error, Invalid, NotFound};
use crate::key_name::{KeyName, display_bytes};
use serde_json::Value;

use crate::redis_value_type::RedisValueType;
use crate::session::{Session, lossy, stream_fields};
use crate::state::AppState;

/// Reads stream entries as `{id, values}` objects, from the start.
async fn read_stream(session: &mut Session, key: &KeyName, limit: Option<usize>) -> Result<Vec<Value>, Error> {
    let raw = session.stream_head(key, limit).await?;

    Ok(raw.into_iter().map(|(id, fields)| serde_json::json!({ "id": id, "values": stream_fields(fields) })).collect())
}

pub(super) fn score_to_json(score: f64) -> Value {
    serde_json::Number::from_f64(score).map(Value::Number).unwrap_or(Value::Null)
}

struct ReadValueResult {
    value: Value,
    truncated: bool,
}

fn no_truncation(value: Value) -> ReadValueResult {
    ReadValueResult { value, truncated: false }
}

/// Orders items by field name for display, in natural order (`a2` before `a10`, `2` before `10`),
/// or its reverse when `descending`: `HSCAN` gives them in an arbitrary bucket order.
pub(super) fn sort_by_field_name<T>(items: &mut [T], name: impl Fn(&T) -> &str, descending: bool) {
    items.sort_by(|a, b| if descending { natord::compare(name(b), name(a)) } else { natord::compare(name(a), name(b)) });
}

/// Values of a hash's fields, as [`fetch_hash_fields_as_map`] reads them: a JSON object
/// in field order, the size in bytes of each field left out for being too big, and which
/// values aren't UTF-8 text.
pub struct HashValues {
    pub values: serde_json::Map<String, Value>,
    pub oversized: FxHashMap<String, usize>,
    /// the fields whose value isn't UTF-8 text
    pub binary: FxHashSet<String>,
}

/// Fetches `field_names`' values via `HMGET` into a JSON object in that order (a field
/// deleted since is skipped); with `max_bytes`, a pipelined `HSTRLEN` first leaves out
/// any value past it. Needs serde_json's `preserve_order` for the order to reach the UI.
async fn fetch_hash_fields_as_map(
    session: &mut Session,
    key: &KeyName,
    field_names: Vec<String>,
    max_bytes: Option<usize>,
) -> Result<HashValues, Error> {
    let mut oversized = FxHashMap::default();
    let mut binary = FxHashSet::default();
    let field_names = match max_bytes {
        Some(max) => {
            let sizes = session.hash_value_sizes(key, &field_names).await?;
            field_names
                .into_iter()
                .zip(sizes)
                .filter_map(|(field, size)| {
                    if size <= max {
                        return Some(field);
                    }
                    oversized.insert(field, size);
                    None
                })
                .collect()
        }
        None => field_names,
    };
    let values = session.hash_values(key, &field_names).await?;

    let mut map = serde_json::Map::new();
    for (field, value) in field_names.into_iter().zip(values) {
        let Some((text, is_binary)) = value else { continue };
        if is_binary {
            binary.insert(field.clone());
        }
        map.insert(field, Value::String(text));
    }
    Ok(HashValues { values: map, oversized, binary })
}

/// How many field names of a hash are read before they are sorted and shown: a
/// hash up to this size is shown fully sorted; past it, a batch at a time.
pub const HASH_NAMES_BATCH: usize = 10_000;

/// The longest string value read; past it, the value is cut and marked so.
pub const MAX_STRING_BYTES: usize = 4 * 1024 * 1024;

/// The biggest hash field value the key panel reads with its page; a bigger one is
/// shown by its size, and read only when it's opened, saved, copied or asked for.
pub const MAX_FIELD_BYTES: usize = 4 * 1024 * 1024;

/// The field names of `key` from `HSCAN` cursor `cursor` on, until `limit` are read
/// or the scan ends (cursor 0), without the duplicates a scan may repeat. Each step
/// is short, so a huge hash never holds the server up the way `HKEYS` would.
async fn scan_field_names(session: &mut Session, key: &KeyName, mut cursor: u64, limit: usize) -> Result<(Vec<String>, u64), Error> {
    let mut seen = FxHashSet::default();
    let mut names = Vec::new();
    loop {
        let (next, batch) = session.hash_scan_names(key, cursor, 1000).await?;
        names.extend(batch.into_iter().filter(|name| seen.insert(name.clone())));
        cursor = next;
        if cursor == 0 || names.len() >= limit {
            return Ok((names, cursor));
        }
    }
}

/// Reads a hash bounded to `max_items` fields, in field-name order among those read,
/// instead of a full `HGETALL`.
async fn read_hash_bounded(session: &mut Session, key: &KeyName, max_items: usize) -> Result<ReadValueResult, Error> {
    let total = session.hash_len(key).await?;
    let (mut field_names, _) = scan_field_names(session, key, 0, max_items).await?;
    field_names.truncate(max_items);
    sort_by_field_name(&mut field_names, |name| name.as_str(), false);

    let HashValues { values, .. } = fetch_hash_fields_as_map(session, key, field_names, None).await?;
    Ok(ReadValueResult { truncated: total > values.len(), value: Value::Object(values) })
}

/// Same idea as [`read_hash_bounded`] but for sets via `SSCAN` instead of a
/// full `SMEMBERS`.
async fn read_set_bounded(session: &mut Session, key: &KeyName, max_items: usize) -> Result<ReadValueResult, Error> {
    let total = session.set_len(key).await?;

    let mut items: Vec<String> = Vec::new();
    let mut cursor: u64 = 0;
    let count_hint = max_items.clamp(10, 1000);
    while items.len() < max_items {
        let (next_cursor, chunk) = session.set_scan(key, cursor, count_hint).await?;
        let room = max_items - items.len();
        items.extend(chunk.into_iter().take(room));
        cursor = next_cursor;
        if cursor == 0 {
            break;
        }
    }

    Ok(ReadValueResult { truncated: total > items.len(), value: Value::Array(items.into_iter().map(Value::String).collect()) })
}

/// Reads up to `max_items` entries of a collection, and of a string its first `MAX_STRING_BYTES`
/// unless `whole_string`.
async fn read_value(
    session: &mut Session,
    key: &KeyName,
    value_type: &RedisValueType,
    max_items: usize,
    whole_string: bool,
) -> Result<ReadValueResult, Error> {
    match value_type {
        RedisValueType::String if whole_string => Ok(no_truncation(Value::String(lossy(session.string_whole(key).await?)))),
        RedisValueType::String => {
            let (len, head) = session.string_head(key, MAX_STRING_BYTES).await?;
            Ok(ReadValueResult { value: Value::String(lossy(head)), truncated: len > MAX_STRING_BYTES })
        }
        RedisValueType::Hash => read_hash_bounded(session, key, max_items).await,
        RedisValueType::List => {
            let (total, items) = session.list_head(key, max_items).await?;
            Ok(ReadValueResult { truncated: total > max_items, value: Value::Array(items.into_iter().map(Value::String).collect()) })
        }
        RedisValueType::Set => read_set_bounded(session, key, max_items).await,
        RedisValueType::Zset => {
            let (total, items) = session.zset_head(key, max_items).await?;
            Ok(ReadValueResult {
                truncated: total > max_items,
                value: Value::Array(
                    items.into_iter().map(|(member, score)| Value::Array(vec![Value::String(member), score_to_json(score)])).collect(),
                ),
            })
        }
        RedisValueType::Stream => {
            let total = session.stream_len(key).await?;
            Ok(ReadValueResult { value: Value::Array(read_stream(session, key, Some(max_items)).await?), truncated: total > max_items })
        }
        // (get_key_details answers a missing key before it reads anything)
        RedisValueType::Missing => Err(NotFound::Key.into()),
        RedisValueType::Other(other) => Ok(no_truncation(Value::String(format!("[unsupported type: {other}]")))),
    }
}

/// The most entries of one key an export reads; a bigger key is cut and marked `truncated`.
pub const EXPORT_MAX_ITEMS: usize = 1_000_000;

/// A key as an export writes it.
pub struct ExportedKey {
    pub key_type: RedisValueType,
    pub ttl: i64,
    pub value: Value,
    pub truncated: bool,
}

/// Reads a key whole for an export: its type, TTL (-1 for none) and value; `None` once it is gone.
pub async fn read_for_export(session: &mut Session, key: &KeyName) -> Result<Option<ExportedKey>, Error> {
    let (key_type, ttl) = session.type_and_ttl(key).await?;
    if key_type == RedisValueType::Missing {
        return Ok(None);
    }
    let read = read_value(session, key, &key_type, EXPORT_MAX_ITEMS, true).await?;
    Ok(Some(ExportedKey { key_type, ttl: ttl.max(-1), value: read.value, truncated: read.truncated }))
}

/// [`read_for_export`] on a session of `connection_id`.
pub async fn read_key_for_export(state: &AppState, connection_id: &str, key: &KeyName) -> Result<Option<ExportedKey>, Error> {
    let mut session = Session::open(state, connection_id).await?;
    read_for_export(&mut session, key).await
}

pub struct KeyDetails {
    pub key_type: RedisValueType,
    pub ttl: i64,
    pub value: Value,
    pub truncated: bool,
    /// For a hash: the field names read so far, sorted as shown; `value` holds only one
    /// page, the rest are read a page at a time as the panel scrolls or a search
    /// needs them. `None` for every other type.
    pub all_field_names: Option<Vec<String>>,
    /// For a hash: the size in bytes of each field of the page left out of `value`
    /// for being over [`MAX_FIELD_BYTES`].
    pub oversized: FxHashMap<String, usize>,
    /// For a hash: where in `all_field_names` the fields of `value` start.
    pub page_start: usize,
    /// For a hash: how many fields it has, and where the scan of its names goes on
    /// (`None` once every name is read).
    pub field_count: usize,
    pub names_cursor: Option<u64>,
    /// For a string: its value isn't UTF-8 text.
    pub binary_value: bool,
    /// For a hash: the fields of the page in `value` whose value isn't UTF-8 text.
    pub binary_fields: FxHashSet<String>,
}

impl KeyDetails {
    /// A hash with no field yet: one made in the app, which Redis only stores
    /// once it has a field.
    pub fn empty_hash() -> Self {
        Self {
            key_type: RedisValueType::Hash,
            ttl: -1,
            value: Value::Object(serde_json::Map::new()),
            truncated: false,
            all_field_names: Some(Vec::new()),
            oversized: FxHashMap::default(),
            page_start: 0,
            field_count: 0,
            names_cursor: None,
            binary_value: false,
            binary_fields: FxHashSet::default(),
        }
    }
}

/// Fetches a key's type, TTL, and value, bounded to `max_items` entries for
/// hash/list/set/zset/stream; a hash's value is the page holding `focus`, else the first.
/// Type and TTL come in one pipelined round-trip; a missing key is type `none`.
pub async fn get_key_details(
    state: &AppState,
    connection_id: &str,
    key: &KeyName,
    max_items: usize,
    hash_page_size: usize,
    focus: Option<&str>,
    descending: bool,
) -> Result<KeyDetails, Error> {
    if key.as_bytes().is_empty() {
        return Err(Invalid::KeyRequired.into());
    }
    let mut session = Session::open(state, connection_id).await?;
    let (key_type, ttl) = session.type_and_ttl(key).await?;
    if key_type == RedisValueType::Missing {
        return Err(NotFound::Key.into());
    }
    let ttl = ttl.max(-1);

    if key_type == RedisValueType::Hash {
        let field_count = session.hash_len(key).await?;
        let (mut names, cursor) = scan_field_names(&mut session, key, 0, HASH_NAMES_BATCH).await?;
        // a field asked for that this batch doesn't hold is shown with it
        if let Some(focus) = focus
            && cursor != 0
            && !names.iter().any(|n| n == focus)
            && session.hash_exists(key, focus).await?
        {
            names.push(focus.to_string());
        }
        sort_by_field_name(&mut names, |name| name.as_str(), descending);
        let page_start = focus.and_then(|f| names.iter().position(|n| n == f)).map_or(0, |i| i / hash_page_size * hash_page_size);
        let page: Vec<String> = names.iter().skip(page_start).take(hash_page_size).cloned().collect();
        let HashValues { values, oversized, binary } = fetch_hash_fields_as_map(&mut session, key, page, Some(MAX_FIELD_BYTES)).await?;
        let names_cursor = (cursor != 0).then_some(cursor);
        return Ok(KeyDetails {
            key_type,
            ttl,
            value: Value::Object(values),
            truncated: false,
            all_field_names: Some(names),
            oversized,
            page_start,
            field_count,
            names_cursor,
            binary_value: false,
            binary_fields: binary,
        });
    }

    if key_type == RedisValueType::String {
        let (len, head) = session.string_head(key, MAX_STRING_BYTES).await?;
        let (text, binary_value) = display_bytes(&head);
        return Ok(KeyDetails {
            key_type,
            ttl,
            value: Value::String(text),
            truncated: len > MAX_STRING_BYTES,
            all_field_names: None,
            oversized: FxHashMap::default(),
            page_start: 0,
            field_count: 0,
            names_cursor: None,
            binary_value,
            binary_fields: FxHashSet::default(),
        });
    }

    let read = read_value(&mut session, key, &key_type, max_items, false).await?;
    Ok(KeyDetails {
        key_type,
        ttl,
        value: read.value,
        truncated: read.truncated,
        all_field_names: None,
        oversized: FxHashMap::default(),
        page_start: 0,
        field_count: 0,
        names_cursor: None,
        binary_value: false,
        binary_fields: FxHashSet::default(),
    })
}

/// The next batch of a hash's field names, from where the last one's scan stopped:
/// sorted among themselves, and where the scan goes on (`None` at its end).
pub async fn hash_more_names(
    state: &AppState,
    connection_id: &str,
    key: &KeyName,
    cursor: u64,
    descending: bool,
) -> Result<(Vec<String>, Option<u64>), Error> {
    let mut session = Session::open(state, connection_id).await?;
    let (mut names, next) = scan_field_names(&mut session, key, cursor, HASH_NAMES_BATCH).await?;
    sort_by_field_name(&mut names, |name| name.as_str(), descending);
    Ok((names, (next != 0).then_some(next)))
}

/// The values of exactly `names` (known field names of a hash), those over
/// [`MAX_FIELD_BYTES`] left out: a page past the first, fetched on scroll, search
/// or JSON path filter.
pub async fn hash_field_page(state: &AppState, connection_id: &str, key: &KeyName, names: &[String]) -> Result<HashValues, Error> {
    if names.is_empty() {
        return Ok(HashValues { values: Default::default(), oversized: Default::default(), binary: Default::default() });
    }
    let mut session = Session::open(state, connection_id).await?;
    fetch_hash_fields_as_map(&mut session, key, names.to_vec(), Some(MAX_FIELD_BYTES)).await
}

/// The values of `names` in a hash, whatever their size, in that order (`None` for
/// a field that is gone), each with whether it isn't UTF-8 text.
pub async fn hash_full_values(
    state: &AppState,
    connection_id: &str,
    key: &KeyName,
    names: &[String],
) -> Result<Vec<Option<(String, bool)>>, Error> {
    let mut session = Session::open(state, connection_id).await?;
    session.hash_values(key, names).await
}
