//! Finding the Redis and Valkey servers of a cluster: the Services that look like one, by their
//! port, its name, the image of the pods behind them or their own name. Only suggestions: what
//! a Service really is can't be known without connecting.

use std::collections::BTreeMap;

use k8s_openapi::api::authorization::v1::{ResourceAttributes, SelfSubjectAccessReview, SelfSubjectAccessReviewSpec};
use k8s_openapi::api::core::v1::{Namespace, Pod, Service, ServicePort};
use kube::api::{Api, ListParams, PostParams};
use kube::{Client, Resource};
use rustc_hash::{FxHashMap, FxHashSet};

use super::KubeError;
use super::sign_in::sign_in;
use crate::connection::KubeSettings;

/// Items asked for per page, and the most pods looked at.
const PAGE: u32 = 500;
const MOST_PODS: usize = 5000;
/// The most namespaces asked whether a relay pod may be started there.
const MOST_REVIEWS: usize = 20;

/// The ports Redis and Valkey listen on, and Sentinel's.
const SERVER_PORTS: [u16; 2] = [6379, 6380];
const SENTINEL_PORT: u16 = 26379;

/// Why a Service looks like a Redis server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FoundBy {
    /// its port is Redis's (6379, 6380)
    Port,
    /// its port's name says so (`tcp-redis`)
    PortName(String),
    /// the pods behind it run this image
    Image(String),
    /// it stands for this outside name (an ExternalName Service)
    External(String),
    /// its own name says so
    Name,
}

/// A Service that looks like a Redis or Valkey server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub namespace: String,
    pub service: String,
    pub port: u16,
    pub by: FoundBy,
    /// pods are behind it (a selector), which a port-forward reaches; else a relay pod connects
    pub selector: bool,
    /// it only offers Sentinel's port, which Cachemire doesn't speak
    pub sentinel: bool,
    /// the Secret and key the pods behind it take their password from
    pub password: Option<(String, String)>,
    /// whether a relay pod may be started in its namespace (None: not asked)
    pub relay_allowed: Option<bool>,
}

/// What looking through a cluster found, and where it looked.
#[derive(Debug, Clone, Default)]
pub struct Discovery {
    pub found: Vec<Found>,
    /// the only namespace looked in, "" when all were
    pub namespace: String,
    /// listing every namespace was asked for and refused
    pub all_refused: bool,
    /// the pods couldn't be listed (refused), or only the first [`MOST_PODS`] were
    pub pods_partial: bool,
}

/// Looks through namespace `namespace` (all of them for "", then `kube`'s own when that's
/// refused) of the cluster `kube` signs in to for the Services that look like Redis servers.
pub async fn discover(kube: &KubeSettings, namespace: &str) -> Result<Discovery, KubeError> {
    let signed = sign_in(kube).await?;
    let result = look(&signed.client, namespace.trim(), &signed.namespace).await;
    match result {
        Ok(found) => Ok(found),
        Err(error) => Err(signed.explain(error).await),
    }
}

/// The names of the namespaces of the cluster `kube` signs in to, sorted.
pub async fn namespaces(kube: &KubeSettings) -> Result<Vec<String>, KubeError> {
    let signed = sign_in(kube).await?;
    let api: Api<Namespace> = Api::all(signed.client.clone());
    match api.list(&ListParams::default()).await {
        Ok(list) => {
            let mut names: Vec<String> = list.items.into_iter().filter_map(|n| n.metadata.name).collect();
            names.sort();
            Ok(names)
        }
        Err(error) => Err(signed.explain(KubeError::from_request(error)).await),
    }
}

async fn look(client: &Client, namespace: &str, own: &str) -> Result<Discovery, KubeError> {
    let mut discovery = Discovery { namespace: namespace.to_string(), ..Default::default() };
    let services = match list::<Service>(client, namespace, usize::MAX).await {
        Ok((services, _)) => services,
        Err(KubeError::Refused { .. }) if namespace.is_empty() => {
            discovery.all_refused = true;
            discovery.namespace = own.to_string();
            list::<Service>(client, own, usize::MAX).await?.0
        }
        Err(error) => return Err(error),
    };
    let pods = match list::<Pod>(client, &discovery.namespace, MOST_PODS).await {
        Ok((pods, complete)) => {
            discovery.pods_partial = !complete;
            pods
        }
        Err(KubeError::Refused { .. }) => {
            discovery.pods_partial = true;
            Vec::new()
        }
        Err(error) => return Err(error),
    };
    let mut pods_of: FxHashMap<String, Vec<&Pod>> = FxHashMap::default();
    for pod in &pods {
        pods_of.entry(pod.metadata.namespace.clone().unwrap_or_default()).or_default().push(pod);
    }

    discovery.found = services.iter().filter_map(|service| judge(service, &pods_of)).collect();
    discovery.found.sort_by(|a, b| (&a.namespace, &a.service).cmp(&(&b.namespace, &b.service)));

    let mut asked: FxHashMap<String, Option<bool>> = FxHashMap::default();
    let needing: FxHashSet<String> = discovery.found.iter().filter(|f| !f.selector).map(|f| f.namespace.clone()).collect();
    for namespace in needing.into_iter().take(MOST_REVIEWS) {
        let allowed = may_relay(client, &namespace).await;
        asked.insert(namespace, allowed);
    }
    for found in discovery.found.iter_mut().filter(|f| !f.selector) {
        found.relay_allowed = asked.get(&found.namespace).copied().flatten();
    }
    Ok(discovery)
}

/// The `K`s of `namespace` (all for ""), at most about `most`, and whether that's all of them.
async fn list<K>(client: &Client, namespace: &str, most: usize) -> Result<(Vec<K>, bool), KubeError>
where
    K: Resource<Scope = k8s_openapi::NamespaceResourceScope> + Clone + serde::de::DeserializeOwned + std::fmt::Debug,
    K::DynamicType: Default,
{
    let api: Api<K> = if namespace.is_empty() { Api::all(client.clone()) } else { Api::namespaced(client.clone(), namespace) };
    let mut items = Vec::new();
    let mut token: Option<String> = None;
    loop {
        let mut params = ListParams::default().limit(PAGE);
        if let Some(token) = &token {
            params = params.continue_token(token);
        }
        let page = api.list(&params).await.map_err(KubeError::from_request)?;
        items.extend(page.items);
        token = page.metadata.continue_.filter(|t| !t.is_empty());
        match token {
            None => return Ok((items, true)),
            Some(_) if items.len() >= most => return Ok((items, false)),
            Some(_) => {}
        }
    }
}

/// Whether `name` names a Redis-like server.
fn sounds_like_redis(name: &str) -> bool {
    let name = name.to_lowercase();
    ["redis", "valkey", "keydb", "dragonfly"].iter().any(|word| name.contains(word))
}

/// The image's name (no registry, no tag) when it is a Redis-like server's, not a tool's
/// (an exporter, an operator, a web UI).
fn server_image(image: &str) -> Option<String> {
    let name = image.rsplit('/').next().unwrap_or(image);
    let name = name.split(['@', ':']).next().unwrap_or(name).to_lowercase();
    let tool = ["exporter", "operator", "commander", "insight", "sentinel", "proxy", "metrics"];
    (sounds_like_redis(&name) && !tool.iter().any(|t| name.contains(t))).then_some(name)
}

/// A port that serves something else (metrics, a web page).
fn is_other_port(port: &ServicePort) -> bool {
    let name = port.name.as_deref().unwrap_or_default().to_lowercase();
    port.port == 9121 || ["metric", "exporter", "http", "prometheus"].iter().any(|word| name.contains(word))
}

fn is_sentinel_port(port: &ServicePort) -> bool {
    port.port == i32::from(SENTINEL_PORT) || port.name.as_deref().is_some_and(|n| n.to_lowercase().contains("sentinel"))
}

/// Whether `pod` carries every label of `selector`.
fn selected(pod: &Pod, selector: &BTreeMap<String, String>) -> bool {
    let labels = pod.metadata.labels.as_ref();
    selector.iter().all(|(key, value)| labels.and_then(|l| l.get(key)) == Some(value))
}

/// `service` as a Redis server, when it looks like one.
fn judge(service: &Service, pods_of: &FxHashMap<String, Vec<&Pod>>) -> Option<Found> {
    let namespace = service.metadata.namespace.clone().unwrap_or_default();
    let name = service.metadata.name.clone()?;
    let spec = service.spec.as_ref()?;
    let ports: &[ServicePort] = spec.ports.as_deref().unwrap_or_default();
    let selector = spec.selector.as_ref().filter(|s| !s.is_empty());
    let behind: Vec<&Pod> = match selector {
        Some(selector) => pods_of.get(&namespace).into_iter().flatten().filter(|pod| selected(pod, selector)).copied().collect(),
        None => Vec::new(),
    };
    let containers = || behind.iter().flat_map(|pod| pod.spec.iter().flat_map(|spec| spec.containers.iter()));
    let image = containers().find_map(|c| c.image.as_deref().and_then(server_image));
    let port_of = |p: &ServicePort| u16::try_from(p.port).ok();
    let server_port = ports.iter().filter(|p| !is_sentinel_port(p) && !is_other_port(p));

    let external = (spec.type_.as_deref() == Some("ExternalName")).then(|| spec.external_name.clone().unwrap_or_default());
    let found: Option<(u16, FoundBy)> = if let Some(port) = ports.iter().find(|p| port_of(p).is_some_and(|n| SERVER_PORTS.contains(&n))) {
        port_of(port).map(|n| (n, FoundBy::Port))
    } else if let Some(port) = server_port.clone().find(|p| p.name.as_deref().is_some_and(sounds_like_redis)) {
        port_of(port).map(|n| (n, FoundBy::PortName(port.name.clone().unwrap_or_default())))
    } else if let Some(external) = external.filter(|host| sounds_like_redis(host) || host.contains(".cache.amazonaws.com")) {
        Some((ports.first().and_then(port_of).unwrap_or(SERVER_PORTS[0]), FoundBy::External(external)))
    } else if let Some(image) = image {
        server_port.clone().next().and_then(port_of).map(|n| (n, FoundBy::Image(image)))
    } else if sounds_like_redis(&name) {
        server_port.clone().next().and_then(port_of).map(|n| (n, FoundBy::Name))
    } else {
        None
    };
    let (port, by, sentinel) = match found {
        Some((port, by)) => (port, by, false),
        None => {
            let sentinel = ports.iter().find(|p| is_sentinel_port(p))?;
            (port_of(sentinel)?, FoundBy::Port, true)
        }
    };

    // a password env var from a Secret, one naming the server first
    let mut password: Option<(bool, (String, String))> = None;
    for env in containers().flat_map(|c| c.env.iter().flatten()) {
        let upper = env.name.to_uppercase();
        let Some(secret) = env.value_from.as_ref().and_then(|v| v.secret_key_ref.as_ref()) else { continue };
        if !upper.contains("PASSWORD") || secret.name.is_empty() {
            continue;
        }
        let named = sounds_like_redis(&upper);
        if password.as_ref().is_none_or(|(was_named, _)| named && !was_named) {
            password = Some((named, (secret.name.clone(), secret.key.clone())));
        }
    }
    Some(Found {
        namespace,
        service: name,
        port,
        by,
        selector: selector.is_some(),
        sentinel,
        password: password.map(|(_, secret)| secret),
        relay_allowed: None,
    })
}

/// Whether the user may start a relay pod in `namespace` and run commands in it (None when
/// the cluster doesn't answer).
async fn may_relay(client: &Client, namespace: &str) -> Option<bool> {
    let reviews: Api<SelfSubjectAccessReview> = Api::all(client.clone());
    let mut allowed = true;
    for subresource in [None, Some("exec")] {
        let review = SelfSubjectAccessReview {
            spec: SelfSubjectAccessReviewSpec {
                resource_attributes: Some(ResourceAttributes {
                    namespace: Some(namespace.to_string()),
                    verb: Some("create".to_string()),
                    resource: Some("pods".to_string()),
                    subresource: subresource.map(str::to_string),
                    ..Default::default()
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        match reviews.create(&PostParams::default(), &review).await {
            Ok(answer) => allowed &= answer.status.is_some_and(|s| s.allowed),
            Err(error) => {
                tracing::debug!(%namespace, %error, "couldn't ask whether a relay pod may be started");
                return None;
            }
        }
    }
    Some(allowed)
}

#[cfg(test)]
mod tests;
