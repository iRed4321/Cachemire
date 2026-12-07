use super::*;
use serde_json::{Value, json};

fn answered(code: u16, message: &str) -> kube::Error {
    kube::Error::Api(Box::new(serde_json::from_value(json!({ "code": code, "message": message })).unwrap()))
}

fn pod(value: Value) -> Pod {
    serde_json::from_value(value).unwrap()
}

#[test]
fn an_api_server_refusing_the_sign_in_is_told_apart_from_one_refusing_a_request() {
    assert!(
        matches!(KubeError::from_request(answered(401, "Unauthorized")), KubeError::Unauthorized { message } if message == "Unauthorized")
    );
    let forbidden = KubeError::from_request(answered(403, "pods is forbidden"));
    assert_eq!(forbidden.to_string(), "Kubernetes refused: pods is forbidden");
}

#[test]
fn a_refused_eks_sign_in_says_who_and_what_to_ask_for() {
    let refused = |identity: &str, mode| KubeError::EksRefused { cluster: "prod".into(), identity: identity.into(), mode }.to_string();
    assert_eq!(
        refused("arn:aws:sts::1:assumed-role/Dev/me", AuthMode::AccessEntries),
        "the EKS cluster prod doesn't let arn:aws:sts::1:assumed-role/Dev/me in: ask its admins for an access entry"
    );
    assert_eq!(
        refused("", AuthMode::ConfigMap),
        "the EKS cluster prod doesn't let your AWS identity in: ask its admins to map it in the aws-auth ConfigMap"
    );
    assert!(refused("x", AuthMode::Both).ends_with("an access entry or a mapping in the aws-auth ConfigMap"));
}

#[test]
fn a_temporary_relay_pod_meets_the_restricted_pod_security_level() {
    let relay = relay_pod("alpine:3").unwrap();
    let spec = relay.spec.as_ref().unwrap();
    let pod_security = spec.security_context.as_ref().unwrap();
    assert_eq!((pod_security.run_as_non_root, pod_security.run_as_user), (Some(true), Some(65534)));
    assert_eq!(pod_security.seccomp_profile.as_ref().map(|p| p.type_.as_str()), Some("RuntimeDefault"));
    assert_eq!(spec.automount_service_account_token, Some(false), "no token to the cluster");
    let container = &spec.containers[0];
    assert_eq!(container.image.as_deref(), Some("alpine:3"));
    let security = container.security_context.as_ref().unwrap();
    assert_eq!(security.allow_privilege_escalation, Some(false));
    assert_eq!(security.capabilities.as_ref().and_then(|c| c.drop.clone()), Some(vec!["ALL".to_string()]));
    assert!(container.resources.as_ref().and_then(|r| r.limits.as_ref()).is_some_and(|l| l.contains_key("memory")));
    let labels = relay.metadata.labels.unwrap();
    assert_eq!(labels.get("app.kubernetes.io/name").map(String::as_str), Some("cachemire-relay"));
}

#[test]
fn a_starting_pod_waits_runs_or_fails_for_good() {
    assert_eq!(progress(&pod(json!({}))), Progress::Waiting(String::new()));
    assert_eq!(progress(&pod(json!({ "status": { "phase": "Running" } }))), Progress::Running);
    let waiting = |reason: &str, message: &str| {
        progress(&pod(json!({ "status": { "phase": "Pending", "containerStatuses": [{
            "name": "relay", "image": "x", "imageID": "", "ready": false, "restartCount": 0,
            "state": { "waiting": { "reason": reason, "message": message } },
        }] } })))
    };
    assert_eq!(waiting("ContainerCreating", ""), Progress::Waiting("ContainerCreating".into()));
    assert_eq!(waiting("ErrImagePull", "busybox:nope not found"), Progress::Failed("ErrImagePull: busybox:nope not found".into()));
    assert_eq!(waiting("ImagePullBackOff", ""), Progress::Failed("ImagePullBackOff".into()));
    let unscheduled = pod(json!({ "status": { "phase": "Pending", "conditions": [
        { "type": "PodScheduled", "status": "False", "message": "0/1 nodes are available: Insufficient memory." },
    ] } }));
    assert_eq!(progress(&unscheduled), Progress::Waiting("0/1 nodes are available: Insufficient memory.".into()));
    let stopped = pod(json!({ "status": { "phase": "Failed", "reason": "Evicted", "message": "low on memory" } }));
    assert_eq!(progress(&stopped), Progress::Failed("Evicted: low on memory".into()));
    assert_eq!(progress(&pod(json!({ "status": { "phase": "Succeeded" } }))), Progress::Failed("it stopped".into()));
}

#[test]
fn a_pod_is_ready_by_its_condition_and_names_its_ports() {
    let ready = |status: &str| pod(json!({ "status": { "conditions": [{ "type": "Ready", "status": status }] } }));
    assert!(is_ready(&ready("True")));
    assert!(!is_ready(&ready("False")));
    assert!(!is_ready(&pod(json!({}))));
    let server = pod(json!({ "spec": { "containers": [
        { "name": "metrics", "ports": [{ "name": "metrics", "containerPort": 9121 }] },
        { "name": "redis", "ports": [{ "name": "redis", "containerPort": 6379 }] },
    ] } }));
    assert_eq!(container_port(&server, "redis"), Some(6379));
    assert_eq!(container_port(&server, "tcp"), None);
}
