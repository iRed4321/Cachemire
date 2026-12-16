use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use redis::aio::ConnectionManager;
use redis::cluster_async::ClusterConnection;
use tokio::sync::OnceCell;
use tokio::task::JoinSet;

use crate::connection::ConnectionItem;
use crate::connection::client::{build_cluster_client, create_cluster_connection, create_connection, target_of, tls_name_of};
use crate::connection::kube_tunnel;
use crate::connection::ssh_tunnel::{self, HostKeys};
use crate::connection::tunnel::Tunnel;
use crate::error::{Error, Timeout};
use crate::session::{Session, cluster_enabled, ping};

/// Physical connections kept per saved connection id: the first for long reads, the
/// others for what clicks ask. Redis serves one connection's commands strictly in
/// order, so a big reply on a shared one would hold up everything queued behind it.
const POOL_SIZE: usize = 3;

/// Opening a pool (its SSH tunnel, then its connections) must finish within this.
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);

/// A pooled connection: a cheap-to-clone handle on one server, or on every node of a
/// cluster, which reopens its sockets when they drop (see `connection::client`).
#[derive(Clone)]
pub enum RedisConnection {
    Server(ServerConnection),
    Cluster(ClusterConnection),
}

impl redis::aio::ConnectionLike for RedisConnection {
    fn req_packed_command<'a>(&'a mut self, cmd: &'a redis::Cmd) -> redis::RedisFuture<'a, redis::Value> {
        match self {
            RedisConnection::Server(server) => Box::pin(async move {
                server.wake().await;
                let mut reply = server.con.req_packed_command(cmd).await;
                if reply.as_ref().is_err_and(redis::RedisError::is_connection_dropped) && reads_only([cmd]) {
                    reply = server.con.req_packed_command(cmd).await;
                }
                server.answered(reply.as_ref().err());
                reply
            }),
            RedisConnection::Cluster(con) => con.req_packed_command(cmd),
        }
    }

    fn req_packed_commands<'a>(
        &'a mut self,
        pipeline: &'a redis::Pipeline,
        offset: usize,
        count: usize,
    ) -> redis::RedisFuture<'a, Vec<redis::Value>> {
        match self {
            RedisConnection::Server(server) => Box::pin(async move {
                server.wake().await;
                let mut reply = server.con.req_packed_commands(pipeline, offset, count).await;
                if reply.as_ref().is_err_and(redis::RedisError::is_connection_dropped) && reads_only(pipeline.cmd_iter()) {
                    reply = server.con.req_packed_commands(pipeline, offset, count).await;
                }
                server.answered(reply.as_ref().err());
                reply
            }),
            RedisConnection::Cluster(con) => con.req_packed_commands(pipeline, offset, count),
        }
    }

    fn get_db(&self) -> i64 {
        match self {
            RedisConnection::Server(server) => server.con.get_db(),
            RedisConnection::Cluster(con) => con.get_db(),
        }
    }
}

/// How long a server connection may go without a reply before it is checked with a PING
/// first: a server's idle timeout, or a sleep, may have closed it.
const IDLE_CHECK: Duration = Duration::from_secs(60);

/// The commands sent again once when their connection dropped: they change nothing.
const READ_COMMANDS: &[&str] = &[
    "DBSIZE",
    "EXISTS",
    "GET",
    "GETRANGE",
    "HEXISTS",
    "HGET",
    "HGETALL",
    "HKEYS",
    "HLEN",
    "HMGET",
    "HPEXPIRETIME",
    "HPTTL",
    "HSCAN",
    "HSTRLEN",
    "HTTL",
    "INFO",
    "LINDEX",
    "LLEN",
    "LRANGE",
    "MEMORY",
    "MGET",
    "OBJECT",
    "PING",
    "PTTL",
    "SCAN",
    "SCARD",
    "SISMEMBER",
    "SMEMBERS",
    "SSCAN",
    "STRLEN",
    "TTL",
    "TYPE",
    "XINFO",
    "XLEN",
    "XRANGE",
    "XREVRANGE",
    "ZCARD",
    "ZRANGE",
    "ZSCAN",
    "ZSCORE",
];

/// Whether every one of `commands` only reads.
fn reads_only<'a>(commands: impl IntoIterator<Item = &'a redis::Cmd>) -> bool {
    commands.into_iter().all(|cmd| {
        matches!(cmd.args_iter().next(), Some(redis::Arg::Simple(name))
            if READ_COMMANDS.iter().any(|read| read.as_bytes().eq_ignore_ascii_case(name)))
    })
}

/// Now on the wall clock, which goes on during a sleep, in ms since the epoch.
fn wall_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// One server's connection, which checks itself after a long silence: the first command
/// would otherwise meet the socket the server closed meanwhile, and fail.
#[derive(Clone)]
pub struct ServerConnection {
    con: ConnectionManager,
    // when it last had an answer, in `wall_ms`
    last_answer: Arc<AtomicU64>,
}

impl ServerConnection {
    fn new(con: ConnectionManager) -> Self {
        Self { con, last_answer: Arc::new(AtomicU64::new(wall_ms())) }
    }

    /// A PING after [`IDLE_CHECK`] of silence: one that finds the socket closed has it reopened
    /// (the next command waits for that), before a write that could not tell whether it ran.
    async fn wake(&mut self) {
        if wall_ms().saturating_sub(self.last_answer.load(Ordering::Relaxed)) >= IDLE_CHECK.as_millis() as u64 {
            let _ = redis::cmd("PING").query_async::<()>(&mut self.con).await;
        }
    }

    /// Notes that the server answered, unless `error` says the connection failed.
    fn answered(&self, error: Option<&redis::RedisError>) {
        if !error.is_some_and(|e| e.is_io_error() || e.is_timeout()) {
            self.last_answer.store(wall_ms(), Ordering::Relaxed);
        }
    }
}

pub struct ConnectionPool {
    connections: Vec<RedisConnection>,
    next: AtomicUsize,
    // the connections are to a cluster's nodes, not to one server
    cluster: bool,
    // the server takes `HSCAN ... NOVALUES` (until it is found not to)
    pub(crate) hscan_novalues: AtomicBool,
    // whether the server runs the script that scans a hash's names without sending values
    pub(crate) hscan_names_script: AtomicBool,
    // the tunnel the connections go through, when there is one: it lives
    // exactly as long as the pool
    _tunnel: Option<Tunnel>,
}

impl ConnectionPool {
    /// The first connection is opened alone so bad credentials or an unreachable host
    /// fail once, quickly; the rest then open in parallel. A cluster gets cluster connections.
    async fn open(connection: &ConnectionItem, host_keys: &HostKeys) -> Result<Self, Error> {
        // the password a Kubernetes Secret holds wins over the saved one
        let mut from_secret = None;
        let tunnel = match (&connection.kubernetes, &connection.ssh) {
            (Some(kube), _) => {
                let (host, port) = target_of(connection)?;
                let opened = kube_tunnel::open(kube, &host, port, tls_name_of(connection)?).await?;
                from_secret = opened.password.map(|password| ConnectionItem { password, ..connection.clone() });
                Some(opened.tunnel)
            }
            (None, Some(ssh)) => {
                let (host, port) = target_of(connection)?;
                let tunnel = ssh_tunnel::open(ssh, &host, port, tls_name_of(connection)?, host_keys).await?;
                tracing::info!(ssh_server = %format_args!("{}:{}", ssh.host, ssh.port), local_port = tunnel.local_port(), "SSH tunnel opened");
                Some(tunnel)
            }
            (None, None) => None,
        };
        let connection = from_secret.as_ref().unwrap_or(connection);
        let via = tunnel.as_ref().map(Tunnel::local_port);

        let mut first = create_connection(connection, via).await?;
        let cluster = cluster_enabled(&mut first).await;
        let connections = if cluster {
            drop(first);
            let client = build_cluster_client(connection, tunnel.as_ref().map(Tunnel::resolver))?;
            let first = create_cluster_connection(&client).await?;
            tracing::info!(name = %connection.name, "connected to a cluster");
            open_rest(RedisConnection::Cluster(first), move || {
                let client = client.clone();
                async move { create_cluster_connection(&client).await.map(RedisConnection::Cluster) }
            })
            .await?
        } else {
            let connection = connection.clone();
            open_rest(RedisConnection::Server(ServerConnection::new(first)), move || {
                let connection = connection.clone();
                async move { create_connection(&connection, via).await.map(|con| RedisConnection::Server(ServerConnection::new(con))) }
            })
            .await?
        };
        Ok(Self {
            connections,
            next: AtomicUsize::new(0),
            cluster,
            hscan_novalues: AtomicBool::new(true),
            hscan_names_script: AtomicBool::new(true),
            _tunnel: tunnel,
        })
    }

    /// Whether the connections are to a cluster's nodes.
    pub(crate) fn is_cluster(&self) -> bool {
        self.cluster
    }

    /// False once its tunnel is down: its connections can't reach the server again.
    fn is_alive(&self) -> bool {
        self._tunnel.as_ref().is_none_or(Tunnel::is_alive)
    }

    /// [`ConnectionPool::open`] within [`OPEN_TIMEOUT`], plus, through Kubernetes, the time a sign-in
    /// in the browser and a temporary relay pod's start may take.
    async fn open_in_time(connection: &ConnectionItem, host_keys: &HostKeys) -> Result<Self, Error> {
        let mut limit = OPEN_TIMEOUT;
        if let Some(kube) = &connection.kubernetes {
            limit += kube_tunnel::SIGN_IN_ALLOWANCE;
            if kube.temporary_relay {
                limit += kube_tunnel::RELAY_START_TIMEOUT;
            }
        }
        tokio::time::timeout(limit, Self::open(connection, host_keys)).await.map_err(|_| Timeout::Connect { seconds: limit.as_secs() })?
    }

    /// The next connection for a short read or write, in turn.
    pub(crate) fn pick(&self) -> RedisConnection {
        let index = 1 + self.next.fetch_add(1, Ordering::Relaxed) % (self.connections.len() - 1);
        self.connections[index].clone()
    }

    /// The connection for long reads (the walk, searches, exports, queries).
    pub(crate) fn background(&self) -> RedisConnection {
        self.connections[0].clone()
    }
}

/// The pool's connections: `first`, then the others `open` makes, all at once.
async fn open_rest<F, O>(first: RedisConnection, open: F) -> Result<Vec<RedisConnection>, Error>
where
    F: Fn() -> O,
    O: Future<Output = Result<RedisConnection, Error>> + Send + 'static,
{
    let mut connections = Vec::with_capacity(POOL_SIZE);
    connections.push(first);
    let mut rest = JoinSet::new();
    for _ in 1..POOL_SIZE {
        rest.spawn(open());
    }
    while let Some(opened) = rest.join_next().await {
        connections.push(opened??);
    }
    Ok(connections)
}

/// Caches a small pool of multiplexed connections per saved connection id,
/// so browsing/searching/querying don't pay for a fresh handshake each
/// click.
pub struct ConnectionCache {
    // one cell per id: callers racing to open the same pool share a single
    // open instead of each building their own
    entries: Mutex<FxHashMap<String, Arc<OnceCell<Arc<ConnectionPool>>>>>,
    // where SSH tunnels look up and remember the host keys they see
    host_keys: HostKeys,
}

impl ConnectionCache {
    pub fn new(host_keys: HostKeys) -> Self {
        Self { entries: Mutex::new(FxHashMap::default()), host_keys }
    }

    pub fn host_keys(&self) -> &HostKeys {
        &self.host_keys
    }

    /// The connection's pool, opened on first use (see `Session::open`), and opened
    /// again once its SSH tunnel is down.
    pub(crate) async fn pool(&self, connection: &ConnectionItem) -> Result<Arc<ConnectionPool>, Error> {
        let cell = {
            let mut entries = self.entries.lock();
            let cell = entries.entry(connection.id.clone()).or_default();
            if cell.get().is_some_and(|pool| !pool.is_alive()) {
                tracing::info!(name = %connection.name, "the SSH tunnel is down; opening it again");
                *cell = Arc::default();
            }
            cell.clone()
        };
        let pool = cell.get_or_try_init(|| async { ConnectionPool::open_in_time(connection, &self.host_keys).await.map(Arc::new) }).await?;
        Ok(pool.clone())
    }

    /// Whether a pool is already open for this connection id, i.e. it was
    /// successfully connected to during this session. Never opens one.
    pub fn is_connected(&self, connection_id: &str) -> bool {
        self.entries.lock().get(connection_id).is_some_and(|cell| cell.initialized())
    }

    /// Whether every click connection of the id's open pool answers a PING within `timeout`
    /// (not the background one, which may be busy with a long read); false when no pool is open.
    pub async fn responds(&self, connection_id: &str, timeout: Duration) -> bool {
        let cell = self.entries.lock().get(connection_id).cloned();
        let Some(connections) = cell.as_ref().and_then(|cell| cell.get()).map(|pool| pool.connections[1..].to_vec()) else {
            return false;
        };
        let mut pings = JoinSet::new();
        for mut con in connections {
            pings.spawn(async move { matches!(tokio::time::timeout(timeout, ping(&mut con)).await, Ok(Ok(()))) });
        }
        while let Some(answered) = pings.join_next().await {
            if !matches!(answered, Ok(true)) {
                return false;
            }
        }
        true
    }

    /// Opens the connection (through its SSH tunnel, if any) and pings it, keeping nothing.
    pub async fn test(&self, connection: &ConnectionItem) -> Result<(), Error> {
        let pool = ConnectionPool::open_in_time(connection, &self.host_keys).await?;
        Session::on(Arc::new(pool)).ping().await
    }

    pub fn invalidate(&self, connection_id: &str) {
        self.entries.lock().remove(connection_id);
    }
}
