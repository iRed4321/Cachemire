//! The form's choice lists for its Kubernetes cluster: the kubeconfig's contexts, the local AWS
//! profiles, the profile's EKS clusters and the cluster's namespaces, the last two read in the
//! background once the form names a profile, a cluster or a context these lists hold.

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::ConnectionEditor;
use crate::app::App;
use crate::t;
use cachemire_core::connection::{KubeSettings, kube_tunnel};

/// What the cluster and namespace lists are listed (or being listed) for.
#[derive(Default)]
pub struct Listed {
    /// the AWS profile whose EKS clusters are listed
    clusters_of: Option<String>,
    /// the cluster whose namespaces are listed: `eks:<profile>/<cluster>` or `context:<name>`
    namespaces_of: Option<String>,
}

fn strings(items: Vec<String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(items.into_iter().map(SharedString::from).collect::<Vec<_>>()))
}

fn holds(list: &ModelRc<SharedString>, name: &str) -> bool {
    list.iter().any(|item| item.as_str() == name)
}

/// Reads every list again, for a form just opened.
pub(crate) fn fill(app: &App, editor: &ConnectionEditor) {
    tracing::info!(
        kubernetes = editor.get_kube_enabled(),
        eks = editor.get_kube_eks(),
        context = %editor.get_kube_context(),
        aws_profile = %editor.get_kube_aws_profile(),
        eks_cluster = %editor.get_kube_eks_cluster(),
        namespace = %editor.get_kube_namespace(),
        "connection form opened"
    );
    *app.kube_lists.borrow_mut() = Listed::default();
    editor.set_kube_eks_clusters(strings(Vec::new()));
    editor.set_kube_namespaces(strings(Vec::new()));
    fill_contexts(editor);
    fill_aws_profiles(app);
    follow(app, editor);
}

/// Lists the kubeconfig's contexts in the form, and names the current one for the field's placeholder.
pub(super) fn fill_contexts(editor: &ConnectionEditor) {
    let (contexts, current) = kube_tunnel::contexts().unwrap_or_else(|error| {
        tracing::warn!(%error, "couldn't read the kubeconfig's contexts for the form");
        Default::default()
    });
    tracing::info!(contexts = contexts.len(), %current, "read the kubeconfig's contexts for the form");
    tracing::debug!(?contexts, "the kubeconfig's contexts");
    let label = if current.is_empty() { t!("current context").into_owned() } else { t!("current: %{name}", name = current).into_owned() };
    editor.set_kube_contexts(strings(contexts));
    editor.set_kube_current_label(label.into());
}

/// Lists the local AWS profiles in the form, for its EKS cluster's.
pub(super) fn fill_aws_profiles(app: &App) {
    crate::app::spawn(&app.rt, cachemire_core::aws::profiles(), |app, window, profiles| {
        let names: Vec<String> = profiles.unwrap_or_default().into_iter().map(|p| p.name).collect();
        tracing::info!(profiles = names.len(), "read the local AWS profiles for the form");
        tracing::debug!(?names, "the local AWS profiles");
        let editor = window.global::<ConnectionEditor>();
        editor.set_aws_profiles(strings(names));
        follow(app, &editor);
    });
}

/// The AWS profile the form names, `default` when none.
fn profile_of(editor: &ConnectionEditor) -> String {
    let profile = editor.get_kube_aws_profile().trim().to_string();
    if profile.is_empty() { "default".to_string() } else { profile }
}

/// The cluster the form names, with its key in [`Listed`], once the lists hold it.
fn cluster_of(app: &App, editor: &ConnectionEditor) -> Option<(String, KubeSettings)> {
    if editor.get_kube_eks() {
        let profile = profile_of(editor);
        let cluster = editor.get_kube_eks_cluster().trim().to_string();
        let listed = app.kube_lists.borrow().clusters_of.as_deref() == Some(profile.as_str());
        if !listed || !holds(&editor.get_kube_eks_clusters(), &cluster) {
            return None;
        }
        Some((format!("eks:{profile}/{cluster}"), KubeSettings { eks_cluster: cluster, aws_profile: profile, ..Default::default() }))
    } else {
        let context = editor.get_kube_context().trim().to_string();
        if !context.is_empty() && !holds(&editor.get_kube_contexts(), &context) {
            return None;
        }
        Some((format!("context:{context}"), KubeSettings { context, ..Default::default() }))
    }
}

/// Lists the EKS clusters and namespaces of what the form names, keeping a list already read for
/// it, and empties a list whose profile or cluster the form no longer names.
pub(crate) fn follow(app: &App, editor: &ConnectionEditor) {
    if !editor.get_kube_enabled() {
        return;
    }
    let profile = (editor.get_kube_eks() && holds(&editor.get_aws_profiles(), &profile_of(editor))).then(|| profile_of(editor));
    let clusters_of = app.kube_lists.borrow().clusters_of.clone();
    if profile != clusters_of {
        app.kube_lists.borrow_mut().clusters_of = profile.clone();
        editor.set_kube_eks_clusters(strings(Vec::new()));
        match profile {
            Some(profile) => {
                tracing::info!(%profile, "the form names a listed AWS profile: listing its EKS clusters");
                list_clusters(app, profile);
            }
            None => tracing::debug!("the form names no listed AWS profile: no EKS clusters listed"),
        }
    }
    let cluster = cluster_of(app, editor);
    let namespaces_of = app.kube_lists.borrow().namespaces_of.clone();
    if cluster.as_ref().map(|(key, _)| key) != namespaces_of.as_ref() {
        app.kube_lists.borrow_mut().namespaces_of = cluster.as_ref().map(|(key, _)| key.clone());
        editor.set_kube_namespaces(strings(Vec::new()));
        match cluster {
            Some((key, source)) => {
                tracing::info!(cluster = %key, "the form names a listed cluster: listing its namespaces");
                list_namespaces(app, key, source);
            }
            None => tracing::debug!("the form names no listed cluster: no namespaces listed"),
        }
    }
}

fn list_clusters(app: &App, profile: String) {
    let asked = profile.clone();
    let task = async move { cachemire_core::aws::eks::clusters(&asked).await };
    crate::app::spawn(&app.rt, task, move |app, window, result| {
        if app.kube_lists.borrow().clusters_of.as_deref() != Some(profile.as_str()) {
            tracing::debug!(%profile, "EKS clusters listed for a profile the form no longer names: dropped");
            return;
        }
        let editor = window.global::<ConnectionEditor>();
        match result.and_then(|listing| listing) {
            Ok(listing) => {
                let (account, region) = (&listing.account, &listing.region);
                let (clusters, names) = (listing.clusters.len(), &listing.clusters);
                tracing::info!(%profile, %account, %region, clusters, ?names, "listed the EKS clusters for the form");
                editor.set_kube_eks_clusters(strings(listing.clusters));
                follow(app, &editor);
            }
            Err(error) => tracing::warn!(%profile, %error, "couldn't list the EKS clusters for the form"),
        }
    });
}

fn list_namespaces(app: &App, key: String, source: KubeSettings) {
    let task = async move { kube_tunnel::namespaces(&source).await };
    crate::app::spawn(&app.rt, task, move |app, window, result| {
        if app.kube_lists.borrow().namespaces_of.as_deref() != Some(key.as_str()) {
            tracing::debug!(cluster = %key, "namespaces listed for a cluster the form no longer names: dropped");
            return;
        }
        match result.and_then(|names| names.map_err(Into::into)) {
            Ok(names) => {
                tracing::info!(cluster = %key, namespaces = names.len(), "listed the namespaces for the form");
                tracing::debug!(cluster = %key, ?names, "the namespaces");
                window.global::<ConnectionEditor>().set_kube_namespaces(strings(names));
            }
            Err(error) => tracing::warn!(cluster = %key, %error, "couldn't list the namespaces for the form"),
        }
    });
}

/// Logs a name picked in one of the form's dropdowns (`field`: context, profile, cluster, namespace).
pub(crate) fn picked(field: &str, name: &str) {
    tracing::info!(field, name, "picked in the connection form");
}
