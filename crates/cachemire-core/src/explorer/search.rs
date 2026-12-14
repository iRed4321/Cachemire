//! Searching the values of the whole instance: every key's entries, read page by page.

use futures_util::stream::{FuturesOrdered, StreamExt};

use crate::error::{Error, ErrorKind};
use crate::key_name::KeyName;

use crate::redis_value_type::RedisValueType;
use crate::session::{KeyScan, ScriptKey, Session, TypedKey, lossy, pairs};
use crate::state::AppState;

/// A key's searchable content as (field, value) pairs: a string is one pair with
/// no field, a hash its fields, a list its items by index, a set its members, a
/// sorted set its members by score, a stream its entries by id.
pub struct KeyEntries {
    pub key: KeyName,
    pub key_type: RedisValueType,
    pub entries: Vec<(String, String)>,
}

/// One page of [`scan_entries`].
pub struct EntriesBatch {
    pub keys: Vec<KeyEntries>,
    /// Cumulative number of keys walked up to and including this batch.
    pub scanned: usize,
    /// How many keys the database held when the walk began (`DBSIZE`), or 0 if
    /// that couldn't be told: what `scanned` is measured against.
    pub total: usize,
    pub done: bool,
}

/// Reads at most `limit` entries of each of `keys` in one pipelined round trip. When the server
/// turns it down (a key changed type), each key is read alone, one it refuses left empty;
/// a network failure or timeout is the error.
async fn read_entries(session: &mut Session, keys: Vec<TypedKey>, limit: usize) -> Result<Vec<KeyEntries>, Error> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let heads = match session.entry_heads(&keys, limit).await {
        Ok(heads) => heads,
        Err(e) if e.kind() == ErrorKind::Redis => {
            tracing::debug!(keys = keys.len(), "a batched read was turned down ({e}); reading its keys one by one");
            let mut heads = Vec::with_capacity(keys.len());
            for key in &keys {
                let head = match session.entry_heads(std::slice::from_ref(key), limit).await {
                    Ok(mut head) => head.pop().unwrap_or_default(),
                    Err(e) if e.kind() == ErrorKind::Redis => {
                        tracing::warn!(key = %key.name.to_string_lossy(), "key couldn't be read ({e}); searched as empty");
                        Vec::new()
                    }
                    Err(e) => return Err(e),
                };
                heads.push(head);
            }
            heads
        }
        Err(e) => return Err(e),
    };
    let mut heads = heads.into_iter();
    Ok(keys
        .into_iter()
        .map(|key| KeyEntries { key: key.name, key_type: key.key_type, entries: heads.next().unwrap_or_default() })
        .collect())
}

/// How many keys one read of content covers: a SCAN page is split into reads of
/// this many, so a huge key only holds up its own few neighbours.
const SEARCH_READ_KEYS: usize = 50;

/// How many of those reads run at once. They share the pool's background
/// connection, so the search never competes with what clicks ask.
const SEARCH_READS_IN_FLIGHT: usize = 8;

/// How many SCAN pages the walk may be ahead of the reads: enough that the
/// reads never wait for a SCAN, few enough to not pile up key names.
const SEARCH_PAGES_AHEAD: usize = 4;

/// A spawned task that is cancelled if it is dropped before it ends; awaiting it
/// awaits the task.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl<T> std::future::Future for AbortOnDrop<T> {
    type Output = Result<T, tokio::task::JoinError>;

    fn poll(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Self::Output> {
        std::pin::Pin::new(&mut self.0).poll(cx)
    }
}

/// What the SCAN task hands over: a page of key names, or why the walk failed.
type ScanPage = Result<Vec<KeyName>, Error>;

/// Follows SCAN's cursor on its own task, a few pages ahead of the reads (the
/// channel's room). Ends, closing the channel, with the last page or the error
/// that stopped it.
async fn scan_pages(mut session: Session, pages: tokio::sync::mpsc::Sender<ScanPage>) {
    let mut scan = KeyScan::new(None, 500);
    loop {
        let page = scan.next(&mut session).await.transpose();
        let Some(page) = page else { return };
        let failed = page.is_err();
        // (a closed channel: nobody is reading any more)
        if pages.send(page).await.is_err() || failed || scan.finished() {
            return;
        }
    }
}

/// The server-side prefilter of a search: the word (lowercased), and whether the
/// server has been found to take the script — once it doesn't (no permission to
/// run scripts, a server without them), the plain reads are used from then on.
#[derive(Clone)]
struct ServerFilter {
    needle: std::sync::Arc<str>,
    working: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// What the search script's answer holds, as the keys' entries; the keys whose
/// content the script leaves to the caller (streams) come back empty, with their
/// position, to be read the ordinary way.
pub(super) fn keys_of_script_reply(reply: Vec<ScriptKey>) -> (Vec<KeyEntries>, Vec<usize>) {
    let mut keys = Vec::with_capacity(reply.len());
    let mut left_to_read = Vec::new();
    for (key, kind, status, flat) in reply {
        let key_type = RedisValueType::from(lossy(kind));
        if status == 1 {
            left_to_read.push(keys.len());
            keys.push(KeyEntries { key: KeyName::from(key), key_type, entries: Vec::new() });
        } else {
            keys.push(KeyEntries { key: KeyName::from(key), key_type, entries: pairs(flat).collect() });
        }
    }
    (keys, left_to_read)
}

/// `read_entries` done by the server: one round trip returning only the keys and
/// entries that might match `needle` (lowercased); the caller still checks them
/// exactly.
async fn read_entries_lua(session: &mut Session, names: &[KeyName], needle: &str, depth: usize) -> Result<Vec<KeyEntries>, Error> {
    let reply = session.search_script(names, needle, depth).await?;
    let (mut keys, left_to_read) = keys_of_script_reply(reply);
    if !left_to_read.is_empty() {
        let asked = left_to_read.iter().map(|&i| TypedKey { name: keys[i].key.clone(), key_type: RedisValueType::Stream }).collect();
        for (&i, read) in left_to_read.iter().zip(read_entries(session, asked, depth).await?) {
            keys[i].entries = read.entries;
        }
    }
    Ok(keys)
}

/// Reads what `names` hold: through the search script when there is a server
/// filter that works, otherwise (or if the server turns the script down) with a
/// pipelined `TYPE` and a pipelined read.
async fn read_chunk(
    mut session: Session,
    names: Vec<KeyName>,
    filter: Option<ServerFilter>,
    depth: usize,
) -> Result<Vec<KeyEntries>, Error> {
    if let Some(filter) = &filter
        && filter.working.load(std::sync::atomic::Ordering::Relaxed)
    {
        match read_entries_lua(&mut session, &names, &filter.needle, depth).await {
            Ok(keys) => return Ok(keys),
            // a proxy that hides a cluster answers CROSSSLOT to the script's many keys
            Err(e) if e.is_script_refused() || e.is_cross_slot() => filter.working.store(false, std::sync::atomic::Ordering::Relaxed),
            Err(e) => return Err(e),
        }
    }
    let typed = session.types(names).await?;
    read_entries(&mut session, typed, depth).await
}

/// Walks every key with SCAN, handing each page's keys and entries (at most `depth`
/// per key) to `on_batch` in SCAN order until `keep_going` is false. `server_filter`
/// (lowercased) has a Redis script drop what can't match; `paused` holds off new reads.
pub async fn scan_entries(
    state: &AppState,
    connection_id: &str,
    depth: usize,
    server_filter: Option<&str>,
    keep_going: impl Fn() -> bool,
    mut paused: tokio::sync::watch::Receiver<bool>,
    mut on_batch: impl FnMut(EntriesBatch),
) -> Result<(), Error> {
    let mut session = Session::open_background(state, connection_id).await?;
    let total = session.dbsize().await.unwrap_or(0);
    let filter = server_filter
        .map(|needle| ServerFilter { needle: needle.into(), working: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)) });

    let (sender, mut pages) = tokio::sync::mpsc::channel::<ScanPage>(SEARCH_PAGES_AHEAD);
    let _walk = AbortOnDrop(tokio::spawn(scan_pages(session.sibling(), sender)));

    // the reads under way, each with the number of keys SCAN had walked when it was
    // started; they end in any order but come out in the order they were started
    let mut reads = FuturesOrdered::new();
    let mut scanned: usize = 0;
    let mut pages_done = false;
    loop {
        if !keep_going() {
            return Ok(());
        }
        if pages_done && reads.is_empty() {
            // the last page held no keys: nothing left to read, but the caller
            // is still owed the batch that says it is over
            on_batch(EntriesBatch { keys: Vec::new(), scanned, total, done: true });
            return Ok(());
        }

        let is_paused = *paused.borrow_and_update();
        if is_paused && reads.is_empty() {
            // resumed, or the search is gone (its sender dropped)
            if paused.changed().await.is_err() {
                return Ok(());
            }
            continue;
        }

        let room = !is_paused && !pages_done && reads.len() < SEARCH_READS_IN_FLIGHT;
        tokio::select! {
            biased;
            Some((scanned_then, joined)) = reads.next() => {
                let keys = joined??;
                let done = pages_done && reads.is_empty();
                on_batch(EntriesBatch { keys, scanned: scanned_then, total, done });
                if done {
                    return Ok(());
                }
            }
            page = pages.recv(), if room => match page {
                None => pages_done = true,
                Some(Err(e)) => return Err(e),
                Some(Ok(names)) => {
                    for chunk in names.chunks(SEARCH_READ_KEYS) {
                        // each read reports the keys walked up to its own end, so the
                        // count climbs read by read rather than page by page
                        scanned += chunk.len();
                        let read = AbortOnDrop(tokio::spawn(read_chunk(session.sibling(), chunk.to_vec(), filter.clone(), depth)));
                        reads.push_back(async move { (scanned, read.await) });
                    }
                }
            },
        }
    }
}
