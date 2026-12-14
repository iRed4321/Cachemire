//! Connection profiles (a name and a tint each, edited in Settings, chosen in a
//! connection's form): keeps the window's list in step with `cachemire_core::settings`
//! and tints the app background for the connection in use.

use crate::error::Localize;
use std::rc::Rc;

use crate::t;
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::app::App;
use crate::{ConnProfileRowData, ConnectionEditor, ConnectionState, KeyPanel, MainWindow, Preferences, ProfileTint, Theme};
use cachemire_core::connection::ConnectionItem;
use cachemire_core::settings::ProfileColor;
use cachemire_core::state::AppState;

/// The UI's enum for a profile color, and back: matches, so a color added to one
/// and not the other doesn't compile.
pub(crate) fn to_tint(color: ProfileColor) -> ProfileTint {
    match color {
        ProfileColor::Red => ProfileTint::Red,
        ProfileColor::Orange => ProfileTint::Orange,
        ProfileColor::Yellow => ProfileTint::Yellow,
        ProfileColor::Green => ProfileTint::Green,
        ProfileColor::Cyan => ProfileTint::Cyan,
        ProfileColor::Blue => ProfileTint::Blue,
        ProfileColor::Purple => ProfileTint::Purple,
        ProfileColor::Pink => ProfileTint::Pink,
    }
}

fn from_tint(tint: ProfileTint) -> ProfileColor {
    match tint {
        ProfileTint::Red => ProfileColor::Red,
        ProfileTint::Orange => ProfileColor::Orange,
        ProfileTint::Yellow => ProfileColor::Yellow,
        ProfileTint::Green => ProfileColor::Green,
        ProfileTint::Cyan => ProfileColor::Cyan,
        ProfileTint::Blue => ProfileColor::Blue,
        ProfileTint::Purple => ProfileColor::Purple,
        ProfileTint::Pink => ProfileColor::Pink,
    }
}

/// Puts the profiles into the window: the Settings list, and the choices of the
/// connection form.
pub(crate) fn refresh(window: &MainWindow, state: &AppState) {
    let rows: Vec<ConnProfileRowData> = state
        .settings
        .lock()
        .connection_profiles()
        .into_iter()
        .map(|p| ConnProfileRowData {
            id: p.id.into(),
            name: p.name.into(),
            tint: to_tint(p.color),
            read_only: p.read_only,
            light_tint: p.light_tint,
        })
        .collect();
    window.global::<Preferences>().set_conn_profiles(ModelRc::new(VecModel::from(rows)));
}

/// Tints the background (or only the borders, for a light tint) for the connection in use, if
/// its profile still exists, or clears the tint, and says whether it is read-only. Called whenever that can have changed:
/// a connection made or lost, a connection or a profile edited.
pub(crate) fn apply_tint(window: &MainWindow, state: &AppState) {
    let connection_id = window.connection_id();
    let profile_id = (!connection_id.is_empty()).then(|| state.connections.lock().get(&connection_id).map(|c| c.profile_id)).flatten();
    let profile = profile_id.filter(|id| !id.is_empty()).and_then(|id| state.settings.lock().connection_profile(&id));
    let read_only = !connection_id.is_empty() && cachemire_core::state::is_read_only(state, Some(&connection_id)).unwrap_or(false);
    window.global::<ConnectionState>().set_read_only(read_only);
    if read_only {
        window.global::<KeyPanel>().set_editable(false);
    }
    let theme = window.global::<Theme>();
    match profile {
        Some(profile) => {
            theme.set_env_tint(to_tint(profile.color));
            theme.set_env_light(profile.light_tint);
            theme.set_env_tinted(true);
        }
        None => theme.set_env_tinted(false),
    }
}

/// The names of the connections using profile `id`.
fn names_using(connections: &[ConnectionItem], id: &str) -> Vec<String> {
    connections.iter().filter(|c| c.profile_id == id).map(|c| c.name.clone()).collect()
}

/// Why a profile can't be deleted while `names` (the connections using it) exist.
fn in_use_message(names: &[String]) -> String {
    const SHOWN: usize = 3;
    let mut list = names.iter().take(SHOWN).cloned().collect::<Vec<_>>().join(", ");
    if names.len() > SHOWN {
        list.push_str(&format!(" +{}", names.len() - SHOWN));
    }
    t!("This profile is still used by: %{connections}. Remove it from those connections first.", connections = list).into_owned()
}

pub fn init(app: &Rc<App>, window: &MainWindow) {
    let state = app.state.clone();
    refresh(window, &state);

    // the connection form's read-only box follows the profile picked in it
    window.global::<ConnectionEditor>().on_profile_read_only({
        let state = state.clone();
        move |id| !id.is_empty() && state.settings.lock().connection_profile(&id).is_some_and(|p| p.read_only)
    });

    window.global::<Preferences>().on_conn_profile_saved({
        let app = app.clone();
        move |form| {
            let Some(window) = app.window.upgrade() else { return };
            let state = &app.state;
            let color = from_tint(form.tint);
            let saved = {
                let mut settings = state.settings.lock();
                if form.id.is_empty() {
                    settings.create_connection_profile(&form.name, color, form.read_only, form.light_tint).map(|_| ())
                } else {
                    settings.update_connection_profile(&form.id, &form.name, color, form.read_only, form.light_tint)
                }
            };
            match saved {
                Ok(()) => {
                    window.global::<Preferences>().set_error("".into());
                    window.global::<Preferences>().set_conn_profile_editing(false);
                    refresh(&window, state);
                    // (the profile in use may be the one that was recolored or made read-only)
                    apply_tint(&window, state);
                    crate::connections::refresh(&app, &window);
                }
                Err(e) => window.global::<Preferences>().set_error(e.localized().into()),
            }
        }
    });

    // a profile goes only once no connection uses it
    window.global::<Preferences>().on_conn_profile_deleted({
        let app = app.clone();
        move |id| {
            let Some(window) = app.window.upgrade() else { return };
            let mut names = names_using(&state.connections.lock().list_state().connections, &id);
            names.extend(state.settings.lock().cloud_entries_using(&id));
            if !names.is_empty() {
                window.global::<Preferences>().set_error(in_use_message(&names).into());
                return;
            }
            let removed = state.settings.lock().remove_connection_profile(&id);
            match removed {
                Ok(()) => {
                    window.global::<Preferences>().set_error("".into());
                    window.global::<Preferences>().set_conn_profile_editing(false);
                    refresh(&window, &state);
                    crate::connections::refresh(&app, &window);
                }
                Err(e) => window.global::<Preferences>().set_error(e.localized().into()),
            }
        }
    });
}

#[cfg(test)]
mod tests;
