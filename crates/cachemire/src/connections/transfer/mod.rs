//! The import / export window for connections: a JSON file (`exportedAtUtc`, `includesPasswords`, `count`,
//! `connections`, each with its `readOnly` flag and maybe `ssh`, `kubernetes` and `profile` objects).
//! Importing never activates, overwrites or merges with a saved one.

use rustc_hash::FxHashSet;
use std::path::Path;
use std::rc::Rc;

use crate::t;
use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::app::App;
use crate::error::{Error, Localize};
use crate::{ConnectionTransfer, MainWindow, TransferRow};
use cachemire_core::connection::{ConnectionPayloadInput, KubeSettings};
use cachemire_core::connection::store::build_connection_string;
use cachemire_core::secret::Secret;
use cachemire_core::secret_vault::{SecretsPolicy, staged};
use cachemire_core::settings::{ProfileColor, SettingsStore};
use cachemire_core::state::AppState;
use cachemire_core::{now_ms, persist};

/// The SSH tunnel of an imported connection: `privateKey` is the path of the key file.
struct SshDraft {
    host: String,
    port: u16,
    username: String,
    private_key: String,
    password: Option<Secret>,
    passphrase: Option<Secret>,
}

/// The connection profile of an imported connection, matched by name on import (made if missing).
#[derive(Clone, Debug, PartialEq)]
struct ProfileDraft {
    name: String,
    color: ProfileColor,
    read_only: bool,
    light_tint: bool,
}

/// One connection of an import file.
struct Draft {
    name: String,
    connection_url: String,
    username: String,
    password: Option<Secret>,
    ssh: Option<SshDraft>,
    kube: Option<KubeSettings>,
    profile: Option<ProfileDraft>,
    read_only: bool,
}

fn kube_draft_of(item: &Value) -> Option<KubeSettings> {
    let kube = item.get("kubernetes").filter(|kube| kube.is_object())?;
    let text = |key: &str| kube.get(key).and_then(Value::as_str).unwrap_or_default().trim().to_string();
    Some(KubeSettings {
        context: text("context"),
        eks_cluster: text("eksCluster"),
        aws_profile: text("awsProfile"),
        namespace: text("namespace"),
        relay_pod: text("relayPod"),
        temporary_relay: kube.get("temporaryRelay").and_then(Value::as_bool).unwrap_or(false),
        relay_image: text("relayImage"),
        password_secret: text("passwordSecret"),
        password_key: text("passwordKey"),
    })
}

fn profile_draft_of(item: &Value) -> Option<ProfileDraft> {
    let profile = item.get("profile").filter(|profile| profile.is_object())?;
    let name = profile.get("name").and_then(Value::as_str).unwrap_or_default().trim().to_string();
    (!name.is_empty()).then(|| ProfileDraft {
        name,
        color: ProfileColor::from_code(profile.get("color").and_then(Value::as_str).unwrap_or_default()),
        read_only: profile.get("readOnly").and_then(Value::as_bool).unwrap_or(false),
        light_tint: profile.get("lightTint").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// The id of the profile named as `draft` is (made as it says if there is none), and whether
/// the connection must be read-only itself: the file's profile was, the one found here isn't.
fn import_profile(settings: &mut SettingsStore, draft: &ProfileDraft) -> Result<(String, bool), cachemire_core::error::Error> {
    let found = settings.connection_profiles().into_iter().find(|p| p.name.to_lowercase() == draft.name.to_lowercase());
    match found {
        Some(found) => Ok((found.id, draft.read_only && !found.read_only)),
        None => Ok((settings.create_connection_profile(&draft.name, draft.color, draft.read_only, draft.light_tint)?, false)),
    }
}

/// What the import list shows, and the saved connection behind each row of the export list.
#[derive(Default)]
pub struct TransferLists {
    drafts: Vec<Draft>,
    exportable: Vec<String>,
}

fn ssh_draft_of(item: &Value) -> Option<SshDraft> {
    let ssh = item.get("ssh").filter(|ssh| ssh.is_object())?;
    let text = |key: &str| ssh.get(key).and_then(Value::as_str).unwrap_or_default().trim().to_string();
    let secret = |key: &str| ssh.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()).map(Secret::from);
    let host = text("host");
    let port = ssh.get("port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0).unwrap_or(22);
    (!host.is_empty()).then(|| SshDraft {
        host,
        port,
        username: text("username"),
        private_key: text("privateKey"),
        password: secret("password"),
        passphrase: secret("passphrase"),
    })
}

fn draft_of(item: &Value) -> Option<Draft> {
    let text = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or_default().trim().to_string();
    let (name, connection_url, host) = (text("name"), text("connectionUrl"), text("host"));
    if name.is_empty() || (connection_url.is_empty() && host.is_empty()) {
        return None;
    }
    let port = item.get("port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0).unwrap_or(6379);
    let db = item.get("db").and_then(Value::as_u64).and_then(|d| u32::try_from(d).ok()).unwrap_or(0);
    let connection_url =
        if connection_url.is_empty() { build_connection_string(&host, port, db, "", &Secret::default()) } else { connection_url };
    Some(Draft {
        name,
        connection_url,
        username: text("username"),
        password: item.get("password").and_then(Value::as_str).map(Secret::from),
        ssh: ssh_draft_of(item),
        kube: kube_draft_of(item),
        profile: profile_draft_of(item),
        read_only: item.get("readOnly").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// The connections of a file: its `connections` list, or the file itself when it is a list.
fn parse_drafts(text: &str) -> Result<Vec<Draft>, Error> {
    let root: Value = serde_json::from_str(text)?;
    let list = root.get("connections").and_then(Value::as_array).or_else(|| root.as_array());
    let drafts: Vec<Draft> = list.map(|list| list.iter().filter_map(draft_of).collect()).unwrap_or_default();
    if drafts.is_empty() { Err(Error::NoConnections) } else { Ok(drafts) }
}

/// UTC date and time of `ms` since the epoch: year, month, day, hour, minute, second, millisecond.
fn utc_parts(ms: i64) -> (i64, i64, i64, i64, i64, i64, i64) {
    let (secs, millis) = (ms.div_euclid(1000), ms.rem_euclid(1000));
    let (days, in_day) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // civil date from the day count (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day, in_day / 3600, in_day % 3600 / 60, in_day % 60, millis)
}

fn set_message(window: &MainWindow, text: String, ok: bool) {
    let global = window.global::<ConnectionTransfer>();
    global.set_message(text.into());
    global.set_message_ok(ok);
}

/// How many rows of the list are ticked.
fn ticked(rows: &ModelRc<TransferRow>) -> i32 {
    rows.iter().filter(|row| row.ticked).count() as i32
}

fn refresh_counts(window: &MainWindow) {
    let global = window.global::<ConnectionTransfer>();
    global.set_import_count(ticked(&global.get_import_rows()));
    global.set_export_count(ticked(&global.get_export_rows()));
}

/// A name for an imported connection that no saved connection (or one imported before it) has.
fn free_name(name: &str, taken: &mut FxHashSet<String>) -> String {
    let mut candidate = name.to_string();
    let mut n = 2;
    while !taken.insert(candidate.to_lowercase()) {
        candidate = format!("{name} ({n})");
        n += 1;
    }
    candidate
}

pub fn init(window: &MainWindow) {
    let global = window.global::<ConnectionTransfer>();
    global.on_open_requested(|| crate::app::with(open));
    global.on_toggle(|tab, index| crate::app::with(|_, window| toggle(window, tab, index)));
    global.on_toggle_range(|tab, from, to| crate::app::with(|_, window| toggle_range(window, tab, from, to)));
    global.on_set_all(|tab, all| crate::app::with(|_, window| set_all(window, tab, all)));
    global.on_choose_file(|| crate::app::with(|app, _| choose_file(app)));
    global.on_run_import(|| crate::app::with(run_import));
    global.on_run_export(|| crate::app::with(run_export));
}

/// Opens the window: every saved connection listed for export, all ticked, and nothing to import yet.
fn open(app: &Rc<App>, window: &MainWindow) {
    let connections = app.state.connections.lock().list_state().connections;
    {
        let mut lists = app.transfer.borrow_mut();
        lists.exportable = connections.iter().map(|c| c.id.clone()).collect();
        lists.drafts.clear();
    }
    let rows: Vec<TransferRow> = connections
        .iter()
        .map(|c| TransferRow { name: c.name.as_str().into(), detail: c.connection_url.as_str().into(), ticked: true, note: "".into() })
        .collect();
    let global = window.global::<ConnectionTransfer>();
    global.set_export_rows(ModelRc::new(VecModel::from(rows)));
    global.set_import_rows(ModelRc::new(VecModel::from(Vec::<TransferRow>::new())));
    global.set_import_file("".into());
    global.set_export_passwords(false);
    global.set_tab(0);
    global.set_busy(false);
    set_message(window, String::new(), false);
    refresh_counts(window);
    global.set_open(true);
}

/// The rows of tab `tab`: 0 is the import list, anything else the export list.
fn rows_of(window: &MainWindow, tab: i32) -> ModelRc<TransferRow> {
    let global = window.global::<ConnectionTransfer>();
    if tab == 0 { global.get_import_rows() } else { global.get_export_rows() }
}

fn toggle(window: &MainWindow, tab: i32, index: i32) {
    let rows = rows_of(window, tab);
    let Ok(index) = usize::try_from(index) else { return };
    if let Some(mut row) = rows.row_data(index) {
        row.ticked = !row.ticked;
        rows.set_row_data(index, row);
    }
    refresh_counts(window);
}

/// Gives the rows from `from` to `to` the tick of the row at `from`.
fn toggle_range(window: &MainWindow, tab: i32, from: i32, to: i32) {
    let rows = rows_of(window, tab);
    let (Ok(from), Ok(to)) = (usize::try_from(from), usize::try_from(to)) else { return };
    let Some(on) = rows.row_data(from).map(|row| row.ticked) else { return };
    for i in from.min(to)..=from.max(to).min(rows.row_count().saturating_sub(1)) {
        if let Some(mut row) = rows.row_data(i).filter(|row| row.ticked != on) {
            row.ticked = on;
            rows.set_row_data(i, row);
        }
    }
    refresh_counts(window);
}

fn set_all(window: &MainWindow, tab: i32, all: bool) {
    let rows = rows_of(window, tab);
    for (i, mut row) in rows.iter().enumerate() {
        if row.ticked != all {
            row.ticked = all;
            rows.set_row_data(i, row);
        }
    }
    refresh_counts(window);
}

/// "Choose a file…": reads it off the UI thread and lists its connections, all ticked.
fn choose_file(app: &Rc<App>) {
    // `None`: no file was picked
    let read = async move {
        let file = rfd::AsyncFileDialog::new().set_title(t!("Select a connections file")).add_filter("JSON", &["json"]).pick_file().await?;
        let path = file.path();
        let parsed = std::fs::read_to_string(path).map_err(Error::ReadFile).and_then(|text| parse_drafts(&text));
        Some((parsed, path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()))
    };
    crate::app::spawn(&app.rt, read, |app, window, read| match read {
        Ok(Some((parsed, file))) => show_drafts(app, window, parsed, file),
        Ok(None) => {}
        Err(e) => show_drafts(app, window, Err(e.into()), String::new()),
    });
}

/// Lists an import file's connections (`file` is its name), or why it can't be imported.
fn show_drafts(app: &Rc<App>, window: &MainWindow, parsed: Result<Vec<Draft>, Error>, file: String) {
    let global = window.global::<ConnectionTransfer>();
    match parsed {
        Ok(drafts) => {
            let taken: FxHashSet<String> =
                app.state.connections.lock().list_state().connections.iter().map(|c| c.name.to_lowercase()).collect();
            let rows: Vec<TransferRow> = drafts
                .iter()
                .map(|d| TransferRow {
                    name: d.name.as_str().into(),
                    detail: match &d.ssh {
                        Some(ssh) => {
                            t!("%{address} via SSH %{host}", address = d.connection_url.as_str(), host = ssh.host).into_owned().into()
                        }
                        None => d.connection_url.as_str().into(),
                    },
                    ticked: true,
                    note: if taken.contains(&d.name.to_lowercase()) { t!("added as a copy").into_owned().into() } else { "".into() },
                })
                .collect();
            app.transfer.borrow_mut().drafts = drafts;
            global.set_import_rows(ModelRc::new(VecModel::from(rows)));
            global.set_import_file(file.into());
            set_message(window, String::new(), false);
        }
        Err(e) => {
            app.transfer.borrow_mut().drafts.clear();
            global.set_import_rows(ModelRc::new(VecModel::from(Vec::<TransferRow>::new())));
            global.set_import_file(file.into());
            set_message(window, e.localized(), false);
        }
    }
    refresh_counts(window);
}

/// Lists the connections of an import file named `file` that holds `text`, as choosing it does.
#[cfg(test)]
pub(crate) fn show_file(app: &Rc<App>, window: &MainWindow, text: &str, file: &str) {
    show_drafts(app, window, parse_drafts(text), file.to_string());
}

impl Draft {
    /// The draft as what saving a connection takes.
    fn payload(&self) -> ConnectionPayloadInput {
        let ssh = self.ssh.as_ref();
        let kube = self.kube.as_ref();
        ConnectionPayloadInput {
            name: Some(self.name.clone()),
            connection_url: Some(self.connection_url.clone()),
            username: Some(self.username.clone()),
            password: self.password.clone().filter(|p| !p.is_empty()),
            ssh_enabled: Some(ssh.is_some()),
            ssh_host: ssh.map(|s| s.host.clone()),
            ssh_port: ssh.map(|s| s.port),
            ssh_username: ssh.map(|s| s.username.clone()),
            ssh_private_key: ssh.map(|s| s.private_key.clone()),
            ssh_password: ssh.and_then(|s| s.password.clone()),
            ssh_passphrase: ssh.and_then(|s| s.passphrase.clone()),
            kube_enabled: Some(kube.is_some()),
            kube_context: kube.map(|k| k.context.clone()),
            kube_namespace: kube.map(|k| k.namespace.clone()),
            kube_relay_pod: kube.map(|k| k.relay_pod.clone()),
            kube_temporary_relay: kube.map(|k| k.temporary_relay),
            kube_relay_image: kube.map(|k| k.relay_image.clone()),
            kube_eks_cluster: kube.map(|k| k.eks_cluster.clone()),
            kube_aws_profile: kube.map(|k| k.aws_profile.clone()),
            kube_password_secret: kube.map(|k| k.password_secret.clone()),
            kube_password_key: kube.map(|k| k.password_key.clone()),
            read_only: Some(self.read_only),
            ..Default::default()
        }
    }
}

/// Saves the ticked connections of the import list, each under a name no other has.
fn run_import(app: &Rc<App>, window: &MainWindow) {
    let global = window.global::<ConnectionTransfer>();
    let ticks: Vec<bool> = global.get_import_rows().iter().map(|row| row.ticked).collect();
    let chosen: Vec<Chosen> = app
        .transfer
        .borrow()
        .drafts
        .iter()
        .zip(&ticks)
        .filter(|(_, ticked)| **ticked)
        .map(|(d, _)| (d.payload(), d.profile.clone()))
        .collect();
    if chosen.is_empty() {
        return;
    }
    global.set_busy(true);
    import_drafts(app, chosen, SecretsPolicy::VaultOrFail);
}

/// A connection to import, and the profile its file gives it.
type Chosen = (ConnectionPayloadInput, Option<ProfileDraft>);

/// Saves `chosen` as new connections, all or none; if the keyring is unavailable, the user is
/// asked what to do with the passwords.
fn import_drafts(app: &Rc<App>, chosen: Vec<Chosen>, policy: SecretsPolicy) {
    let state = app.state.clone();
    let retry_with = chosen.clone();
    let import = move || {
        // the names are chosen once, so the rehearsal and the real run save the same thing
        let mut taken: FxHashSet<String> =
            state.connections.lock().list_state().connections.iter().map(|c| c.name.to_lowercase()).collect();
        let mut items: Vec<(String, ConnectionPayloadInput)> = Vec::with_capacity(chosen.len());
        for (mut payload, profile) in chosen {
            payload.name = payload.name.map(|name| free_name(&name, &mut taken));
            if let Some(profile) = profile {
                let (id, read_only) = import_profile(&mut state.settings.lock(), &profile)?;
                payload.profile_id = Some(id);
                payload.read_only = payload.read_only.map(|own| own || read_only);
            }
            items.push((uuid::Uuid::new_v4().to_string(), payload));
        }
        let result = staged(&state.connections, |store| store.import_all(&items, policy));
        tracing::info!(count = items.len(), ok = result.is_ok(), "imported connections");
        result.map(|()| items.len())
    };
    crate::app::spawn_blocking(&app.rt, import, move |app, window, imported| {
        window.global::<ConnectionTransfer>().set_busy(false);
        match imported.map_err(Error::from).and_then(|done| done.map_err(Error::from)) {
            Ok(count) => {
                app.transfer.borrow_mut().drafts.clear();
                let global = window.global::<ConnectionTransfer>();
                global.set_import_rows(ModelRc::new(VecModel::from(Vec::<TransferRow>::new())));
                global.set_import_file("".into());
                refresh_counts(window);
                crate::connections::refresh(app, window);
                set_message(window, t!("Imported %{count} connection(s).", count = count).into_owned(), true);
            }
            Err(Error::Core(e)) if crate::keyring_dialogs::is_unavailable(&e) => {
                let retry = Box::new(move |app: &Rc<App>, window: &MainWindow, policy| {
                    window.global::<ConnectionTransfer>().set_busy(true);
                    import_drafts(app, retry_with, policy);
                });
                crate::keyring_dialogs::ask_keyring(app, window, true, retry);
            }
            Err(e) => set_message(window, e.localized(), false),
        }
    });
}

/// Asks where to save the ticked connections of the export list, then writes them there.
fn run_export(app: &Rc<App>, window: &MainWindow) {
    let global = window.global::<ConnectionTransfer>();
    let ticks: Vec<bool> = global.get_export_rows().iter().map(|row| row.ticked).collect();
    let ids: Vec<String> =
        app.transfer.borrow().exportable.iter().zip(&ticks).filter(|(_, ticked)| **ticked).map(|(id, _)| id.clone()).collect();
    if ids.is_empty() {
        return;
    }
    let passwords = global.get_export_passwords();
    global.set_busy(true);
    let state = app.state.clone();
    let export = async move {
        let now = now_ms();
        let (year, month, day, hour, minute, second, _) = utc_parts(now);
        let stamp = format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}");
        let chosen = rfd::AsyncFileDialog::new()
            .set_title(t!("Export the connections"))
            .set_file_name(format!("Cachemire-Connections-{stamp}.json"))
            .add_filter("JSON", &["json"])
            .save_file()
            .await;
        let path = chosen.map(|file| file.path().to_path_buf())?;
        let written = tokio::task::spawn_blocking(move || write_export(&state, &ids, passwords, now, &path).map(|count| (path, count)));
        Some(written.await.map_err(Error::from).flatten())
    };
    // `None`: no file was picked
    crate::app::spawn(&app.rt, export, |_, window, outcome| {
        window.global::<ConnectionTransfer>().set_busy(false);
        let outcome = match outcome {
            Ok(None) => return,
            Ok(Some(written)) => written,
            Err(e) => Err(e.into()),
        };
        match outcome {
            Ok((path, count)) => {
                tracing::info!(count, file = %path.display(), "exported connections");
                set_message(
                    window,
                    t!("Exported %{count} connection(s) to %{file}.", count = count, file = path.display()).into_owned(),
                    true,
                );
            }
            Err(e) => set_message(window, e.localized(), false),
        }
    });
}

/// Writes the connections `ids` to `path` as an export made at `now` (ms since the
/// epoch), with their passwords when `passwords`; how many it wrote.
fn write_export(state: &AppState, ids: &[String], passwords: bool, now: i64, path: &Path) -> Result<usize, Error> {
    if passwords {
        // the passwords are fetched from the system keyring, off the store's lock
        staged(&state.connections, |store| ids.iter().try_for_each(|id| store.unlock_secrets(id)))?;
    }
    let items: Vec<Value> = {
        let store = state.connections.lock();
        let settings = state.settings.lock();
        ids.iter()
            .filter_map(|id| store.get(id))
            .map(|c| {
                let secret = |text: Secret| if passwords { Value::String(text.expose().to_string()) } else { Value::Null };
                // host, port and db as well, for a version that reads them
                let (host, port, db) = c.endpoint().map_or((String::new(), 6379, 0), |e| (e.host, e.port, e.db));
                // a profile named but gone counts as read-only (see `is_read_only`): the export says so
                let profile = (!c.profile_id.is_empty()).then(|| settings.connection_profile(&c.profile_id));
                let read_only = c.read_only || matches!(profile, Some(None));
                let mut item = json!({
                    "id": c.id, "name": c.name, "connectionUrl": c.connection_url, "host": host, "port": port,
                    "db": db, "username": c.username, "password": secret(c.password), "readOnly": read_only,
                });
                if let Some(Some(profile)) = profile {
                    item["profile"] = json!({
                        "name": profile.name, "color": profile.color.code(), "readOnly": profile.read_only, "lightTint": profile.light_tint,
                    });
                }
                if let Some(kube) = c.kubernetes {
                    item["kubernetes"] = json!({
                        "context": kube.context, "eksCluster": kube.eks_cluster, "awsProfile": kube.aws_profile,
                        "namespace": kube.namespace, "relayPod": kube.relay_pod, "temporaryRelay": kube.temporary_relay,
                        "relayImage": kube.relay_image, "passwordSecret": kube.password_secret, "passwordKey": kube.password_key,
                    });
                }
                if let Some(ssh) = c.ssh {
                    item["ssh"] = json!({
                        "host": ssh.host, "port": ssh.port, "username": ssh.username, "privateKey": ssh.private_key,
                        "password": secret(ssh.password), "passphrase": secret(ssh.passphrase),
                    });
                }
                item
            })
            .collect()
    };
    let count = items.len();
    let (year, month, day, hour, minute, second, millis) = utc_parts(now);
    let exported_at = format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z");
    persist::save(path, &json!({ "exportedAtUtc": exported_at, "includesPasswords": passwords, "count": count, "connections": items }))?;
    Ok(count)
}

#[cfg(test)]
mod tests;
