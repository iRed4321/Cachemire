use super::*;
use serde_json::{Value, json};

fn service(name: &str, spec: Value) -> Service {
    serde_json::from_value(json!({ "metadata": { "name": name, "namespace": "cache" }, "spec": spec })).unwrap()
}

fn pod(labels: Value, image: &str, env: Value) -> Pod {
    serde_json::from_value(json!({
        "metadata": { "name": "p", "namespace": "cache", "labels": labels },
        "spec": { "containers": [{ "name": "c", "image": image, "env": env }] },
    }))
    .unwrap()
}

/// What [`judge`] makes of `service` with `pods` in its namespace.
fn judged(service: &Service, pods: &[Pod]) -> Option<Found> {
    let pods_of = FxHashMap::from_iter([("cache".to_string(), pods.iter().collect())]);
    judge(service, &pods_of)
}

fn by(service: &Service, pods: &[Pod]) -> Option<(u16, FoundBy)> {
    judged(service, pods).map(|found| (found.port, found.by))
}

#[test]
fn a_service_on_redis_port_is_found_by_its_port_whatever_its_name() {
    let found = judged(&service("cache", json!({ "ports": [{ "port": 6380 }], "selector": { "app": "x" } })), &[]).unwrap();
    assert_eq!((found.port, found.by, found.selector, found.sentinel), (6380, FoundBy::Port, true, false));
    assert_eq!(by(&service("web", json!({ "ports": [{ "port": 80 }] })), &[]), None, "nothing says it is a Redis");
}

#[test]
fn a_port_named_for_redis_is_found_by_its_name_but_not_a_metrics_one() {
    let named = service("store", json!({ "ports": [{ "name": "metrics", "port": 9121 }, { "name": "tcp-redis", "port": 7000 }] }));
    assert_eq!(by(&named, &[]), Some((7000, FoundBy::PortName("tcp-redis".into()))));
    let exporter = service("stats", json!({ "ports": [{ "name": "redis-exporter", "port": 7001 }] }));
    assert_eq!(by(&exporter, &[]), None);
}

#[test]
fn the_image_of_the_pods_behind_finds_a_server_but_not_its_tools() {
    let svc = service("db", json!({ "ports": [{ "name": "http", "port": 8080 }, { "port": 7000 }], "selector": { "app": "db" } }));
    let valkey = pod(json!({ "app": "db", "tier": "x" }), "registry.example.com:5000/bitnami/valkey:8.0@sha256:abc", json!([]));
    assert_eq!(by(&svc, &[valkey]), Some((7000, FoundBy::Image("valkey".into()))), "past the http port");
    let exporter = pod(json!({ "app": "db" }), "oliver006/redis_exporter:v1", json!([]));
    assert_eq!(by(&svc, &[exporter]), None);
    let elsewhere = pod(json!({ "app": "other" }), "redis:7", json!([]));
    assert_eq!(by(&svc, &[elsewhere]), None, "a pod the selector doesn't pick");
}

#[test]
fn an_external_name_for_elasticache_or_a_service_named_for_redis_is_found() {
    let external = service(
        "sessions",
        json!({ "type": "ExternalName", "externalName": "main.abc.euw1.cache.amazonaws.com", "ports": [{ "port": 6390 }] }),
    );
    let found = judged(&external, &[]).unwrap();
    assert_eq!((found.port, found.by, found.selector), (6390, FoundBy::External("main.abc.euw1.cache.amazonaws.com".into()), false));
    let bare = service("cache", json!({ "type": "ExternalName", "externalName": "my-redis.internal" }));
    assert_eq!(by(&bare, &[]), Some((6379, FoundBy::External("my-redis.internal".into()))), "no port: Redis's");
    assert_eq!(by(&service("keydb-main", json!({ "ports": [{ "port": 7777 }] })), &[]), Some((7777, FoundBy::Name)));
}

#[test]
fn a_service_offering_only_sentinel_is_found_as_one() {
    let found = judged(&service("redis-sentinel", json!({ "ports": [{ "name": "tcp-sentinel", "port": 26379 }] })), &[]).unwrap();
    assert_eq!((found.port, found.sentinel), (26379, true));
    let both = judged(&service("redis", json!({ "ports": [{ "port": 26379 }, { "port": 6379 }] })), &[]).unwrap();
    assert_eq!((both.port, both.sentinel), (6379, false), "its server port first");
}

#[test]
fn the_password_comes_from_a_secret_one_naming_the_server_first() {
    let secret = |name: &str, key: &str| json!({ "valueFrom": { "secretKeyRef": { "name": name, "key": key } } });
    let mut admin = secret("app", "admin");
    admin["name"] = json!("ADMIN_PASSWORD");
    let mut redis = secret("redis", "redis-password");
    redis["name"] = json!("REDIS_PASSWORD");
    let plain = json!({ "name": "VALKEY_PASSWORD", "value": "inline" });
    let mut user = secret("app", "user");
    user["name"] = json!("REDIS_USER");
    let svc = service("redis", json!({ "ports": [{ "port": 6379 }], "selector": { "app": "redis" } }));
    let behind = pod(json!({ "app": "redis" }), "redis:7", json!([admin, plain, user, redis]));
    assert_eq!(judged(&svc, &[behind]).unwrap().password, Some(("redis".into(), "redis-password".into())));
    let only_admin = pod(json!({ "app": "redis" }), "redis:7", json!([admin]));
    assert_eq!(judged(&svc, &[only_admin]).unwrap().password, Some(("app".into(), "admin".into())), "else any password");
    assert_eq!(judged(&svc, &[]).unwrap().password, None);
}

#[test]
fn an_image_name_loses_its_registry_tag_and_digest() {
    assert_eq!(server_image("docker.io/library/redis:7.2-alpine").as_deref(), Some("redis"));
    assert_eq!(server_image("ghcr.io/dragonflydb/dragonfly@sha256:0123").as_deref(), Some("dragonfly"));
    assert_eq!(server_image("Redis").as_deref(), Some("redis"));
    assert_eq!(server_image("bitnami/redis-sentinel:7"), None);
    assert_eq!(server_image("nginx:1"), None);
}
