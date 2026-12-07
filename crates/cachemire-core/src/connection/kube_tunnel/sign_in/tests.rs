use super::*;
use serde_json::json;

fn exec(command: &str, args: &[&str], env: &[(&str, &str)]) -> ExecConfig {
    let env: Vec<_> = env.iter().map(|(name, value)| json!({ "name": name, "value": value })).collect();
    serde_json::from_value(json!({ "apiVersion": "client.authentication.k8s.io/v1beta1", "command": command, "args": args, "env": env }))
        .unwrap()
}

fn found(cluster: &str, region: Option<&str>, profile: &str) -> Option<EksExec> {
    Some(EksExec { cluster: cluster.into(), region: region.map(str::to_string), profile: profile.into() })
}

#[test]
fn aws_eks_get_token_gives_its_cluster_region_and_profile() {
    let args = ["--region", "eu-west-3", "eks", "get-token", "--cluster-name", "prod", "--output", "json", "--profile", "dev"];
    assert_eq!(eks_exec(&exec("aws", &args, &[])), found("prod", Some("eu-west-3"), "dev"));
    let joined = ["eks", "get-token", "--cluster-name=prod", "--region=us-east-1", "--profile=ops"];
    assert_eq!(eks_exec(&exec("/usr/local/bin/aws", &joined, &[])), found("prod", Some("us-east-1"), "ops"), "flag=value");
    assert_eq!(eks_exec(&exec("AWS.exe", &joined, &[])), found("prod", Some("us-east-1"), "ops"));
}

#[test]
fn the_profile_and_region_may_come_from_the_command_env() {
    let env = [("AWS_PROFILE", "staging"), ("AWS_DEFAULT_REGION", "ap-south-1")];
    assert_eq!(eks_exec(&exec("aws", &["eks", "get-token", "--cluster-name", "c"], &env)), found("c", Some("ap-south-1"), "staging"));
    let both = [("AWS_PROFILE", "staging"), ("AWS_REGION", "eu-north-1"), ("AWS_DEFAULT_REGION", "ap-south-1")];
    let args = ["eks", "get-token", "--cluster-name", "c", "--profile", "dev"];
    assert_eq!(eks_exec(&exec("aws", &args, &both)), found("c", Some("eu-north-1"), "dev"), "a flag wins over the env");
}

#[test]
fn aws_iam_authenticator_gives_its_cluster_id() {
    let env = [("AWS_PROFILE", "dev")];
    assert_eq!(eks_exec(&exec("aws-iam-authenticator", &["token", "-i", "prod"], &env)), found("prod", None, "dev"));
    assert_eq!(
        eks_exec(&exec("aws-iam-authenticator", &["token", "--cluster-id=prod", "--region", "eu-west-1"], &env)),
        found("prod", Some("eu-west-1"), "dev")
    );
}

#[test]
fn a_command_taking_a_role_of_its_own_or_another_command_is_left_to_run() {
    let env = [("AWS_PROFILE", "dev")];
    let role = ["eks", "get-token", "--cluster-name", "prod", "--role-arn", "arn:aws:iam::1:role/admin"];
    assert_eq!(eks_exec(&exec("aws", &role, &env)), None);
    assert_eq!(eks_exec(&exec("aws", &["eks", "get-token", "--cluster-id", "abc"], &env)), None, "an EKS Anywhere or outpost id");
    assert_eq!(eks_exec(&exec("aws-iam-authenticator", &["token", "-i", "prod", "-r", "arn:aws:iam::1:role/x"], &env)), None);
    assert_eq!(eks_exec(&exec("aws", &["eks", "get-token"], &env)), None, "no cluster named");
    assert_eq!(eks_exec(&exec("aws", &["sts", "get-caller-identity"], &env)), None);
    assert_eq!(eks_exec(&exec("gke-gcloud-auth-plugin", &[], &[])), None);
    assert_eq!(eks_exec(&exec("kubelogin", &["get-token", "--cluster-name", "prod"], &env)), None);
}
