use super::*;

fn token(cluster: &str, seconds: u64) -> String {
    let credentials = Credentials::new("AKIDEXAMPLE", "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY", None, None, "test");
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
    presigned_token(credentials, "eu-west-3", cluster, now).unwrap().expose().to_string()
}

/// The presigned URL inside an EKS token, and its query.
fn url_of(token: &str) -> (url::Url, Vec<(String, String)>) {
    let encoded = token.strip_prefix("k8s-aws-v1.").expect("the EKS token prefix");
    let url = url::Url::parse(&String::from_utf8(URL_SAFE_NO_PAD.decode(encoded).unwrap()).unwrap()).unwrap();
    let query = url.query_pairs().map(|(name, value)| (name.into_owned(), value.into_owned())).collect();
    (url, query)
}

#[test]
fn an_eks_token_is_an_sts_url_presigned_for_the_cluster() {
    // 2024-06-01 12:00:00 UTC
    let (url, query) = url_of(&token("prod", 1_717_243_200));
    assert_eq!(url.host_str(), Some("sts.eu-west-3.amazonaws.com"));
    let get = |name: &str| query.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str());
    assert_eq!((get("Action"), get("Version")), (Some("GetCallerIdentity"), Some("2011-06-15")));
    assert_eq!(get("X-Amz-Algorithm"), Some("AWS4-HMAC-SHA256"));
    assert_eq!(get("X-Amz-Credential"), Some("AKIDEXAMPLE/20240601/eu-west-3/sts/aws4_request"));
    assert_eq!(get("X-Amz-Date"), Some("20240601T120000Z"));
    assert_eq!(get("X-Amz-Expires"), Some("60"));
    let signed = get("X-Amz-SignedHeaders").unwrap_or_default();
    assert!(signed.split(';').any(|h| h == "x-k8s-aws-id"), "the cluster's name is signed: {signed}");
    assert!(get("X-Amz-Signature").is_some_and(|s| s.len() == 64));
}

#[test]
fn the_signature_holds_the_cluster_and_the_time() {
    let signature = |token: String| url_of(&token).1.into_iter().find(|(n, _)| n == "X-Amz-Signature").unwrap().1;
    assert_eq!(signature(token("prod", 1_717_243_200)), signature(token("prod", 1_717_243_200)));
    assert_ne!(signature(token("prod", 1_717_243_200)), signature(token("staging", 1_717_243_200)));
    assert_ne!(signature(token("prod", 1_717_243_200)), signature(token("prod", 1_717_243_201)));
}

#[test]
fn china_regions_have_their_own_sts_domain() {
    assert_eq!(sts_host("cn-north-1"), "sts.cn-north-1.amazonaws.com.cn");
    assert_eq!(sts_host("us-gov-west-1"), "sts.us-gov-west-1.amazonaws.com");
}
