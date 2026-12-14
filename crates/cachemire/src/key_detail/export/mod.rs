//! Open/download/copy: one row's own field, the table's ticked rows, or every
//! field of the key — each built off the UI thread, then opened, saved or
//! copied.

use parking_lot::Mutex;
use std::borrow::Cow;
use std::sync::Arc;

use crate::t;
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;
use slint::{Model, Weak};
use tokio::runtime::Handle;
use tokio::task::JoinError;

use crate::error::Localize;
use crate::value_actions::sanitize_filename;
use crate::{ExportFormat, ExportTarget, KeyPanel, MainWindow};
use cachemire_core::error::{Error, NotFound};
use cachemire_core::explorer;
use cachemire_core::json_path::JsonPath;
use cachemire_core::key_name::KeyName;
use cachemire_core::redis_value_type::RedisValueType;
use cachemire_core::state::AppState;
use slint::ComponentHandle;

use super::edit::relayout;
use super::field::{Field, FieldValue, Fields, build_fields, single_value_field};
use super::formats::{ShowFormat, shown_text};
use super::search_filter::SearchFilter;
use super::table::{selected_rows_json, table_cell_copy_text, table_cell_left_out, table_csv, table_fields, table_sort};
use super::value_list::filter_fields;
use super::{Ctx, FetchedCache, FetchedKey, PanelContent};

/// A field's value as JSON text, pretty (two spaces a level) or compact: a JSON value laid out
/// from its own text, so its numbers keep every digit as written; other text as a JSON string.
fn json_text(field: &Field, pretty: bool) -> String {
    match field.value() {
        FieldValue::Json(_) => relayout(&field.raw, pretty),
        FieldValue::Text(text) => serde_json::to_string(text).unwrap_or_default(),
    }
}

/// A field's value as pretty (indented) JSON.
pub(super) fn pretty_json(field: &Field) -> String {
    json_text(field, true)
}

/// A field's compact JSON, re-escaped as a JSON string literal.
pub(super) fn escaped_json(field: &Field) -> String {
    serde_json::to_string(&json_text(field, false)).unwrap_or_default()
}

/// The whole key as one JSON array (`[{"field": ..., "value": ...}]`) for the key
/// header's export pill; `escaped` gives it compact, as a JSON string literal.
fn all_fields_json(fields: &[Arc<Field>], escaped: bool) -> String {
    let name = |field: &Field| serde_json::to_string(&field.name).unwrap_or_default();
    if escaped {
        let entries: Vec<String> = fields.iter().map(|f| format!("{{\"field\":{},\"value\":{}}}", name(f), json_text(f, false))).collect();
        return serde_json::to_string(&format!("[{}]", entries.join(","))).unwrap_or_default();
    }
    if fields.is_empty() {
        return "[]".to_string();
    }
    let entries: Vec<String> = fields
        .iter()
        .map(|f| format!("  {{\n    \"field\": {},\n    \"value\": {}\n  }}", name(f), json_text(f, true).replace('\n', "\n    ")))
        .collect();
    format!("[\n{}\n]", entries.join(",\n"))
}

/// Copies to the clipboard and raises the window's transient "Copied" toast
/// so every copy pill in the UI gives the same visible confirmation. Fine to
/// call from any thread.
fn copy_text(text: &str) {
    match crate::value_actions::copy_to_clipboard(text) {
        Ok(()) => crate::app::later(|_, window| crate::toast::show_copied(window)),
        Err(e) => show_failure(t!("Copying failed"), e.localized()),
    }
}

/// Notifies that `what` failed, and why, once the event loop gets to it.
fn show_failure(what: Cow<'static, str>, error: String) {
    crate::app::later(move |_, _| crate::notifications::failed(what, error));
}

/// What a step of an export run on a blocking thread gave; its panic is logged and
/// notified as `what` failing.
fn finished<T>(joined: Result<T, JoinError>, what: Cow<'static, str>) -> Option<T> {
    joined
        .map_err(|e| {
            tracing::error!("an export step failed: {e}");
            show_failure(what, Error::from(e).localized());
        })
        .ok()
}

/// What to do with an export's text once it's built.
enum ExportAction {
    Open(&'static str),
    Download(String),
    Copy,
}

impl ExportAction {
    /// What its failure is notified as.
    fn failed(&self) -> Cow<'static, str> {
        match self {
            ExportAction::Open(_) => t!("Opening failed"),
            ExportAction::Download(_) => t!("Saving failed"),
            ExportAction::Copy => t!("Copying failed"),
        }
    }
}

/// `fields` with the full values `read` (by name) in place of those left out for
/// their size; a field gone from the server since stays empty.
fn with_full_values(fields: Fields, read: Vec<(String, Option<String>)>) -> Fields {
    let mut read: FxHashMap<String, String> = read.into_iter().filter_map(|(name, value)| Some((name, value?))).collect();
    if read.is_empty() {
        return fields;
    }
    fields
        .into_iter()
        .map(|field| match field.too_long.and_then(|_| read.remove(&field.name)) {
            Some(raw) => {
                let json = serde_json::from_str(&raw).ok();
                Arc::new(Field::new(field.name.clone(), raw, json))
            }
            None => field,
        })
        .collect()
}

/// What an export is built from: the fields loaded, or the key read whole from the server
/// and narrowed by the applied path, if any.
enum Source {
    Loaded(Fields),
    Whole(Option<JsonPath>),
}

/// `key` read whole from `connection` as the panel's fields, narrowed by `path`; `None` if it
/// couldn't be read, which is notified, as is a key cut at the entries an export reads.
async fn whole_key(state: &AppState, connection: &str, key: &str, path: Option<JsonPath>) -> Option<Fields> {
    let exported = match explorer::read_key_for_export(state, Some(connection), &KeyName::from_id(key)).await {
        Ok(Some(exported)) => exported,
        Ok(None) => {
            show_failure(t!("Loading failed"), Error::from(NotFound::Key).localized());
            return None;
        }
        Err(e) => {
            show_failure(t!("Loading failed"), e.localized());
            return None;
        }
    };
    if exported.truncated {
        crate::app::later(|_, _| {
            let text = t!("The export holds the first %{n} entries of the key.", n = explorer::EXPORT_MAX_ITEMS);
            crate::notifications::show(crate::notifications::Notice::new(t!("Export cut short"), text));
        });
    }
    let built = tokio::task::spawn_blocking(move || {
        let fields = match (exported.key_type, exported.value) {
            (RedisValueType::Hash, Value::Object(map)) => {
                let names: Vec<String> = map.keys().cloned().collect();
                build_fields(Value::Object(map), FxHashMap::default(), &FxHashSet::default(), &names)
            }
            (_, value) => vec![Arc::new(single_value_field(value, false))],
        };
        filter_fields(&fields, path.as_ref()).0
    });
    finished(built.await, t!("Loading failed"))
}

/// Builds an export's text from `source` (narrowed by `search` to the table's) as shown and
/// with the values of `key` left out for their size read in full, on a blocking thread, then
/// opens, saves or copies it. A download asks where to save first.
fn run_export(
    exporter: &Exporter,
    key: String,
    source: Source,
    search: Option<SearchFilter>,
    action: ExportAction,
    build: impl FnOnce(&[Arc<Field>], Fields) -> String + Send + 'static,
) {
    let weak = exporter.weak.clone();
    let state = exporter.state.clone();
    let connection = weak.upgrade().map(|window| window.connection_id().to_string()).unwrap_or_default();
    exporter.rt.spawn(async move {
        let save_to = match &action {
            ExportAction::Download(filename) => match rfd::AsyncFileDialog::new().set_file_name(filename).save_file().await {
                Some(file) => Some(file.path().to_path_buf()),
                None => return,
            },
            _ => None,
        };
        let fields = match source {
            Source::Loaded(fields) => fields,
            Source::Whole(path) => match whole_key(&state, &connection, &key, path).await {
                Some(fields) => fields,
                None => return,
            },
        };
        let fields = match search {
            Some(filter) => match finished(tokio::task::spawn_blocking(move || table_fields(&fields, &filter)).await, action.failed()) {
                Some(fields) => fields,
                None => return,
            },
            None => fields,
        };
        let unread: Vec<String> = fields.iter().filter(|f| f.too_long.is_some()).map(|f| f.name.clone()).collect();
        let Some(read) = read_in_full(&state, &connection, &key, unread).await else { return };
        let failed = action.failed();
        let done = tokio::task::spawn_blocking(move || {
            let text = build(&fields, with_full_values(fields.clone(), read));
            match (action, save_to) {
                (ExportAction::Open(extension), _) => {
                    if let Err(e) = crate::value_actions::open_in_external_editor(&text, extension) {
                        show_failure(t!("Opening failed"), e.localized());
                    }
                }
                (ExportAction::Download(_), Some(path)) => {
                    if let Err(e) = std::fs::write(&path, text) {
                        show_failure(t!("Saving failed"), e.to_string());
                    }
                }
                (ExportAction::Download(_), None) => {}
                (ExportAction::Copy, _) => copy_text(&text),
            }
        });
        finished(done.await, failed);
    });
}

/// The values of `key`'s fields named `unread` read in full from `connection`, by name
/// (`None` for one gone since); `None` if reading them failed, which is toasted.
async fn read_in_full(state: &AppState, connection: &str, key: &str, unread: Vec<String>) -> Option<Vec<(String, Option<String>)>> {
    if unread.is_empty() {
        return Some(Vec::new());
    }
    match explorer::hash_full_values(state, Some(connection), &KeyName::from_id(key), &unread).await {
        Ok(values) => Some(unread.into_iter().zip(values.into_iter().map(|value| value.map(|(text, _)| text))).collect()),
        Err(e) => {
            show_failure(t!("Loading failed"), e.localized());
            None
        }
    }
}

/// What the open/download/copy pills act on: the loaded fields and the key
/// they came from. A row pill and the whole-key pill differ only in which
/// text they build and where it goes.
#[derive(Clone)]
struct Exporter {
    rt: Handle,
    weak: Weak<MainWindow>,
    state: Arc<AppState>,
    content: Arc<Mutex<PanelContent>>,
    fetched: FetchedCache,
}

impl Exporter {
    /// Whether the fields loaded for `key` are the whole key, so an export needs no read.
    fn holds_all(&self, key: &str) -> bool {
        let connection = self.weak.upgrade().map(|window| window.connection_id().to_string()).unwrap_or_default();
        self.fetched.lock().get(&(connection, key.to_string())).is_some_and(FetchedKey::holds_all)
    }

    /// The fields shown, the search bar's badges that narrow them to the table's rows
    /// (see [`table_fields`]), and their key.
    fn table_source(&self) -> (Fields, SearchFilter, String) {
        let content = self.content.lock();
        (content.current.clone(), content.search.clone(), content.key.clone())
    }

    /// Exports one row's own field as the text it shows in `format`. `action` gets the
    /// field's file-name-safe name to build a download name from.
    fn field(&self, name: &str, format: ShowFormat, action: impl FnOnce(String) -> ExportAction) {
        let (field, key) = {
            let content = self.content.lock();
            let Some(field) = content.field(name) else { return };
            (field, content.key.clone())
        };
        let action = action(sanitize_filename(&field.name));
        run_export(self, key, Source::Loaded(vec![field]), None, action, move |_, fields| {
            fields.first().map(|field| shown_text(field, format)).unwrap_or_default()
        });
    }

    /// The indices of the table's ticked rows, in table order.
    fn selected_rows(&self) -> Vec<usize> {
        let Some(window) = self.weak.upgrade() else { return Vec::new() };
        window.global::<KeyPanel>().get_table_selected().iter().enumerate().filter(|(_, on)| *on).map(|(i, _)| i).collect()
    }

    /// The selected table rows as one JSON array, in `format` (pretty, or that
    /// array's compact text as a JSON string), then opened, saved or copied.
    fn selection(&self, format: ExportFormat, target: ExportTarget) {
        let indices = self.selected_rows();
        if indices.is_empty() {
            return;
        }
        let (fields, search, key) = self.table_source();
        let sort = self.weak.upgrade().and_then(|window| table_sort(&window));
        let stem = sanitize_filename(&key);
        let escaped = format == ExportFormat::Escaped;
        let action = match target {
            ExportTarget::Open => ExportAction::Open(if escaped { "txt" } else { "json" }),
            ExportTarget::Download => ExportAction::Download(format!("{stem}.selection.{}", if escaped { "escaped.txt" } else { "json" })),
            ExportTarget::Copy => ExportAction::Copy,
        };
        run_export(self, key, Source::Loaded(fields), Some(search), action, move |shown, full| {
            let rows = selected_rows_json(shown, &full, &indices, sort);
            if escaped {
                serde_json::to_string(&serde_json::to_string(&rows).unwrap_or_default()).unwrap_or_default()
            } else {
                serde_json::to_string_pretty(&rows).unwrap_or_default()
            }
        });
    }

    /// Copies the table's cell at `row` and `column` (0 is "Field") whole, off the UI thread,
    /// laid out again from the fields the table was built from; a value left out for its size
    /// that the cell needs is read in full first (that one only).
    fn table_cell(&self, row: usize, column: usize) {
        let (fields, search, key) = self.table_source();
        let sort = self.weak.upgrade().and_then(|window| table_sort(&window));
        let state = self.state.clone();
        let connection = self.weak.upgrade().map(|window| window.connection_id().to_string()).unwrap_or_default();
        self.rt.spawn(async move {
            let picked = tokio::task::spawn_blocking({
                let sort = sort.clone();
                move || {
                    let fields = table_fields(&fields, &search);
                    let unread = table_cell_left_out(&fields, row, column, sort);
                    (fields, unread)
                }
            });
            let Some((fields, unread)) = finished(picked.await, t!("Copying failed")) else { return };
            let Some(read) = read_in_full(&state, &connection, &key, unread.into_iter().collect()).await else { return };
            let copied = tokio::task::spawn_blocking(move || {
                let full = with_full_values(fields.clone(), read);
                if let Some(text) = table_cell_copy_text(&fields, &full, row, column, sort).filter(|text| !text.is_empty()) {
                    copy_text(&text);
                }
            });
            finished(copied.await, t!("Copying failed"));
        });
    }

    /// Saves the table the filter leaves as a CSV file: the ticked rows when there are any,
    /// else every row of the key read whole.
    fn table_csv(&self) {
        let (fields, search, key) = self.table_source();
        if fields.is_empty() {
            return;
        }
        let stem = sanitize_filename(&key);
        let indices = self.selected_rows();
        let sort = self.weak.upgrade().and_then(|window| table_sort(&window));
        let (filename, source) = if !indices.is_empty() {
            (format!("{stem}.selection.csv"), Source::Loaded(fields))
        } else if self.holds_all(&key) {
            (format!("{stem}.csv"), Source::Loaded(fields))
        } else {
            (format!("{stem}.csv"), Source::Whole(self.content.lock().path.path.clone()))
        };
        run_export(self, key, source, Some(search), ExportAction::Download(filename), move |shown, full| {
            table_csv(shown, &full, (!indices.is_empty()).then_some(indices.as_slice()), sort)
        });
    }

    /// Exports every field of the key: those loaded when they are all of it, else the key read
    /// whole from the server.
    fn all_fields(&self, format: ExportFormat, target: ExportTarget) {
        let (loaded, key) = {
            let content = self.content.lock();
            (content.loaded.clone(), content.key.clone())
        };
        if loaded.is_empty() {
            return;
        }
        let source = if self.holds_all(&key) { Source::Loaded(loaded) } else { Source::Whole(None) };
        let stem = sanitize_filename(&key);
        let escaped = format == ExportFormat::Escaped;
        let action = match target {
            ExportTarget::Open => ExportAction::Open(if escaped { "txt" } else { "json" }),
            ExportTarget::Download => ExportAction::Download(format!("{stem}.{}", if escaped { "escaped.txt" } else { "json" })),
            ExportTarget::Copy => ExportAction::Copy,
        };
        run_export(self, key, source, None, action, move |_, fields| all_fields_json(&fields, escaped));
    }
}

/// Wires the KeyPanel's open/download/copy callbacks: one row's own field, the
/// table's ticked rows or CSV, every field of the key, and the copy buttons.
pub(super) fn init(window: &MainWindow, ctx: &Ctx) {
    let exporter = Exporter {
        rt: ctx.rt.clone(),
        weak: ctx.weak.clone(),
        state: ctx.state.clone(),
        content: ctx.shared.content.clone(),
        fetched: ctx.shared.fetched.clone(),
    };
    let panel = window.global::<KeyPanel>();

    panel.on_open_value({
        let exporter = exporter.clone();
        move |name, format| {
            let format = ShowFormat::from_index(format);
            exporter.field(&name, format, |_| ExportAction::Open(format.extension()))
        }
    });
    panel.on_copy_value({
        let exporter = exporter.clone();
        move |name, format| exporter.field(&name, ShowFormat::from_index(format), |_| ExportAction::Copy)
    });
    panel.on_download_value({
        let exporter = exporter.clone();
        move |name, format| {
            let format = ShowFormat::from_index(format);
            let extension = if format == ShowFormat::Escaped { "escaped.txt" } else { format.extension() };
            exporter.field(&name, format, |stem| ExportAction::Download(format!("{stem}.{extension}")))
        }
    });
    panel.on_export_selection({
        let exporter = exporter.clone();
        move |format, target| exporter.selection(format, target)
    });
    panel.on_copy_table_cell({
        let exporter = exporter.clone();
        move |row, column| {
            if let (Ok(row), Ok(column)) = (usize::try_from(row), usize::try_from(column)) {
                exporter.table_cell(row, column);
            }
        }
    });
    panel.on_export_table_csv({
        let exporter = exporter.clone();
        move || exporter.table_csv()
    });
    panel.on_export_all_fields(move |format, target| exporter.all_fields(format, target));

    // Right-click → "Copy": the text comes straight from the
    // StyledText's own `selected-text` (same plain text Ctrl+C would copy).
    panel.on_copy_selection(move |text| {
        if !text.is_empty() {
            copy_text(&text);
        }
    });

    // header copy button: the full key name of whatever's loaded. The button is
    // only shown once a key is loaded, but guard anyway so the placeholder text
    // can't end up on the clipboard.
    panel.on_copy_key_name({
        let weak = ctx.weak.clone();
        move || {
            let Some(window) = weak.upgrade() else { return };
            if !window.global::<KeyPanel>().get_loaded() {
                return;
            }
            copy_text(&window.global::<KeyPanel>().get_name());
        }
    });
}

#[cfg(test)]
mod tests;
