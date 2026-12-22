//! The app's settings (`settings.json`): SSH profiles, the interface language, the
//! connection profiles, saved queries and what is set for cloud accounts and endpoints.
//! Passwords live in the OS credential store.

use rustc_hash::FxHashSet;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::connection::KubeSettings;
use crate::error::{Error, Invalid};
use crate::i18n::Language;
use crate::persist;
use crate::secret_vault::{OsVault, SecretsPolicy, Vault, VaultBacked, Vaulting};
use crate::updates::Channel;

mod cloud;
mod connection_profiles;
mod saved_queries;
mod ssh_profiles;

pub use cloud::{CloudScope, CloudSsh, PinnedCloud};
use cloud::{StoredCloud, cloud_entries};
pub use connection_profiles::{ConnectionProfile, ProfileColor};
use connection_profiles::{DEFAULT_PROFILE_ID, StoredConnectionProfile};
pub use saved_queries::SavedQuery;
use saved_queries::StoredSavedQuery;
use ssh_profiles::StoredProfile;

/// The numbers of entries of a key the global search can be asked to read: the
/// fewer, the faster, and the less of a big key is searched.
pub const SEARCH_DEPTHS: [u32; 3] = [60, 200, 1000];

pub const DEFAULT_SEARCH_DEPTH: u32 = 1000;
/// The interface zoom bounds and default, in percent.
pub const ZOOM_RANGE: std::ops::RangeInclusive<u32> = 60..=200;
pub const DEFAULT_ZOOM: u32 = 100;

/// The view a key's new tab starts on: the fields, the table, or the one last picked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OpeningView {
    Table,
    Last,
    // also what a value this version doesn't know reads as
    #[default]
    #[serde(other)]
    Fields,
}

/// Which of its dark and light themes the window takes: the system's mode's, or always one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThemeMode {
    Dark,
    Light,
    // also what a value this version doesn't know reads as
    #[default]
    #[serde(other)]
    System,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredSettings {
    #[serde(default)]
    ssh_profiles: Vec<StoredProfile>,
    // "" when no profile is active
    #[serde(default)]
    active_ssh_profile: String,
    // the interface language: "" follows the system, else a language code
    #[serde(default)]
    language: String,
    // whether the export buttons start on escaped JSON rather than plain JSON
    #[serde(default)]
    export_escaped: bool,
    // the view a key's new tab starts on
    #[serde(default)]
    opening_view: OpeningView,
    // whether the view last picked in a key's tab is the table
    #[serde(default)]
    last_view_table: bool,
    // the release channel the update check follows ("" until one is picked: the running build's)
    #[serde(default)]
    update_channel: String,
    // whether the app looks for an update on that channel at start, then every hour
    #[serde(default, rename = "checkUpdatesAtStartup")]
    check_updates_automatically: bool,
    // the version that ran last, to tell that the app was updated since ("" until one ran)
    #[serde(default)]
    last_version: String,
    // Windows: whether the update found automatically installs itself, for the next start
    #[serde(default)]
    background_updates: bool,
    // whether the app reopens the last connection with its tabs and open folders
    #[serde(default)]
    restore_session: bool,
    // Windows: whether a shutdown waits, with Cachemire named as still open, until the user goes on
    #[serde(default)]
    hold_shutdown: bool,
    // whether an SSH server's host key seen for the first time is trusted without asking
    #[serde(default)]
    accept_new_ssh_host_keys: bool,
    // the image of the relay pods started for connections that name none ("": the app's own)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    relay_image: String,
    // experimental: the global search filters inside Redis, with a script
    #[serde(default)]
    server_search: bool,
    // how many entries of each key the global search reads (0: not chosen yet)
    #[serde(default)]
    search_depth: u32,
    // the interface zoom the app starts at, in percent (0: not chosen yet)
    #[serde(default)]
    zoom: u32,
    // the theme and the syntax theme, by the names the app gives them ("": its default ones);
    // `theme` is the one theme of versions before the dark and light ones
    #[serde(default)]
    theme: String,
    #[serde(default)]
    syntax_theme: String,
    // the mode picked (none yet: the app reads it from `theme`), and the dark and light themes
    #[serde(default, skip_serializing_if = "Option::is_none")]
    theme_mode: Option<ThemeMode>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    dark_theme: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    light_theme: String,
    // the fonts of the interface and of values and queries, by family name ("": the app's own)
    #[serde(default)]
    ui_font: String,
    #[serde(default)]
    mono_font: String,
    // the keyboard shortcuts changed from their defaults: an action's name, and its keys
    #[serde(default)]
    shortcuts: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    connection_profiles: Vec<StoredConnectionProfile>,
    // Redisql queries saved from a query tab, oldest first
    #[serde(default)]
    saved_queries: Vec<StoredSavedQuery>,
    // the default "Production" profile has been added: it is only ever added
    // once, so deleting it sticks
    #[serde(default)]
    connection_profiles_seeded: bool,
    // the default "Production" profile has been made read-only: done once, so
    // unticking it sticks
    #[serde(default)]
    default_profile_read_only_set: bool,
    // what is set for AWS accounts and their endpoints (none of the endpoints themselves)
    #[serde(default)]
    cloud: StoredCloud,
    // the connections pinned at the top of the connection list, by id, in the order shown
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pinned_connections: Vec<String>,
    // whether the list only shows the pinned cloud connections of the AWS profile in use
    #[serde(default)]
    pins_by_cloud_profile: bool,
    // the source ("saved", "cloud") and profile chip picked over the connection list ("": all)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    connection_source: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    connection_chip: String,
    // what a newer version wrote that this one doesn't know: saved back as it was
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Clone)]
pub struct SettingsStore {
    file_path: PathBuf,
    state: StoredSettings,
    vault: Arc<dyn Vault>,
    /// profiles whose password is in the vault and hasn't been read from it yet
    unloaded: FxHashSet<String>,
    /// cleared by the first failure to store a password: no more attempts for the run
    vault_usable: bool,
    /// set on a copy `staged` rehearses on: nothing is saved to the file
    dry_run: bool,
}

/// Moves `item` to where `place` is, those in between shifting by one towards where it was.
/// False, with nothing moved, when it is there already or either isn't in the list.
fn move_to_place(list: &mut Vec<String>, item: &str, place: &str) -> bool {
    let index = |name: &str| list.iter().position(|other| other == name);
    let (Some(from), Some(to)) = (index(item), index(place)) else { return false };
    if from == to {
        return false;
    }
    let item = list.remove(from);
    list.insert(to, item);
    true
}

impl VaultBacked for SettingsStore {
    fn vault_mut(&mut self) -> &mut Arc<dyn Vault> {
        &mut self.vault
    }

    fn set_dry_run(&mut self, dry_run: bool) {
        self.dry_run = dry_run;
    }
}

impl SettingsStore {
    pub fn new(file_path: PathBuf) -> Self {
        Self::with_vault(file_path, Arc::new(OsVault))
    }

    /// Deletes from the credential store whatever every SSH profile and cloud entry may have
    /// there, for an uninstall that deletes the data; how many deletions failed.
    pub fn delete_vault_secrets(&mut self) -> usize {
        let mut keys: Vec<String> = self.state.ssh_profiles.iter().map(|p| ssh_profiles::vault_key(&p.id)).collect();
        keys.extend(cloud::cloud_entries(&mut self.state.cloud).map(|(key, _)| key));
        keys.iter().filter(|key| self.vault.delete(key).is_err()).count()
    }

    /// A store whose secrets stay in memory, for the tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn in_memory(file_path: PathBuf) -> Self {
        Self::with_vault(file_path, Arc::new(crate::secret_vault::MemoryVault::default()))
    }

    fn with_vault(file_path: PathBuf, vault: Arc<dyn Vault>) -> Self {
        // a file that can't be read is kept, never replaced by the defaults
        let (stored, writable) = persist::load_store::<StoredSettings>(&file_path);
        let mut state = stored.unwrap_or_default();
        if !state.connection_profiles_seeded {
            state.connection_profiles_seeded = true;
            state.connection_profiles.push(StoredConnectionProfile {
                id: DEFAULT_PROFILE_ID.to_string(),
                name: "Production".to_string(),
                color: ProfileColor::Red.code().to_string(),
                read_only: true,
                light_tint: false,
            });
        }
        if !state.default_profile_read_only_set {
            state.default_profile_read_only_set = true;
            if let Some(profile) = state.connection_profiles.iter_mut().find(|p| p.id == DEFAULT_PROFILE_ID) {
                profile.read_only = true;
            }
        }
        let mut unloaded: FxHashSet<String> = state.ssh_profiles.iter().filter(|p| p.in_vault).map(|p| p.id.clone()).collect();
        unloaded.extend(cloud_entries(&mut state.cloud).filter(|(_, e)| e.ssh.as_ref().is_some_and(|s| s.in_vault)).map(|(key, _)| key));
        Self { file_path, state, vault, unloaded, vault_usable: true, dry_run: !writable }
    }

    /// Where the settings are saved: the app's other files sit next to it.
    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    pub fn language(&self) -> Language {
        Language::from_code(&self.state.language)
    }

    /// How many entries of each key the global search reads: one of
    /// [`SEARCH_DEPTHS`], [`DEFAULT_SEARCH_DEPTH`] until another is chosen.
    pub fn search_depth(&self) -> u32 {
        Some(self.state.search_depth).filter(|depth| SEARCH_DEPTHS.contains(depth)).unwrap_or(DEFAULT_SEARCH_DEPTH)
    }

    pub fn set_search_depth(&mut self, depth: u32) -> Result<(), Error> {
        if !SEARCH_DEPTHS.contains(&depth) {
            return Err(Invalid::SearchDepth.into());
        }
        let mut next = self.state.clone();
        next.search_depth = depth;
        self.commit(next, false)
    }

    /// The connections pinned at the top of the connection list, by id, in the order shown.
    pub fn pinned_connections(&self) -> &[String] {
        &self.state.pinned_connections
    }

    /// Pins connection `id` at the end of the pinned ones, or unpins it (forgetting what was
    /// remembered of it if it is a cloud one).
    pub fn set_connection_pinned(&mut self, id: &str, pinned: bool) -> Result<(), Error> {
        if self.state.pinned_connections.iter().any(|p| p == id) == pinned {
            return Ok(());
        }
        let mut next = self.state.clone();
        next.pinned_connections.retain(|p| p != id);
        next.cloud.pinned_connections.retain(|p| p.id != id);
        if pinned {
            next.pinned_connections.push(id.to_string());
        }
        self.commit(next, false)
    }

    /// Moves the pinned connection `id` to the place of the pinned `place`, see [`move_to_place`].
    pub fn move_pinned_connection(&mut self, id: &str, place: &str) -> Result<(), Error> {
        let mut next = self.state.clone();
        if !move_to_place(&mut next.pinned_connections, id, place) {
            return Ok(());
        }
        self.commit(next, false)
    }

    /// The source and the profile chip picked over the connection list ("" for all).
    pub fn connection_filters(&self) -> (&str, &str) {
        (&self.state.connection_source, &self.state.connection_chip)
    }

    /// Keeps `source` and `chip` picked over the connection list ("" for all).
    pub fn set_connection_filters(&mut self, source: &str, chip: &str) -> Result<(), Error> {
        if self.state.connection_source == source && self.state.connection_chip == chip {
            return Ok(());
        }
        let mut next = self.state.clone();
        next.connection_source = source.to_string();
        next.connection_chip = chip.to_string();
        self.commit(next, false)
    }

    /// The interface zoom the app starts at, in percent within [`ZOOM_RANGE`].
    pub fn zoom(&self) -> u32 {
        Some(self.state.zoom).filter(|zoom| ZOOM_RANGE.contains(zoom)).unwrap_or(DEFAULT_ZOOM)
    }

    /// Saves the starting zoom, kept within [`ZOOM_RANGE`].
    pub fn set_zoom(&mut self, percent: u32) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.zoom = percent.clamp(*ZOOM_RANGE.start(), *ZOOM_RANGE.end());
        self.commit(next, false)
    }

    /// The one theme versions before the dark and light ones picked ("" if none did).
    pub fn theme(&self) -> &str {
        &self.state.theme
    }

    pub fn set_theme(&mut self, theme: &str) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.theme = theme.to_string();
        self.commit(next, false)
    }

    /// Whether the window follows the system's mode or is always dark or light (`None` until picked).
    pub fn theme_mode(&self) -> Option<ThemeMode> {
        self.state.theme_mode
    }

    pub fn set_theme_mode(&mut self, mode: ThemeMode) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.theme_mode = Some(mode);
        self.commit(next, false)
    }

    /// The theme for a dark mode, by the name the app gives it ("" until one is picked).
    pub fn dark_theme(&self) -> &str {
        &self.state.dark_theme
    }

    pub fn set_dark_theme(&mut self, theme: &str) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.dark_theme = theme.to_string();
        self.commit(next, false)
    }

    /// The theme for a light mode, by the name the app gives it ("" until one is picked).
    pub fn light_theme(&self) -> &str {
        &self.state.light_theme
    }

    pub fn set_light_theme(&mut self, theme: &str) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.light_theme = theme.to_string();
        self.commit(next, false)
    }

    /// The syntax theme picked, by the name the app gives it ("" until one is).
    pub fn syntax_theme(&self) -> &str {
        &self.state.syntax_theme
    }

    pub fn set_syntax_theme(&mut self, theme: &str) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.syntax_theme = theme.to_string();
        self.commit(next, false)
    }

    /// The interface's font family, as picked ("" for the app's own).
    pub fn ui_font(&self) -> &str {
        &self.state.ui_font
    }

    pub fn set_ui_font(&mut self, family: &str) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.ui_font = family.to_string();
        self.commit(next, false)
    }

    /// The font family of values and queries, as picked ("" for the app's own).
    pub fn mono_font(&self) -> &str {
        &self.state.mono_font
    }

    pub fn set_mono_font(&mut self, family: &str) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.mono_font = family.to_string();
        self.commit(next, false)
    }

    /// Whether the global search lets Redis filter with a script (experimental).
    pub fn server_search(&self) -> bool {
        self.state.server_search
    }

    pub fn set_server_search(&mut self, enabled: bool) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.server_search = enabled;
        self.commit(next, false)
    }

    /// The release channel picked for the update check, if one was.
    pub fn update_channel(&self) -> Option<Channel> {
        Channel::from_code(&self.state.update_channel)
    }

    pub fn set_update_channel(&mut self, channel: Channel) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.update_channel = channel.code().to_string();
        self.commit(next, false)
    }

    /// Whether the app looks for an update at start, then every hour.
    pub fn check_updates_automatically(&self) -> bool {
        self.state.check_updates_automatically
    }

    pub fn set_check_updates_automatically(&mut self, enabled: bool) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.check_updates_automatically = enabled;
        self.commit(next, false)
    }

    /// The version that ran last ("" until one ran).
    pub fn last_version(&self) -> &str {
        &self.state.last_version
    }

    pub fn set_last_version(&mut self, version: &str) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.last_version = version.to_string();
        self.commit(next, false)
    }

    /// Whether the update found automatically installs itself instead of being offered.
    pub fn background_updates(&self) -> bool {
        self.state.background_updates
    }

    pub fn set_background_updates(&mut self, enabled: bool) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.background_updates = enabled;
        self.commit(next, false)
    }

    /// Whether the app reopens, at start, the connection it was closed on, with its tabs and open folders.
    pub fn restore_session(&self) -> bool {
        self.state.restore_session
    }

    pub fn set_restore_session(&mut self, enabled: bool) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.restore_session = enabled;
        self.commit(next, false)
    }

    /// Whether the connection list leaves out the pinned cloud connections of the other AWS profiles.
    pub fn pins_by_cloud_profile(&self) -> bool {
        self.state.pins_by_cloud_profile
    }

    pub fn set_pins_by_cloud_profile(&mut self, enabled: bool) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.pins_by_cloud_profile = enabled;
        self.commit(next, false)
    }

    /// Windows: whether shutting down or restarting waits for the user while Cachemire is open.
    pub fn hold_shutdown(&self) -> bool {
        self.state.hold_shutdown
    }

    pub fn set_hold_shutdown(&mut self, enabled: bool) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.hold_shutdown = enabled;
        self.commit(next, false)
    }

    /// Whether a new SSH host key is trusted and remembered without asking the user.
    pub fn accept_new_ssh_host_keys(&self) -> bool {
        self.state.accept_new_ssh_host_keys
    }

    pub fn set_accept_new_ssh_host_keys(&mut self, accept: bool) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.accept_new_ssh_host_keys = accept;
        self.commit(next, false)
    }

    /// The image of the temporary relay pods of the connections that name none ("": the app's
    /// own, [`DEFAULT_RELAY_IMAGE`](crate::connection::kube_tunnel::DEFAULT_RELAY_IMAGE)).
    pub fn relay_image(&self) -> &str {
        &self.state.relay_image
    }

    pub fn set_relay_image(&mut self, image: &str) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.relay_image = image.trim().to_string();
        self.commit(next, false)
    }

    /// Gives a temporary relay pod with no image of its own the default one picked here, if any.
    pub fn fill_kube(&self, kube: &mut KubeSettings) {
        if kube.relay_image.trim().is_empty() {
            kube.relay_image.clone_from(&self.state.relay_image);
        }
    }

    /// The keys picked for `action` in place of its default ones, if any: the
    /// parts of a key combination (modifiers, then the key), as the UI wrote them.
    pub fn shortcut(&self, action: &str) -> Option<&[String]> {
        self.state.shortcuts.get(action).map(Vec::as_slice)
    }

    /// Binds `action` to `keys`, or back to its default keys with `None`.
    pub fn set_shortcut(&mut self, action: &str, keys: Option<Vec<String>>) -> Result<(), Error> {
        let mut next = self.state.clone();
        match keys {
            Some(keys) => next.shortcuts.insert(action.to_string(), keys),
            None => next.shortcuts.remove(action),
        };
        self.commit(next, false)
    }

    pub fn export_escaped(&self) -> bool {
        self.state.export_escaped
    }

    pub fn set_export_escaped(&mut self, escaped: bool) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.export_escaped = escaped;
        self.commit(next, false)
    }

    pub fn opening_view(&self) -> OpeningView {
        self.state.opening_view
    }

    pub fn set_opening_view(&mut self, view: OpeningView) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.opening_view = view;
        self.commit(next, false)
    }

    pub fn last_view_table(&self) -> bool {
        self.state.last_view_table
    }

    /// Keeps whether the view last picked is the table; nothing is saved when it is unchanged.
    pub fn set_last_view_table(&mut self, table: bool) -> Result<(), Error> {
        if self.state.last_view_table == table {
            return Ok(());
        }
        let mut next = self.state.clone();
        next.last_view_table = table;
        self.commit(next, false)
    }

    pub fn set_language(&mut self, language: Language) -> Result<(), Error> {
        let mut next = self.state.clone();
        next.language = language.code().to_string();
        self.commit(next, false)
    }

    /// Puts the passwords that changed (or aren't in the vault yet) into it and
    /// marks them as living there. The one `vaulting` names is stored as `policy` says;
    /// another that can't be stored stays in the file. One that isn't loaded is left alone.
    fn vault_secrets(&mut self, next: &mut StoredSettings, vaulting: Vaulting<'_>, policy: SecretsPolicy) -> Result<(), Error> {
        self.vault_cloud_secrets(next, vaulting, policy)?;
        self.vault_profile_secrets(next, vaulting, policy)
    }

    fn commit(&mut self, next: StoredSettings, store_secrets: bool) -> Result<(), Error> {
        self.commit_with(next, if store_secrets { Vaulting::Quietly } else { Vaulting::Untouched }, SecretsPolicy::PlainText)
    }

    fn commit_with(&mut self, mut next: StoredSettings, vaulting: Vaulting<'_>, policy: SecretsPolicy) -> Result<(), Error> {
        if vaulting != Vaulting::Untouched {
            self.vault_secrets(&mut next, vaulting, policy)?;
        }
        let mut on_disk = next.clone();
        for profile in on_disk.ssh_profiles.iter_mut().filter(|p| p.in_vault) {
            profile.password.clear();
        }
        for (_, entry) in cloud_entries(&mut on_disk.cloud) {
            if let Some(ssh) = entry.ssh.as_mut().filter(|s| s.in_vault) {
                ssh.password.clear();
                ssh.passphrase.clear();
            }
        }
        if !self.dry_run {
            // written on the file's own thread: a failure goes to `persist::save_later`'s report
            persist::save_later(&self.file_path, &on_disk)?;
        }
        self.state = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
