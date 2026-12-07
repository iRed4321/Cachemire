//! A saved connection to a Redis server and how one is reached: its settings, the
//! store that keeps them, the client and pool, and the SSH tunnel in between.

use crate::error::{Error, Invalid, NotFound};
use crate::secret::Secret;
use crate::secret_vault::staged;
use crate::state::{AppState, resolve_connection};
use std::sync::Arc;
use std::time::Duration;

pub mod client;
pub mod kube_tunnel;
pub mod pool;
pub mod ssh_tunnel;
pub mod store;
pub mod tls;
pub mod tunnel;
pub mod url;

/// How to reach the Redis server through an SSH server, when a connection
/// uses a tunnel: log in with a password, a private key, or both (the key is
/// tried first).
#[derive(Debug, Clone)]
pub struct SshSettings {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Secret,
    /// path of a private key file (`~` stands for the home directory)
    pub private_key: String,
    pub passphrase: Secret,
}

/// How to reach the Redis server from inside a Kubernetes cluster, signed in with the
/// user's kubeconfig or an AWS profile (EKS). Empty fields take the kubeconfig's current context
/// and its namespace; a relay pod connects for us when the server isn't a pod there.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KubeSettings {
    pub context: String,
    /// an EKS cluster signed in to with AWS profile `aws_profile` ("" for `default`) instead of
    /// a kubeconfig context; "" for none
    pub eks_cluster: String,
    pub aws_profile: String,
    pub namespace: String,
    pub relay_pod: String,
    /// a relay pod is started for the connection and deleted after it (then `relay_pod` is unused),
    /// running `relay_image` ("" for [`kube_tunnel::DEFAULT_RELAY_IMAGE`])
    pub temporary_relay: bool,
    pub relay_image: String,
    /// the Secret of the namespace ("" for none) whose key `password_key` holds the Redis
    /// password, read on each connection
    pub password_secret: String,
    pub password_key: String,
}

/// What a server turned out to be the last time it was connected to (or what its cloud
/// listing says): shown before it is connected to again.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerKind {
    /// "Redis" or "Valkey"
    pub product: String,
    /// as the server gives it ("" when not known)
    #[serde(default)]
    pub version: String,
    /// how many primaries the cluster has: 0 for a server on its own
    #[serde(default)]
    pub primaries: u32,
}

/// Identifies a cloud endpoint across runs: the account and region it lives in
/// and its name (the replication group or cluster id). None of it is a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudKey {
    pub account: String,
    pub region: String,
    pub name: String,
}

impl CloudKey {
    /// How the endpoint is filed in the settings.
    pub fn endpoint_id(&self) -> String {
        format!("{}/{}/{}", self.account, self.region, self.name)
    }
}

#[derive(Debug, Clone)]
pub struct ConnectionItem {
    pub id: String,
    pub name: String,
    /// where the server is, which database, and TLS (`rediss://`): see `endpoint`
    pub connection_url: String,
    /// used for whatever the connection URL doesn't say itself
    pub username: String,
    pub password: Secret,
    /// `Some` when the connection goes through an SSH tunnel
    pub ssh: Option<SshSettings>,
    /// `Some` when the server is reached inside a Kubernetes cluster (then `ssh` is unused)
    pub kubernetes: Option<KubeSettings>,
    /// the connection profile (see Settings) it belongs to; "" for none
    pub profile_id: String,
    /// the connection's own read-only setting; its profile may make it read-only too
    pub read_only: bool,
}

/// Everything needed to reach a Redis server, as a connection's URL and its own
/// username/password fields say together.
#[derive(Debug, Clone, PartialEq)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    pub db: i64,
    pub tls: bool,
    pub username: Option<String>,
    pub password: Option<Secret>,
}

impl ConnectionItem {
    /// The server the URL names; the URL's own user/password win over the
    /// connection's fields, which fill in what it leaves out.
    pub fn endpoint(&self) -> Result<Endpoint, Error> {
        let non_empty = |value: String| if value.is_empty() { None } else { Some(value) };
        let parts = url::parse(&self.connection_url)?;
        if parts.host.is_empty() {
            return Err(Invalid::UnreadableUrl.into());
        }
        Ok(Endpoint {
            host: parts.host,
            port: parts.port.filter(|p| *p > 0).unwrap_or(6379),
            db: parts.db.unwrap_or(0),
            tls: parts.tls,
            username: non_empty(parts.username).or_else(|| non_empty(self.username.trim().to_string())),
            password: Some(parts.password).filter(|p| !p.is_empty()).or_else(|| Some(self.password.clone()).filter(|p| !p.is_empty())),
        })
    }

    /// `host:port` of the server, or the URL as typed when it can't be read.
    pub fn address(&self) -> String {
        let bracketed = |host: String| if host.contains(':') { format!("[{host}]") } else { host };
        self.endpoint().map_or_else(|_| self.connection_url.clone(), |e| format!("{}:{}", bracketed(e.host), e.port))
    }
}

#[derive(Debug, Clone)]
pub struct ConnectionsState {
    pub active_connection_id: String,
    pub connections: Vec<ConnectionItem>,
}

/// Input payload for add/update. All fields optional so the same type can
/// represent a partial update payload; a field left `None` keeps its current
/// value (the way a blank password box means "keep the stored one").
#[derive(Debug, Clone, Default)]
pub struct ConnectionPayloadInput {
    pub name: Option<String>,
    pub connection_url: Option<String>,
    pub username: Option<String>,
    pub password: Option<Secret>,
    pub ssh_enabled: Option<bool>,
    pub ssh_host: Option<String>,
    pub ssh_port: Option<u16>,
    pub ssh_username: Option<String>,
    pub ssh_password: Option<Secret>,
    pub ssh_private_key: Option<String>,
    pub ssh_passphrase: Option<Secret>,
    pub kube_enabled: Option<bool>,
    pub kube_context: Option<String>,
    pub kube_namespace: Option<String>,
    pub kube_relay_pod: Option<String>,
    pub kube_temporary_relay: Option<bool>,
    pub kube_relay_image: Option<String>,
    pub kube_eks_cluster: Option<String>,
    pub kube_aws_profile: Option<String>,
    pub kube_password_secret: Option<String>,
    pub kube_password_key: Option<String>,
    /// the connection profile to use; `Some("")` for none
    pub profile_id: Option<String>,
    pub read_only: Option<bool>,
}

/// Confirms `connection_id` is reachable, rebuilding its pool if stale, without
/// making it active (see `AppState::connect_attempt`). The error's kind says
/// what failed (the SSH tunnel, the login, the network…).
pub async fn connect_connection(state: &Arc<AppState>, connection_id: &str) -> Result<ConnectionItem, Error> {
    // the saved passwords are only fetched from the system keyring now, off
    // the async workers and outside the store's lock: it can wait on the user
    let unlocking = (state.clone(), connection_id.to_string());
    tokio::task::spawn_blocking(move || staged(&unlocking.0.connections, |store| store.unlock_secrets(&unlocking.1))).await??;

    // what else comes from the keyring: a cloud connection's tunnel secrets, and the active
    // SSH profile's password for a tunnel without a username of its own
    let (cloud_key, uses_profile) = {
        let store = state.connections.lock();
        let connection = store.get(connection_id).ok_or(NotFound::Connection)?;
        (store.cloud_key(connection_id), connection.ssh.is_some_and(|ssh| ssh.username.is_empty()))
    };

    if let Some(key) = cloud_key {
        let state = state.clone();
        tokio::task::spawn_blocking(move || staged(&state.settings, |settings| settings.unlock_cloud(&key))).await??;
    }

    if uses_profile {
        let state = state.clone();
        tokio::task::spawn_blocking(move || staged(&state.settings, |settings| settings.unlock_active_ssh_profile())).await??;
    }

    let connection = resolve_connection(state, Some(connection_id))?;

    // A pool already open may have gone silently stale (sleep, a dropped
    // NAT mapping): sockets that look open but never reply. A short PING of
    // each of its connections checks, and the pool is rebuilt if one is stale.
    let reused = state.redis_connections.is_connected(connection_id);
    if reused && !state.redis_connections.responds(connection_id, Duration::from_secs(3)).await {
        tracing::info!(name = %connection.name, "the open connections stopped answering; reopening them");
        state.redis_connections.invalidate(connection_id);
    }
    state.redis_connections.pool(&connection).await?;

    Ok(connection)
}

/// Checks that `connection` (as a form describes it, not saved) can be reached: through its
/// SSH tunnel if it has one, then a PING. A tunnel with no username logs in with the active SSH profile.
pub async fn test_connection(state: &Arc<AppState>, mut connection: ConnectionItem) -> Result<(), Error> {
    if connection.ssh.as_ref().is_some_and(|ssh| ssh.username.is_empty()) {
        let profile_state = state.clone();
        tokio::task::spawn_blocking(move || staged(&profile_state.settings, |settings| settings.unlock_active_ssh_profile())).await??;
    }
    if let Some(ssh) = connection.ssh.as_mut() {
        state.settings.lock().fill_ssh(ssh)?;
    }
    state.redis_connections.test(&connection).await
}

#[cfg(test)]
mod tests;
