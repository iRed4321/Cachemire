//! EKS: the clusters a profile sees, what one is (its API server, its certificate, how it lets
//! people in), and the token its API server takes, made like `aws eks get-token` does: no
//! AWS CLI, no kubeconfig.

use std::time::{Duration, SystemTime};

use aws_config::SdkConfig;
use aws_credential_types::Credentials;
use aws_credential_types::provider::ProvideCredentials;
use aws_sdk_eks::types::AuthenticationMode;
use aws_sigv4::http_request::{SignableBody, SignableRequest, SignatureLocation, SigningSettings, sign};
use aws_sigv4::sign::v4;
use aws_smithy_runtime_api::client::identity::Identity;
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use parking_lot::Mutex;

use super::{AwsError, Profile, describe, describe_chain, profiles, sign_in, sign_in_page};
use crate::error::Error;
use crate::secret::Secret;

/// Credentials ending sooner than this are renewed before a token is made with them.
const CREDENTIALS_MARGIN: Duration = Duration::from_secs(5 * 60);

/// The EKS clusters of a profile's account, in its region.
pub struct ClusterListing {
    pub account: String,
    pub region: String,
    pub clusters: Vec<String>,
}

/// The names of the EKS clusters `profile` sees in its region, sorted.
pub async fn clusters(profile_name: &str) -> Result<ClusterListing, Error> {
    let signer = Signer::new(profile_name, None).await?;
    let config = signer.config();
    let account = aws_sdk_sts::Client::new(&config)
        .get_caller_identity()
        .send()
        .await
        .map_err(describe)?
        .account()
        .map(str::to_string)
        .ok_or(AwsError::NoCredentials)?;
    let client = aws_sdk_eks::Client::new(&config);
    let mut clusters = Vec::new();
    let mut next: Option<String> = None;
    loop {
        let page = client.list_clusters().set_next_token(next.take()).send().await.map_err(describe)?;
        clusters.extend(page.clusters().iter().cloned());
        next = page.next_token().map(str::to_string);
        if next.is_none() {
            break;
        }
    }
    clusters.sort();
    Ok(ClusterListing { account, region: signer.region.clone(), clusters })
}

/// Who an EKS cluster lets in: those its access entries name, those its `aws-auth`
/// ConfigMap maps, or both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    AccessEntries,
    ConfigMap,
    Both,
}

/// What it takes to reach an EKS cluster's API server.
#[derive(Debug, Clone)]
pub struct ClusterAccess {
    pub endpoint: String,
    /// the certificate authority its API server's certificate comes from, as PEM
    pub certificate: Vec<u8>,
    /// its API server can be reached from outside its VPC, from `public_cidrs` only
    pub public: bool,
    pub public_cidrs: Vec<String>,
    pub auth_mode: AuthMode,
}

/// Signs in with an AWS profile and makes the tokens of an EKS cluster's API server with its
/// credentials, signing in again once they near their end.
pub struct Signer {
    profile: Profile,
    region: String,
    config: Mutex<SdkConfig>,
}

impl Signer {
    /// Signs in with profile `profile_name` ("" for `default`), in `region` or else the profile's.
    pub async fn new(profile_name: &str, region: Option<&str>) -> Result<Self, Error> {
        let name = if profile_name.trim().is_empty() { "default" } else { profile_name.trim() };
        let profile = profiles().await.into_iter().find(|p| p.name == name).ok_or_else(|| AwsError::ProfileNotFound(name.to_string()))?;
        let config = sign_in(&profile, &sign_in_page()).await?;
        let region = match region.filter(|r| !r.is_empty()) {
            Some(region) => region.to_string(),
            None => config.region().map(|r| r.to_string()).ok_or_else(|| AwsError::NoRegion(name.to_string()))?,
        };
        Ok(Self { profile, region, config: Mutex::new(config) })
    }

    /// The profile it signs in with.
    pub fn profile(&self) -> &str {
        &self.profile.name
    }

    fn config(&self) -> SdkConfig {
        let config = self.config.lock().clone();
        let region = aws_config::Region::new(self.region.clone());
        config.into_builder().region(region).build()
    }

    /// What EKS says of cluster `name`.
    pub async fn describe(&self, name: &str) -> Result<ClusterAccess, Error> {
        let found = aws_sdk_eks::Client::new(&self.config()).describe_cluster().name(name).send().await.map_err(describe)?;
        let cluster = found.cluster().ok_or(AwsError::Incomplete)?;
        let endpoint = cluster.endpoint().filter(|e| !e.is_empty()).ok_or(AwsError::Incomplete)?.to_string();
        let data = cluster.certificate_authority().and_then(|c| c.data()).ok_or(AwsError::Incomplete)?;
        let certificate = STANDARD.decode(data.trim()).map_err(|_| AwsError::Incomplete)?;
        let vpc = cluster.resources_vpc_config();
        let auth_mode = match cluster.access_config().and_then(|a| a.authentication_mode()) {
            Some(AuthenticationMode::Api) => AuthMode::AccessEntries,
            Some(AuthenticationMode::ApiAndConfigMap) => AuthMode::Both,
            _ => AuthMode::ConfigMap,
        };
        Ok(ClusterAccess {
            endpoint,
            certificate,
            public: vpc.is_none_or(|v| v.endpoint_public_access()),
            public_cidrs: vpc.map(|v| v.public_access_cidrs().to_vec()).unwrap_or_default(),
            auth_mode,
        })
    }

    /// The IAM identity it signs in as (its ARN), "" when STS doesn't say.
    pub async fn identity(&self) -> String {
        match aws_sdk_sts::Client::new(&self.config()).get_caller_identity().send().await {
            Ok(found) => found.arn().unwrap_or_default().to_string(),
            Err(error) => {
                tracing::debug!(error = %describe_chain(&error), "couldn't ask STS who we are");
                String::new()
            }
        }
    }

    /// Credentials that last a while yet: the SDK's own (it renews them), else those of a
    /// new sign-in (the SSO role's end).
    async fn credentials(&self) -> Result<Credentials, Error> {
        let fresh = |c: &Credentials| c.expiry().is_none_or(|end| end > SystemTime::now() + CREDENTIALS_MARGIN);
        let provider = self.config.lock().credentials_provider();
        if let Some(provider) = provider
            && let Ok(credentials) = provider.provide_credentials().await
            && fresh(&credentials)
        {
            return Ok(credentials);
        }
        let config = sign_in(&self.profile, &sign_in_page()).await?;
        let provider = config.credentials_provider().ok_or(AwsError::NoCredentials)?;
        let credentials = provider
            .provide_credentials()
            .await
            .map_err(|e| AwsError::NoUsableCredentials { profile: self.profile.name.clone(), reason: Some(describe_chain(&e)) })?;
        *self.config.lock() = config;
        Ok(credentials)
    }

    /// A token for cluster `name`'s API server, good for about 15 minutes.
    pub async fn token(&self, name: &str) -> Result<Secret, Error> {
        let credentials = self.credentials().await?;
        Ok(presigned_token(credentials, &self.region, name, SystemTime::now())?)
    }
}

/// The STS host of `region`.
fn sts_host(region: &str) -> String {
    let suffix = if region.starts_with("cn-") { "amazonaws.com.cn" } else { "amazonaws.com" };
    format!("sts.{region}.{suffix}")
}

/// An EKS token: `k8s-aws-v1.` then, in base64url, an STS `GetCallerIdentity` URL presigned
/// at `now` with header `x-k8s-aws-id: cluster`, which the API server calls to know who we are.
pub(crate) fn presigned_token(credentials: Credentials, region: &str, cluster: &str, now: SystemTime) -> Result<Secret, AwsError> {
    let failed = |e: &dyn std::fmt::Display| AwsError::Token(e.to_string());
    let base = format!("https://{}/?Action=GetCallerIdentity&Version=2011-06-15", sts_host(region));
    let identity = Identity::from(credentials);
    let mut settings = SigningSettings::default();
    settings.signature_location = SignatureLocation::QueryParams;
    settings.expires_in = Some(Duration::from_secs(60));
    let params = v4::SigningParams::builder()
        .identity(&identity)
        .region(region)
        .name("sts")
        .time(now)
        .settings(settings)
        .build()
        .map_err(|e| failed(&e))?
        .into();
    let request = SignableRequest::new("GET", base.as_str(), [("x-k8s-aws-id", cluster)].into_iter(), SignableBody::Bytes(&[]))
        .map_err(|e| failed(&e))?;
    let (instructions, _) = sign(request, &params).map_err(|e| failed(&e))?.into_parts();
    let mut url = url::Url::parse(&base).map_err(|e| failed(&e))?;
    url.query_pairs_mut().extend_pairs(instructions.params().iter().map(|(name, value)| (*name, value.as_ref())));
    Ok(Secret::from(format!("k8s-aws-v1.{}", URL_SAFE_NO_PAD.encode(url.as_str()))))
}

#[cfg(test)]
mod tests;
