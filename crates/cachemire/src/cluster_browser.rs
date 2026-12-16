//! The "Find Redis" dialog: looks through a Kubernetes cluster (an EKS cluster of the cloud
//! account, or the one the connection form names) for the Services that look like Redis
//! servers (see `kube_tunnel::discover`); picking one fills the connection form in.

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::app::App;
use crate::error::Localize;
use crate::latest::Latest;
use crate::t;
use crate::{ClusterBrowser, ClusterFound, ConnectionEditor, ConnectionForm, MainWindow};
use cachemire_core::connection::KubeSettings;
use cachemire_core::connection::kube_tunnel::{self, Discovery, Found, FoundBy};

/// The cluster the dialog looks through, what it found there, and where a pick goes.
#[derive(Default)]
pub struct Browsing {
    source: KubeSettings,
    // a pick fills the open form in, rather than a new one
    into_form: bool,
    found: Vec<Found>,
    // a ticket per look: another look, or closing, stops it and drops what it finds
    looks: Latest,
}

/// Opens the dialog on EKS cluster `cluster` of the profile listed, to add a connection.
pub(crate) fn open_cloud_cluster(app: &App, window: &MainWindow, cluster: &str) {
    let profile = app.cloud.borrow().profile().to_string();
    let region = app.state.connections.lock().cloud_account().1.to_string();
    let source = KubeSettings { eks_cluster: cluster.to_string(), aws_profile: profile.clone(), ..Default::default() };
    let subtitle = t!("AWS profile %{profile} · %{region}", profile = profile, region = region).into_owned();
    open(app, window, source, false, format!("EKS · {cluster}"), subtitle);
}

/// Opens the dialog on the cluster the connection form names, to fill the form in.
fn open_for_form(app: &App, window: &MainWindow, form: &ConnectionForm) {
    let editor = window.global::<ConnectionEditor>();
    let eks = editor.get_kube_eks();
    let source = KubeSettings {
        context: form.kube_context.trim().to_string(),
        eks_cluster: form.kube_eks_cluster.trim().to_string(),
        aws_profile: form.kube_aws_profile.trim().to_string(),
        namespace: form.kube_namespace.trim().to_string(),
        ..Default::default()
    };
    if eks && source.eks_cluster.is_empty() {
        editor.set_error(t!("Name the EKS cluster first.").as_ref().into());
        return;
    }
    editor.set_error("".into());
    let (title, subtitle) = if eks {
        let profile = if source.aws_profile.is_empty() { "default" } else { source.aws_profile.as_str() };
        (format!("EKS · {}", source.eks_cluster), t!("AWS profile %{profile}", profile = profile).into_owned())
    } else if source.context.is_empty() {
        (t!("the current context").into_owned(), String::new())
    } else {
        (source.context.clone(), String::new())
    };
    open(app, window, source, true, title, subtitle);
}

fn open(app: &App, window: &MainWindow, source: KubeSettings, into_form: bool, title: String, subtitle: String) {
    tracing::info!(
        eks_cluster = %source.eks_cluster,
        aws_profile = %source.aws_profile,
        context = %source.context,
        namespace = %source.namespace,
        into_form,
        "Find Redis opened"
    );
    let namespace = source.namespace.clone();
    {
        let mut browsing = app.browsing.borrow_mut();
        let looks = std::mem::take(&mut browsing.looks);
        *browsing = Browsing { source, into_form, found: Vec::new(), looks };
    }
    let browser = window.global::<ClusterBrowser>();
    browser.set_title(title.into());
    browser.set_subtitle(subtitle.into());
    browser.set_namespace(namespace.as_str().into());
    browser.set_found(ModelRc::new(VecModel::from(Vec::<ClusterFound>::new())));
    browser.set_open(true);
    look(app, window, &namespace);
}

/// Looks through `namespace` ("" for all) of the cluster.
fn look(app: &App, window: &MainWindow, namespace: &str) {
    let (source, ticket) = {
        let browsing = app.browsing.borrow();
        (browsing.source.clone(), browsing.looks.next())
    };
    let browser = window.global::<ClusterBrowser>();
    browser.set_busy(true);
    browser.set_error("".into());
    browser.set_status(t!("Looking through the cluster…").as_ref().into());
    let namespace = namespace.trim().to_string();
    tracing::info!(namespace = %namespace, "looking through the cluster (\"\" for every namespace)");
    let discovered = ticket.clone().run(async move { kube_tunnel::discover(&source, &namespace).await });
    crate::app::spawn(&app.rt, discovered, move |app, window, result| {
        let result = match result {
            Ok(Some(found)) if ticket.is_latest() => found.map_err(Into::into),
            Err(e) if ticket.is_latest() => Err(e),
            _ => return tracing::debug!("a look through the cluster stopped as another began or the dialog closed"),
        };
        let browser = window.global::<ClusterBrowser>();
        browser.set_busy(false);
        match result {
            Ok(discovery) => {
                tracing::info!(
                    found = discovery.found.len(),
                    namespace = %discovery.namespace,
                    all_refused = discovery.all_refused,
                    pods_partial = discovery.pods_partial,
                    "looked through the cluster"
                );
                for found in &discovery.found {
                    tracing::info!(
                        namespace = %found.namespace,
                        service = %found.service,
                        port = found.port,
                        by = ?found.by,
                        selector = found.selector,
                        sentinel = found.sentinel,
                        password = ?found.password,
                        relay_allowed = ?found.relay_allowed,
                        "found a Service"
                    );
                }
                browser.set_status(status(&discovery).into());
                let rows: Vec<ClusterFound> = discovery.found.iter().map(row).collect();
                browser.set_found(ModelRc::new(VecModel::from(rows)));
                app.browsing.borrow_mut().found = discovery.found;
            }
            Err(error) => {
                tracing::warn!(%error, "looking through the cluster failed");
                browser.set_status("".into());
                browser.set_error(error.localized().into());
                browser.set_found(ModelRc::new(VecModel::from(Vec::<ClusterFound>::new())));
                app.browsing.borrow_mut().found.clear();
            }
        }
    });
}

/// What the dialog says of a look: how many were found where, and what may be missing.
fn status(discovery: &Discovery) -> String {
    let place = if discovery.namespace.is_empty() { t!("every namespace").into_owned() } else { discovery.namespace.clone() };
    let mut said = match discovery.found.len() {
        0 => t!("Nothing in %{place} looks like a Redis server: enter its address with “Other address…”.", place = place),
        1 => t!("1 Service found in %{place}.", place = place),
        n => t!("%{n} Services found in %{place}.", n = n, place = place),
    }
    .into_owned();
    if discovery.all_refused {
        said += " ";
        said += &t!("Listing every namespace was refused: only %{namespace} was looked in.", namespace = discovery.namespace);
    }
    if discovery.pods_partial {
        said += " ";
        said += &t!("The pods couldn't all be read: a Service may be missing.");
    }
    said
}

fn row(found: &Found) -> ClusterFound {
    let reason = match &found.by {
        FoundBy::Port => t!("port %{port}", port = found.port),
        FoundBy::PortName(name) => t!("port named %{name}", name = name),
        FoundBy::Image(image) => t!("runs %{image}", image = image),
        FoundBy::External(host) => t!("stands for %{host}", host = host),
        FoundBy::Name => t!("by its name"),
    };
    let way = if found.selector { t!("port-forward") } else { t!("temporary relay pod") };
    let password = found.password.as_ref().map(|(secret, key)| t!("password in the Secret %{secret}", secret = format!("{secret}/{key}")));
    let note = if found.sentinel {
        t!("Sentinel only: not supported").into_owned()
    } else if found.relay_allowed == Some(false) {
        t!("needs a relay pod, which you may not start in this namespace").into_owned()
    } else {
        String::new()
    };
    ClusterFound {
        service: found.service.as_str().into(),
        namespace: found.namespace.as_str().into(),
        port: found.port.to_string().into(),
        reason: reason.as_ref().into(),
        way: way.as_ref().into(),
        password: password.map(|p| p.into_owned()).unwrap_or_default().into(),
        pickable: !found.sentinel,
        note: note.into(),
    }
}

/// Opens a new connection form, reached through the cluster looked through.
fn start_new_form(app: &App, window: &MainWindow) {
    let source = app.browsing.borrow().source.clone();
    let editor = window.global::<ConnectionEditor>();
    editor.invoke_start_new();
    editor.set_kube_enabled(true);
    editor.set_kube_eks(!source.eks_cluster.is_empty());
    editor.set_kube_eks_cluster(source.eks_cluster.as_str().into());
    editor.set_kube_aws_profile(source.aws_profile.as_str().into());
    editor.set_kube_context(source.context.as_str().into());
    crate::connections::fill_kube_lists(app, &editor);
}

/// Fills the form in with Service `index` of what was found.
fn pick(app: &App, window: &MainWindow, index: usize) {
    let (found, into_form) = {
        let browsing = app.browsing.borrow();
        (browsing.found.get(index).cloned(), browsing.into_form)
    };
    let Some(found) = found else { return };
    tracing::info!(
        namespace = %found.namespace,
        service = %found.service,
        port = found.port,
        selector = found.selector,
        password = ?found.password,
        into_form,
        "picked a Service in Find Redis"
    );
    if !into_form {
        start_new_form(app, window);
    }
    let editor = window.global::<ConnectionEditor>();
    if editor.get_name().is_empty() {
        editor.set_name(found.service.as_str().into());
    }
    editor.set_connection_url(format!("redis://{}.{}:{}", found.service, found.namespace, found.port).into());
    editor.set_kube_namespace(found.namespace.as_str().into());
    // pods behind it: a port-forward; else a relay pod connects, one started unless one is named
    if found.selector {
        editor.set_kube_temporary_relay(false);
    } else if editor.get_kube_relay_pod().is_empty() {
        editor.set_kube_temporary_relay(true);
    }
    if let Some((secret, key)) = &found.password {
        editor.set_kube_password_secret(secret.as_str().into());
        editor.set_kube_password_key(key.as_str().into());
    }
    close(app, window);
}

fn close(app: &App, window: &MainWindow) {
    app.browsing.borrow().looks.stop();
    window.global::<ClusterBrowser>().set_open(false);
}

pub fn init(window: &MainWindow) {
    let browser = window.global::<ClusterBrowser>();
    browser.on_look_requested(|namespace| crate::app::with(|app, window| look(app, window, &namespace)));
    browser.on_picked(|index| crate::app::with(|app, window| pick(app, window, usize::try_from(index).unwrap_or(usize::MAX))));
    browser.on_other_requested(|| {
        crate::app::with(|app, window| {
            tracing::info!("\"Other address…\" in Find Redis");
            if !app.browsing.borrow().into_form {
                start_new_form(app, window);
                let namespace = window.global::<ClusterBrowser>().get_namespace();
                window.global::<ConnectionEditor>().set_kube_namespace(namespace.trim().into());
            }
            close(app, window);
        })
    });
    browser.on_closed(|| crate::app::with(|app, window| close(app, window)));
    window.global::<ConnectionEditor>().on_find_requested(|form| crate::app::with(|app, window| open_for_form(app, window, &form)));
}
