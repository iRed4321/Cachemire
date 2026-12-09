//! The title bar's connection list: the saved connections and the cloud account's, filtered by
//! what is typed, a source and a connection profile chip, the pinned ones apart. Also what the
//! title bar says of the connection it shows (its profile, its server).

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::app::App;
use crate::connections::profiles::to_tint;
use crate::error::Localize;
use crate::t;
use crate::{AwsAccount, AwsChip, CloudSettings, ConnectionEditor, ConnectionState, MainWindow, PickerRow, ProfileTint};
use cachemire_core::connection::{ConnectionItem, KubeSettings, ServerKind};
use cachemire_core::settings::PinnedCloud;
use cachemire_core::state::AppState;

/// The source keys: the saved connections, and the cloud account's.
const SAVED: &str = "saved";
const CLOUD: &str = "cloud";

/// The chip of the connections using no connection profile.
const NO_PROFILE_CHIP: &str = "none";

/// The id prefix of an EKS cluster's row: picking it looks through the cluster.
pub(crate) const EKS_ROW: &str = "eks:";

/// The room a line of chips has at zoom 1 (the list's width less its padding).
const CHIP_ROOM: f32 = 502.0;

/// "Valkey 9.0.0" or "Redis", as the hover card names a server.
fn product_version(kind: &ServerKind) -> String {
    if kind.version.is_empty() { kind.product.clone() } else { format!("{} {}", kind.product, kind.version) }
}

/// What the title bar's details say of a server: "Valkey 9.0.0 · cluster of 3 primaries", or
/// only "Valkey 9.0.0" on its own (no mode said means standalone).
fn server_label(kind: &ServerKind) -> String {
    let server = product_version(kind);
    match kind.primaries {
        0 => server,
        1 => t!("%{server} · cluster of 1 primary", server = server).into_owned(),
        n => t!("%{server} · cluster of %{n} primaries", server = server, n = n).into_owned(),
    }
}

/// What a row says of a server's kind: "Cluster", nothing for a server on its own.
fn kind_label(kind: &ServerKind) -> String {
    if kind.primaries > 0 { t!("Cluster").into_owned() } else { String::new() }
}

/// What the title bar shows of connection `id`: its name, address, SSH server, profile and
/// server (as last seen), whatever state it is in.
pub(crate) struct Shown {
    pub name: String,
    pub address: String,
    pub ssh_via: String,
    pub kubernetes: bool,
    pub profile: Option<(String, ProfileTint)>,
    pub server: String,
}

pub(crate) fn shown(state: &AppState, id: &str) -> Shown {
    let (item, kind) = {
        let store = state.connections.lock();
        (store.get(id), store.server_kind(id))
    };
    let Some(item) = item else {
        return Shown {
            name: String::new(),
            address: String::new(),
            ssh_via: String::new(),
            kubernetes: false,
            profile: None,
            server: String::new(),
        };
    };
    let profile = (!item.profile_id.is_empty())
        .then(|| state.settings.lock().connection_profile(&item.profile_id))
        .flatten()
        .map(|p| (p.name, to_tint(p.color)));
    Shown {
        address: item.address(),
        ssh_via: item
            .kubernetes
            .as_ref()
            .map(|kube| {
                let place = kube_place(kube);
                if kube.temporary_relay { t!("%{place} · temporary relay pod", place = place).into_owned() } else { place }
            })
            .or_else(|| item.ssh.as_ref().map(super::connect::ssh_server_label))
            .unwrap_or_default(),
        kubernetes: item.kubernetes.is_some(),
        name: item.name,
        profile,
        server: kind.as_ref().map(server_label).unwrap_or_default(),
    }
}

/// "context/namespace" (or "EKS cluster/namespace") of a Kubernetes connection, a part left out when empty.
pub(crate) fn kube_place(kube: &KubeSettings) -> String {
    let cluster = if kube.eks_cluster.is_empty() { kube.context.as_str() } else { kube.eks_cluster.as_str() };
    match (cluster, kube.namespace.as_str()) {
        ("", "") => t!("current context").into_owned(),
        (context, "") => context.to_string(),
        ("", namespace) => namespace.to_string(),
        (context, namespace) => format!("{context}/{namespace}"),
    }
}

/// The row's tunnel label, "SSH" or "Kubernetes", and where it goes (the SSH host, the
/// Kubernetes place), which the row doesn't show but the filter looks in. Empty without a tunnel.
fn tunnel_label(item: &ConnectionItem) -> (&'static str, String) {
    match (&item.kubernetes, &item.ssh) {
        (Some(kube), _) => ("Kubernetes", kube_place(kube)),
        (None, Some(ssh)) => ("SSH", ssh.host.clone()),
        (None, None) => ("", String::new()),
    }
}

/// What the filter looks in, lowercased: what `row` shows, and `hidden`.
fn search_text(row: &PickerRow, hidden: &str) -> String {
    [&row.name, &row.address, &row.profile_label, &row.kind_label, &row.ssh_label].map(|t| t.as_str()).join("\n").to_lowercase()
        + "\n"
        + &hidden.to_lowercase()
}

/// A connection as a row of the list, with its chip's key, when it was last used and its search text.
fn row_of(app: &App, window: &MainWindow, item: &ConnectionItem, cloud: bool, now: i64) -> (PickerRow, String, Option<i64>, String) {
    let state = &app.state;
    let (kind, used) = {
        let store = state.connections.lock();
        (store.server_kind(&item.id), store.last_connected_at(&item.id))
    };
    let profile = (!item.profile_id.is_empty()).then(|| state.settings.lock().connection_profile(&item.profile_id)).flatten();
    let active = window.connection_id().as_str() == item.id;
    let kept = !active && app.tabs.borrow().parked_connections().contains(&item.id);
    let when = if active {
        t!("in use").into_owned()
    } else if kept {
        t!("open").into_owned()
    } else {
        used.map(|used| crate::redisql::ago(now, used)).unwrap_or_default()
    };
    let read_only = cachemire_core::state::is_read_only(state, Some(&item.id)).unwrap_or(false);
    let (tunnel, place) = tunnel_label(item);
    let mut row = PickerRow {
        id: item.id.as_str().into(),
        name: item.name.as_str().into(),
        address: item.address().into(),
        when: when.into(),
        active,
        kept,
        cloud,
        kind_label: kind.as_ref().map(kind_label).unwrap_or_default().into(),
        cluster: kind.as_ref().is_some_and(|k| k.primaries > 0),
        ssh_label: tunnel.into(),
        read_only,
        ..Default::default()
    };
    let chip = match profile {
        Some(profile) => {
            row.has_tint = true;
            row.tint = to_tint(profile.color);
            row.profile_label = profile.name.into();
            profile.id
        }
        None => NO_PROFILE_CHIP.to_string(),
    };
    let search = search_text(&row, &place);
    (row, chip, used, search)
}

/// A pinned cloud connection whose profile isn't listed, as last seen: it says which AWS
/// profile reaches it, and clicking it signs in with that one (see `cloud::open_pinned`).
fn pinned_cloud_row(app: &App, pin: &PinnedCloud) -> (PickerRow, String) {
    let profile = {
        let settings = app.state.settings.lock();
        let id = settings.cloud_profile_id(&pin.key());
        (!id.is_empty()).then(|| settings.connection_profile(&id)).flatten()
    };
    let mut row = PickerRow {
        id: pin.id.as_str().into(),
        name: pin.name.as_str().into(),
        address: pin.address.as_str().into(),
        when: t!("AWS · %{profile}", profile = pin.profile.as_str()).as_ref().into(),
        cloud: true,
        kind_label: pin.server.as_ref().map(kind_label).unwrap_or_default().into(),
        cluster: pin.server.as_ref().is_some_and(|k| k.primaries > 0),
        read_only: profile.as_ref().is_some_and(|p| p.read_only),
        ..Default::default()
    };
    let chip = match profile {
        Some(profile) => {
            row.has_tint = true;
            row.tint = to_tint(profile.color);
            row.profile_label = profile.name.into();
            profile.id
        }
        None => NO_PROFILE_CHIP.to_string(),
    };
    (row, chip)
}

/// An EKS cluster of the cloud account, as a row that looks through it when picked.
fn cluster_row(cluster: &str, region: &str) -> (PickerRow, String) {
    let row = PickerRow {
        id: format!("{EKS_ROW}{cluster}").into(),
        name: cluster.into(),
        address: region.into(),
        cloud: true,
        browse: true,
        kind_label: t!("EKS cluster").as_ref().into(),
        ssh_label: "Kubernetes".into(),
        ..Default::default()
    };
    let search = search_text(&row, "eks");
    (row, search)
}

/// The connection profile chips: all the connections, each profile some use (in the settings'
/// order), those with none. None when they all fall under one chip.
fn chip_lines(app: &App, keys: &[&str]) -> Vec<Vec<AwsChip>> {
    let count = |key: &str| keys.iter().filter(|k| **k == key).count() as i32;
    let mut chips: Vec<AwsChip> = Vec::new();
    for profile in app.state.settings.lock().connection_profiles() {
        let n = count(&profile.id);
        if n > 0 {
            let tint = to_tint(profile.color);
            chips.push(AwsChip { key: profile.id.into(), label: profile.name.into(), has_tint: true, tint, count: n });
        }
    }
    let none = count(NO_PROFILE_CHIP);
    if none > 0 {
        chips.push(AwsChip { key: NO_PROFILE_CHIP.into(), label: t!("No profile").as_ref().into(), count: none, ..Default::default() });
    }
    if chips.len() < 2 {
        return Vec::new();
    }
    chips.insert(0, AwsChip { label: t!("All").as_ref().into(), count: keys.len() as i32, ..Default::default() });
    crate::cloud::in_lines(chips, CHIP_ROOM)
}

/// Whether `entry`'s search text holds every word of `words` (lowercased).
fn matches(entry: &Entry, words: &[String]) -> bool {
    words.iter().all(|word| entry.search.contains(word.as_str()))
}

/// A connection of the list: its row, its chip's key, when it was last used, whether it is a
/// cloud one, what the filter looks in.
struct Entry {
    row: PickerRow,
    chip: String,
    used: Option<i64>,
    cloud: bool,
    search: String,
}

/// Fills the list with the connections matching `filter`, under the source and chip picked: the
/// pinned ones apart, then the saved ones and the cloud account's, each last used first.
pub(crate) fn list(app: &App, window: &MainWindow, filter: &str) {
    let now = cachemire_core::now_ms();
    let (saved, cloud, region) = {
        let store = app.state.connections.lock();
        (store.list_state().connections, store.cloud_connections().to_vec(), store.cloud_account().1.to_string())
    };
    let clusters = app.cloud.borrow().eks_clusters().to_vec();
    let mut all: Vec<Entry> = Vec::new();
    for (items, is_cloud) in [(&saved, false), (&cloud, true)] {
        for item in items {
            let (row, chip, used, search) = row_of(app, window, item, is_cloud, now);
            all.push(Entry { row, chip, used, cloud: is_cloud, search });
        }
    }
    for cluster in &clusters {
        let (row, search) = cluster_row(cluster, &region);
        all.push(Entry { row, chip: NO_PROFILE_CHIP.to_string(), used: None, cloud: true, search });
    }
    let has_cloud = !cloud.is_empty() || !clusters.is_empty();
    // with the pins by AWS profile, the one whose pins show: the one in use, else the last used
    let mut pins_profile = app.cloud.borrow().profile().to_string();
    // the pinned cloud connections another profile lists, or none listed now
    let (by_profile, away): (bool, Vec<PinnedCloud>) = {
        let settings = app.state.settings.lock();
        let by_profile = settings.pins_by_cloud_profile();
        if pins_profile.is_empty() {
            pins_profile = settings.last_cloud_profile().unwrap_or_default().to_string();
        }
        let pinned = settings.pinned_connections();
        let away = |p: &&PinnedCloud| pinned.contains(&p.id) && !cloud.iter().any(|c| c.id == p.id);
        let shown = |p: &&PinnedCloud| !by_profile || p.profile == pins_profile;
        (by_profile, settings.pinned_cloud().iter().filter(away).filter(shown).cloned().collect())
    };
    for pin in &away {
        let (row, chip) = pinned_cloud_row(app, pin);
        let search = search_text(&row, "");
        all.push(Entry { row, chip, used: None, cloud: true, search });
    }
    let words: Vec<String> = filter.split_whitespace().map(str::to_lowercase).collect();
    let state = window.global::<ConnectionState>();

    // the source and chip picked last, unless they aren't there any more
    let (mut source, mut chip) = {
        let settings = app.state.settings.lock();
        let (source, chip) = settings.connection_filters();
        (source.to_string(), chip.to_string())
    };
    if !has_cloud || ![SAVED, CLOUD].contains(&source.as_str()) {
        source.clear();
    }
    let in_source = |is_cloud: bool, source: &str| source.is_empty() || (source == CLOUD) == is_cloud;
    let chip_keys: Vec<&str> = all.iter().filter(|e| in_source(e.cloud, &source) && matches(e, &words)).map(|e| e.chip.as_str()).collect();
    let lines = chip_lines(app, &chip_keys);
    if !lines.iter().flatten().any(|c| c.key.as_str() == chip) {
        chip.clear();
    }

    let sources: Vec<AwsChip> = if !has_cloud {
        Vec::new()
    } else {
        let count = |key: &str| {
            all.iter().filter(|e| in_source(e.cloud, key) && (chip.is_empty() || e.chip == chip) && matches(e, &words)).count() as i32
        };
        // (the saved ones' label is the list's own, in Slint)
        [("", t!("All").into_owned()), (SAVED, String::new()), (CLOUD, "AWS".to_string())]
            .into_iter()
            .map(|(key, label)| AwsChip { key: key.into(), label: label.into(), count: count(key), ..Default::default() })
            .collect()
    };
    let kept = |e: &&Entry| in_source(e.cloud, &source) && (chip.is_empty() || e.chip == chip) && matches(e, &words);

    let pinned: Vec<String> = app.state.settings.lock().pinned_connections().to_vec();
    let is_pinned = |row: &PickerRow| pinned.iter().any(|id| row.id.as_str() == id);
    let pins: Vec<PickerRow> = pinned
        .iter()
        .filter_map(|id| all.iter().find(|e| e.row.id.as_str() == id))
        .filter(kept)
        .map(|e| PickerRow { pinned: true, ..e.row.clone() })
        .collect();
    let pins_shown = pins.len();
    let (cloud_pins, pins): (Vec<PickerRow>, Vec<PickerRow>) = pins.into_iter().partition(|row| by_profile && row.cloud);
    let mut sections: Vec<(String, Vec<&Entry>)> = Vec::new();
    let cloud_title = t!("AWS · %{profile}", profile = window.global::<AwsAccount>().get_profile().as_str()).to_uppercase();
    for (is_cloud, title) in [(false, t!("Saved connections").to_uppercase()), (true, cloud_title)] {
        let mut rows: Vec<&Entry> = all.iter().filter(|e| e.cloud == is_cloud && !is_pinned(&e.row)).filter(kept).collect();
        // last used first, then by name
        rows.sort_by(|a, b| b.used.cmp(&a.used).then_with(|| a.row.name.to_lowercase().cmp(&b.row.name.to_lowercase())));
        if !rows.is_empty() {
            sections.push((title, rows));
        }
    }
    // a title only tells the sections apart
    let titled = sections.len() > 1;
    let mut sections_above = 0;
    let mut rows: Vec<PickerRow> = Vec::new();
    for (title, entries) in sections {
        for (i, entry) in entries.into_iter().enumerate() {
            let section = if titled && i == 0 { title.clone() } else { String::new() };
            sections_above += i32::from(!section.is_empty());
            rows.push(PickerRow { section: section.into(), sections_above, ..entry.row.clone() });
        }
    }

    let total = all.len();
    let unfiltered = words.is_empty() && source.is_empty() && chip.is_empty();
    let all_count = if total == 1 { t!("1 connection").into_owned() } else { t!("%{n} connections", n = total).into_owned() };
    let widest_filtered = t!("%{shown} of %{total}", shown = total, total = total).into_owned();
    let count = if unfiltered {
        all_count.clone()
    } else {
        t!("%{shown} of %{total}", shown = pins_shown + rows.len(), total = total).into_owned()
    };
    state.set_source(source.as_str().into());
    state.set_chip(chip.as_str().into());
    state.set_sources(ModelRc::new(VecModel::from(sources)));
    let lines: Vec<ModelRc<AwsChip>> = lines.into_iter().map(|line| ModelRc::new(VecModel::from(line))).collect();
    state.set_chip_lines(ModelRc::new(VecModel::from(lines)));
    state.set_has_pinned(!pinned.is_empty());
    state.set_pins(ModelRc::new(VecModel::from(pins)));
    state.set_cloud_pins(ModelRc::new(VecModel::from(cloud_pins)));
    state.set_cloud_pins_title(format!("{} · AWS {pins_profile}", t!("Pinned")).to_uppercase().into());
    state.set_rows(ModelRc::new(VecModel::from(rows)));
    state.set_highlighted(0);
    state.set_count_label(count.into());
    state.set_count_label_unfiltered(all_count.into());
    state.set_count_label_filtered(widest_filtered.into());
}

/// Keeps the source or the chip picked over the list, for the next times it opens.
fn save_filters(app: &App, source: Option<&str>, chip: Option<&str>) {
    let saved = {
        let mut settings = app.state.settings.lock();
        let (old_source, old_chip) = settings.connection_filters();
        let (source, chip) = (source.unwrap_or(old_source).to_string(), chip.unwrap_or(old_chip).to_string());
        settings.set_connection_filters(&source, &chip)
    };
    if let Err(e) = saved {
        tracing::warn!("can't save the connection list's filters: {e}");
        crate::notifications::failed(t!("Saving failed"), e.localized());
    }
}

/// Opens the form on saved connection `item`, its passwords left blank (blank keeps them).
fn open_editor(app: &App, window: &MainWindow, item: &ConnectionItem) {
    let editor = window.global::<ConnectionEditor>();
    let ssh = item.ssh.as_ref();
    editor.set_id(item.id.as_str().into());
    editor.set_name(item.name.as_str().into());
    editor.set_connection_url(item.connection_url.as_str().into());
    editor.set_username(item.username.as_str().into());
    editor.set_password("".into());
    editor.set_ssh_enabled(ssh.is_some());
    editor.set_ssh_host(ssh.map(|s| s.host.as_str()).unwrap_or_default().into());
    editor.set_ssh_port(ssh.map_or(22, |s| s.port).to_string().into());
    editor.set_ssh_username(ssh.map(|s| s.username.as_str()).unwrap_or_default().into());
    editor.set_ssh_password("".into());
    editor.set_ssh_key(ssh.map(|s| s.private_key.as_str()).unwrap_or_default().into());
    editor.set_ssh_passphrase("".into());
    let kube = item.kubernetes.as_ref();
    editor.set_kube_enabled(kube.is_some());
    editor.set_kube_context(kube.map(|k| k.context.as_str()).unwrap_or_default().into());
    editor.set_kube_namespace(kube.map(|k| k.namespace.as_str()).unwrap_or_default().into());
    editor.set_kube_relay_pod(kube.map(|k| k.relay_pod.as_str()).unwrap_or_default().into());
    editor.set_kube_temporary_relay(kube.is_some_and(|k| k.temporary_relay));
    editor.set_kube_relay_image(kube.map(|k| k.relay_image.as_str()).unwrap_or_default().into());
    editor.set_kube_eks(kube.is_some_and(|k| !k.eks_cluster.is_empty()));
    editor.set_kube_eks_cluster(kube.map(|k| k.eks_cluster.as_str()).unwrap_or_default().into());
    editor.set_kube_aws_profile(kube.map(|k| k.aws_profile.as_str()).unwrap_or_default().into());
    editor.set_kube_password_secret(kube.map(|k| k.password_secret.as_str()).unwrap_or_default().into());
    editor.set_kube_password_key(kube.map(|k| k.password_key.as_str()).unwrap_or_default().into());
    super::kube_lists::fill(app, &editor);
    editor.set_profile_enabled(!item.profile_id.is_empty());
    editor.set_profile_id(item.profile_id.as_str().into());
    editor.set_read_only(item.read_only);
    editor.set_error("".into());
    editor.set_test_status("".into());
    editor.set_is_edit(true);
    editor.set_open(true);
}

/// Edits connection `id` ("" for the one the title bar shows): the form for a saved one, the
/// settings of a cloud one, listed now or only pinned.
fn edit(app: &App, window: &MainWindow, id: &str) {
    let id = if id.is_empty() { app.picked.borrow().clone() } else { id.to_string() };
    if id.is_empty() {
        return;
    }
    let (item, cloud) = {
        let store = app.state.connections.lock();
        (store.get(&id), store.cloud_key(&id).is_some())
    };
    let pinned = || app.state.settings.lock().pinned_cloud().iter().any(|p| p.id == id);
    match item {
        None if pinned() => window.global::<CloudSettings>().invoke_open_requested(1, id.into()),
        Some(_) if cloud => window.global::<CloudSettings>().invoke_open_requested(1, id.into()),
        Some(item) => open_editor(app, window, &item),
        None => {}
    }
}

pub(crate) fn init(window: &MainWindow) {
    let state = window.global::<ConnectionState>();
    state.on_list_requested(|filter| crate::app::with(|app, window| list(app, window, &filter)));
    state.on_source_picked(|key| crate::app::with(|app, _| save_filters(app, Some(&key), None)));
    state.on_chip_picked(|key| crate::app::with(|app, _| save_filters(app, None, Some(&key))));
    state.on_pin_toggled(|id| {
        crate::app::with(|app, _| {
            let saved = {
                let mut settings = app.state.settings.lock();
                let pinned = settings.pinned_connections().iter().any(|p| p.as_str() == id.as_str());
                settings.set_connection_pinned(&id, !pinned)
            };
            if let Err(e) = saved {
                tracing::warn!("can't save the pinned connections: {e}");
                crate::notifications::failed(t!("Saving failed"), e.localized());
            }
            crate::cloud::remember_pins(app);
        });
    });
    state.on_pin_moved(|id, place| {
        crate::app::with(|app, _| {
            let saved = app.state.settings.lock().move_pinned_connection(&id, &place);
            if let Err(e) = saved {
                tracing::warn!("can't save the pinned connections: {e}");
                crate::notifications::failed(t!("Saving failed"), e.localized());
            }
        });
    });
    state.on_edit_requested(|id| crate::app::with(|app, window| edit(app, window, &id)));
}
