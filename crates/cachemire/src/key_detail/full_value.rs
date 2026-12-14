//! Swapping one field's value in what is shown, without reading the key again: a row's
//! "Try to load" (a hash field's value left out of its page for its size, its row then
//! opened), and a value edited from the table.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::t;
use serde_json::Value;
use slint::{ComponentHandle, Model};

use crate::error::{Error, Localize};
use crate::{AllValuesRowData, KeyPanel, MainWindow};
use cachemire_core::explorer;
use cachemire_core::key_name::KeyName;

use super::field::{Field, single_value_field};
use super::scroll::{current_expanded_fields, set_field_expanded};
use super::value_list::{build_all_values_table, filter_field, filter_status};
use super::{Ctx, current_search_filter};

/// Changes the value-list row of `name` with `change`, if there is one.
fn update_row(window: &MainWindow, name: &str, change: impl FnOnce(&mut AllValuesRowData)) {
    let rows = window.global::<KeyPanel>().get_all_values_rows();
    if let Some((i, mut row)) = rows.iter().enumerate().find(|(_, row)| row.field == name) {
        change(&mut row);
        rows.set_row_data(i, row);
    }
}

/// Puts `new` in place of `old` in a list of fields, if `old` is in it.
fn replace(fields: &mut [Arc<Field>], old: &Arc<Field>, new: &Arc<Field>) {
    if let Some(slot) = fields.iter_mut().find(|f| Arc::ptr_eq(f, old)) {
        *slot = new.clone();
    }
}

impl Ctx {
    /// Puts `raw`, just written, as the value of field `name` of the shown key `key`, under the
    /// filter bar's path: the table keeps its place. False when the field isn't loaded any more.
    pub(super) fn show_edited_value(&self, window: &MainWindow, connection: &str, key: &str, name: &str, raw: String) -> bool {
        let shared = &self.shared;
        let (old, new, kept) = {
            let mut guard = shared.content.lock();
            let content = &mut *guard;
            let Some(old) = content.loaded.iter().find(|f| f.name == name).cloned().filter(|_| content.key == key) else { return false };
            let new = Arc::new(if content.is_hash() {
                Field::hash_value(name.to_string(), raw, false)
            } else {
                single_value_field(Value::String(raw), false)
            });
            replace(&mut content.loaded, &old, &new);
            let filtered = |field: &Arc<Field>| match &content.path.path {
                Some(path) => filter_field(field, path),
                None => Some((field.clone(), 1)),
            };
            let (before, after) = (filtered(&old), filtered(&new));
            if content.path.path.is_some() {
                content.path.matches -= before.map_or(0, |(_, n)| n).min(content.path.matches);
                content.path.matches += after.as_ref().map_or(0, |(_, n)| *n);
            }
            let kept = after.map(|(field, _)| field);
            match (content.current.iter().position(|f| f.name == name), &kept) {
                (Some(i), Some(field)) => content.current[i] = field.clone(),
                (Some(i), None) => drop(content.current.remove(i)),
                (None, _) => {}
            }
            let status = filter_status(content.path.path.as_ref(), content.path.matches, content.current.len());
            window.global::<KeyPanel>().set_json_filter_status(status.into());
            shared.pretty_cache.lock().forget(&std::iter::once(name.to_string()).collect());
            (old, new, kept)
        };
        if let Some(fetch) = shared.fetched.lock().get_mut(&(connection.to_string(), key.to_string())) {
            replace(&mut fetch.fields, &old, &new);
        }
        shared.suggester.forget();
        shared.table_edited.store(true, Ordering::Relaxed);
        let rows = kept.map(|field| {
            build_all_values_table(std::slice::from_ref(&field), &current_search_filter(window), &current_expanded_fields(window)).1
        });
        match rows.into_iter().flatten().next() {
            Some(row) => {
                update_row(window, name, |shown| *shown = row);
                self.show_view(window, None);
            }
            // the filter or the badges leave it out now: every row is built again
            None => self.on_search_changed(),
        }
        true
    }

    /// Reads the whole value of field `name`, left out of its page for its size, then
    /// shows it in place of its size (see `show_full_value`).
    pub(super) fn load_full_value(&self, name: &str) {
        let Some(window) = self.weak.upgrade() else { return };
        let shared = &self.shared;
        let (key, old, epoch) = {
            let content = shared.content.lock();
            let Some(old) = content.loaded.iter().find(|f| f.name == name && f.too_long.is_some()).cloned() else { return };
            (content.key.clone(), old, content.epoch)
        };
        update_row(&window, name, |row| row.loading = true);
        let connection = window.connection_id().to_string();
        let (state, asked, name, field) = (self.state.clone(), connection.clone(), KeyName::from_id(&key), old.name.clone());
        let read = async move {
            let read = explorer::hash_full_values(&state, Some(&asked), &name, std::slice::from_ref(&field)).await;
            // parsing a big value would hold up the runtime's thread
            tokio::task::spawn_blocking(move || -> Result<Option<Arc<Field>>, Error> {
                Ok(read?.into_iter().next().flatten().map(|(raw, binary)| Arc::new(Field::hash_value(field, raw, binary))))
            })
            .await
            .map_err(Error::from)
            .flatten()
        };
        let ctx = self.clone();
        crate::app::spawn(&self.rt, read, move |_, _, read| {
            ctx.show_full_value(&connection, &key, epoch, &old, read.map_err(Error::from).flatten())
        });
    }

    /// Puts a field read in full in place of `old` (the one shown by its size), unless the
    /// contents were replaced since (`epoch`): its row opens.
    fn show_full_value(&self, connection: &str, key: &str, epoch: u64, old: &Arc<Field>, read: Result<Option<Arc<Field>>, Error>) {
        let shared = &self.shared;
        let Some(window) = self.weak.upgrade().filter(|_| shared.shows(epoch)) else { return };
        let new = match read {
            Ok(Some(new)) => new,
            Ok(None) => {
                update_row(&window, &old.name, |row| row.loading = false);
                crate::toast::show(&window, &t!("This field no longer exists"));
                return;
            }
            Err(e) => {
                update_row(&window, &old.name, |row| row.loading = false);
                crate::notifications::failed(t!("Loading failed"), e.localized());
                return;
            }
        };
        if let Some(fetch) = shared.fetched.lock().get_mut(&(connection.to_string(), key.to_string())) {
            replace(&mut fetch.fields, old, &new);
        }
        {
            let mut content = shared.content.lock();
            replace(&mut content.loaded, old, &new);
            replace(&mut content.current, old, &new);
            content.changes += 1;
        }
        set_field_expanded(&window, &new.name, true);
        let (_, rows) =
            build_all_values_table(std::slice::from_ref(&new), &current_search_filter(&window), &current_expanded_fields(&window));
        match rows.into_iter().next() {
            Some(row) => update_row(&window, &new.name, |shown| *shown = row),
            // the search bar's badges no longer match it: every row is built again under them
            None => self.on_search_changed(),
        }
        self.show_view(&window, None);
    }
}
