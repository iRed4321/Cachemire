//! Signing in to a Kubernetes cluster: with a kubeconfig context, or with an AWS profile for an
//! EKS cluster. A context whose sign-in command is `aws eks get-token` (or
//! `aws-iam-authenticator token`) gets its token from the app too, so no AWS CLI is needed.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use http::{HeaderValue, Request, header::AUTHORIZATION};
use kube::client::{Body, ClientBuilder};
use kube::config::{ExecConfig, KubeConfigOptions, Kubeconfig};
use kube::{Client, Config};
use parking_lot::{Mutex, RwLock};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use tokio::task::JoinHandle;
use tower::util::MapRequestLayer;

use super::KubeError;
use crate::aws::eks::{AuthMode, ClusterAccess, Signer};
use crate::aws::{self, AwsError};
use crate::connection::KubeSettings;

/// How often an EKS token is made again (each lasts 15 minutes), and again after a failure.
const TOKEN_EVERY: Duration = Duration::from_secs(10 * 60);
const TOKEN_RETRY: Duration = Duration::from_secs(30);

/// How often the renewal looks at the token's age on the wall clock, which goes on during a sleep.
const TOKEN_CHECK: Duration = Duration::from_secs(15);

/// A client signed in to the cluster, the namespace to use, and, for an EKS cluster, what
/// keeps its token fresh (it must live as long as the client is used).
pub(crate) struct SignedIn {
    pub client: Client,
    pub namespace: String,
    pub eks: Option<Arc<EksAuth>>,
}

impl SignedIn {
    /// `error` with what EKS says of the cluster when that explains it.
    pub async fn explain(&self, error: KubeError) -> KubeError {
        match &self.eks {
            Some(eks) => eks.explain(error).await,
            None => error,
        }
    }
}

/// Signs in to the cluster `kube` names: its EKS cluster with its AWS profile, else its
/// kubeconfig context ("" for the current one).
pub(crate) async fn sign_in(kube: &KubeSettings) -> Result<SignedIn, KubeError> {
    let non_empty = |value: &str| Some(value.trim().to_string()).filter(|v| !v.is_empty());
    let (config, eks) = match non_empty(&kube.eks_cluster) {
        Some(cluster) => eks_config(&kube.aws_profile, &cluster).await?,
        None => kubeconfig_config(non_empty(&kube.context)).await?,
    };
    let namespace = non_empty(&kube.namespace).unwrap_or_else(|| config.default_namespace.clone());
    let client = match &eks {
        Some(eks) => ClientBuilder::try_from(config).map_err(KubeError::from_request)?.with_layer(&eks.layer()).build(),
        None => Client::try_from(config).map_err(KubeError::from_request)?,
    };
    Ok(SignedIn { client, namespace, eks })
}

fn aws_failed(error: crate::error::Error) -> KubeError {
    KubeError::Aws(Box::new(error))
}

/// The config of EKS cluster `cluster`, as EKS describes it, signed in with `profile`.
async fn eks_config(profile: &str, cluster: &str) -> Result<(Config, Option<Arc<EksAuth>>), KubeError> {
    let signer = Signer::new(profile, None).await.map_err(aws_failed)?;
    let access = signer.describe(cluster).await.map_err(aws_failed)?;
    let url = access.endpoint.parse().map_err(|_| aws_failed(AwsError::Incomplete.into()))?;
    let mut config = Config::new(url);
    let certificates: Vec<Vec<u8>> =
        CertificateDer::pem_slice_iter(&access.certificate).filter_map(Result::ok).map(|c| c.as_ref().to_vec()).collect();
    if certificates.is_empty() {
        return Err(aws_failed(AwsError::Incomplete.into()));
    }
    config.root_cert = Some(certificates);
    let auth = EksAuth::start(signer, cluster.to_string(), Some(access)).await?;
    Ok((config, Some(auth)))
}

/// The config of kubeconfig context `context` (the current one for none), its EKS token made
/// by the app when its sign-in command is one that makes it (and the profile it names is known).
async fn kubeconfig_config(context: Option<String>) -> Result<(Config, Option<Arc<EksAuth>>), KubeError> {
    let mut kubeconfig = Kubeconfig::read().map_err(KubeError::Config)?;
    let options = KubeConfigOptions { context: context.clone(), ..Default::default() };
    let name = context.or_else(|| kubeconfig.current_context.clone()).unwrap_or_default();
    let user = kubeconfig.contexts.iter().find(|c| c.name == name).and_then(|c| c.context.as_ref()?.user.clone());
    let info = user.and_then(|user| kubeconfig.auth_infos.iter_mut().find(|a| a.name == user)).and_then(|a| a.auth_info.as_mut());
    let mut eks = None;
    if let Some(info) = info
        && let Some(found) = info.exec.as_ref().and_then(eks_exec)
    {
        match Signer::new(&found.profile, found.region.as_deref()).await {
            Ok(signer) => {
                tracing::info!(context = %name, cluster = %found.cluster, profile = %found.profile, "the EKS token is made by Cachemire");
                eks = Some(EksAuth::start(signer, found.cluster, None).await?);
                info.exec = None;
            }
            Err(error) => tracing::info!(context = %name, %error, "the kubeconfig's sign-in command makes the EKS token"),
        }
    }
    let config = Config::from_custom_kubeconfig(kubeconfig, &options).await.map_err(KubeError::Config)?;
    Ok((config, eks))
}

/// What an `aws eks get-token` or `aws-iam-authenticator token` sign-in command asks for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct EksExec {
    pub cluster: String,
    pub region: Option<String>,
    pub profile: String,
}

/// The EKS cluster, region and AWS profile of a sign-in command that makes an EKS token for
/// them; none for another command, or one taking a role of its own (`--role-arn`).
pub(crate) fn eks_exec(exec: &ExecConfig) -> Option<EksExec> {
    let command = Path::new(exec.command.as_deref()?).file_stem()?.to_str()?.to_lowercase();
    let args = exec.args.clone().unwrap_or_default();
    let value = |flags: &[&str]| {
        args.iter().enumerate().find_map(|(i, arg)| {
            flags.iter().find_map(|flag| match arg.strip_prefix(flag) {
                Some("") => args.get(i + 1).cloned(),
                Some(rest) => rest.strip_prefix('=').map(str::to_string),
                None => None,
            })
        })
    };
    let (cluster, region, profile) = match command.as_str() {
        "aws" if args.windows(2).any(|w| w[0] == "eks" && w[1] == "get-token") => {
            if value(&["--role-arn", "--cluster-id"]).is_some() {
                return None;
            }
            (value(&["--cluster-name"])?, value(&["--region"]), value(&["--profile"]))
        }
        "aws-iam-authenticator" if args.iter().any(|a| a == "token") => {
            if value(&["-r", "--role"]).is_some() {
                return None;
            }
            (value(&["-i", "--cluster-id"])?, value(&["--region"]), None)
        }
        _ => return None,
    };
    let env =
        |name: &str| exec.env.iter().flatten().find(|e| e.get("name").is_some_and(|n| n == name)).and_then(|e| e.get("value").cloned());
    Some(EksExec {
        cluster,
        region: region.or_else(|| env("AWS_REGION")).or_else(|| env("AWS_DEFAULT_REGION")),
        profile: profile.or_else(|| env("AWS_PROFILE")).or_else(|| std::env::var("AWS_PROFILE").ok()).unwrap_or_else(|| "default".into()),
    })
}

/// The token of an EKS cluster's requests, made again every [`TOKEN_EVERY`] while this lives.
pub(crate) struct EksAuth {
    signer: Arc<Signer>,
    cluster: String,
    header: Arc<RwLock<HeaderValue>>,
    // when the token in `header` was made, on the wall clock
    made: Arc<Mutex<SystemTime>>,
    // what EKS said of the cluster, asked for when an error needs it
    access: Mutex<Option<ClusterAccess>>,
    refresh: Option<JoinHandle<()>>,
}

fn bearer(token: &crate::secret::Secret) -> Result<HeaderValue, KubeError> {
    let mut value =
        HeaderValue::from_str(&format!("Bearer {}", token.expose())).map_err(|e| aws_failed(AwsError::Token(e.to_string()).into()))?;
    value.set_sensitive(true);
    Ok(value)
}

impl EksAuth {
    async fn start(signer: Signer, cluster: String, access: Option<ClusterAccess>) -> Result<Arc<Self>, KubeError> {
        let signer = Arc::new(signer);
        let token = signer.token(&cluster).await.map_err(aws_failed)?;
        let header = Arc::new(RwLock::new(bearer(&token)?));
        let made = Arc::new(Mutex::new(SystemTime::now()));
        let token = Token { signer: signer.clone(), cluster: cluster.clone(), header: header.clone(), made: made.clone() };
        let refresh = tokio::spawn(renew(token));
        Ok(Arc::new(Self { signer, cluster, header, made, access: Mutex::new(access), refresh: Some(refresh) }))
    }

    /// Makes the token again first if it is due, as after the computer slept; a failure is left to the request.
    pub(crate) async fn fresh(&self) {
        let token =
            Token { signer: self.signer.clone(), cluster: self.cluster.clone(), header: self.header.clone(), made: self.made.clone() };
        if token.due(TOKEN_EVERY)
            && let Err(error) = token.remake().await
        {
            tracing::warn!(cluster = %self.cluster, %error, "couldn't renew the EKS token");
        }
    }

    /// The layer giving each request the current token.
    fn layer(&self) -> MapRequestLayer<impl Fn(Request<Body>) -> Request<Body> + Clone + Send + Sync + 'static> {
        let header = self.header.clone();
        MapRequestLayer::new(move |mut request: Request<Body>| {
            request.headers_mut().insert(AUTHORIZATION, header.read().clone());
            request
        })
    }

    /// What EKS says of the cluster, asked once.
    async fn access(&self) -> Option<ClusterAccess> {
        if let Some(access) = self.access.lock().clone() {
            return Some(access);
        }
        match self.signer.describe(&self.cluster).await {
            Ok(access) => {
                *self.access.lock() = Some(access.clone());
                Some(access)
            }
            Err(error) => {
                tracing::debug!(%error, cluster = %self.cluster, "couldn't describe the EKS cluster");
                None
            }
        }
    }

    /// A refused sign-in as who the cluster doesn't know and how it lets people in; an API
    /// server not answering as one EKS keeps inside its VPC or behind address ranges.
    async fn explain(&self, error: KubeError) -> KubeError {
        match error {
            KubeError::Unauthorized { .. } => {
                let identity = self.signer.identity().await;
                let mode = self.access().await.map_or(AuthMode::Both, |a| a.auth_mode);
                KubeError::EksRefused { cluster: self.cluster.clone(), identity, mode }
            }
            KubeError::Request(source) if matches!(source, kube::Error::HyperError(_) | kube::Error::Service(_)) => {
                let cluster = self.cluster.clone();
                match self.access().await {
                    Some(access) if !access.public => KubeError::EksPrivate { cluster, source },
                    Some(access) if !access.public_cidrs.is_empty() && !access.public_cidrs.iter().any(|c| c == "0.0.0.0/0") => {
                        KubeError::EksRestricted { cluster, ranges: access.public_cidrs.join(", "), source }
                    }
                    _ => KubeError::Request(source),
                }
            }
            other => other,
        }
    }
}

impl Drop for EksAuth {
    fn drop(&mut self) {
        if let Some(refresh) = self.refresh.take() {
            refresh.abort();
        }
    }
}

/// What makes an EKS cluster's token again, and where it puts it.
struct Token {
    signer: Arc<Signer>,
    cluster: String,
    header: Arc<RwLock<HeaderValue>>,
    made: Arc<Mutex<SystemTime>>,
}

impl Token {
    /// Whether the token is at least `age` old on the wall clock.
    fn due(&self, age: Duration) -> bool {
        self.made.lock().elapsed().is_ok_and(|elapsed| elapsed >= age)
    }

    async fn remake(&self) -> Result<(), KubeError> {
        let value = self.signer.token(&self.cluster).await.map_err(aws_failed).and_then(|token| bearer(&token))?;
        *self.header.write() = value;
        *self.made.lock() = SystemTime::now();
        tracing::debug!(cluster = %self.cluster, "EKS token renewed");
        Ok(())
    }
}

/// Makes the token again once it is [`TOKEN_EVERY`] old on the wall clock, looking every
/// [`TOKEN_CHECK`]; a failure is retried after [`TOKEN_RETRY`] (requests keep the last token).
async fn renew(token: Token) {
    let mut age = TOKEN_EVERY;
    loop {
        tokio::time::sleep(TOKEN_CHECK).await;
        if !token.due(age) {
            continue;
        }
        age = match token.remake().await {
            Ok(()) => TOKEN_EVERY,
            Err(error) => {
                tracing::warn!(cluster = %token.cluster, %error, "couldn't renew the EKS token");
                // tried again TOKEN_RETRY from now: `made` stays the old token's
                token.made.lock().elapsed().unwrap_or_default() + TOKEN_RETRY
            }
        };
    }
}

/// How long opening a Kubernetes tunnel may also wait for: a sign-in in the browser.
pub const SIGN_IN_ALLOWANCE: Duration = aws::SIGN_IN_TIMEOUT;

#[cfg(test)]
mod tests;
