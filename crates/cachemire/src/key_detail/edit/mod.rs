//! Editing a value: an open row's field in the value editor as JSON, YAML, XML or raw
//! text, colored as it's typed, then written back to its hash field or string key once
//! it's valid; or a new field of a hash, written once it has a name and a value; or one
//! cell of the table (`cell`), the rest of its value left as it is.

use parking_lot::Mutex;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use crate::styled_text::StyledText;
use crate::t;
use serde_json::Value;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::error::Localize;
use crate::{KeyPanel, KeyView, MainWindow, ValueEditor};
use cachemire_core::explorer::{self, Checked};
use cachemire_core::key_name::KeyName;
use cachemire_core::state::AppState;

use super::Ctx;
use super::field::Field;
use super::formats::{EditKind, ShowFormat, check, colored_lines, edit_kind_for, format_xml, format_yaml, to_yaml, yaml_document};
use super::load::LoadRequest;
use super::scroll::{current_scroll, set_field_expanded};

mod cell;
use cell::Step;

/// The text of a cell the editor opens small for: at most this many lines and characters.
const SMALL_CELL: (usize, usize) = (8, 400);

/// What the editor writes to: a key of a connection, and the hash field (`None`
/// for a string key's whole value, or a field being added: `creating`).
#[derive(Clone)]
struct EditTarget {
    connection: String,
    key: String,
    field: Option<String>,
    creating: bool,
    /// the part of the value's JSON edited, for a cell of the table (`None`: the whole value)
    cell: Option<Vec<Step>>,
    /// what the text is edited and checked as; only JSON is rewritten on save
    kind: EditKind,
    /// the text the editor opened with; saving it unchanged writes nothing
    shown: String,
    /// the value was text, shown as a JSON string: a string saved is written as its text
    as_text: bool,
    /// the value's JSON was laid out on several lines, and is written back as typed
    multiline: bool,
    /// the value as Redis held it when the editor opened (`None` for a new field): a save
    /// finding another one stops, unless it overwrites
    opened: Option<String>,
    /// what a save that found another value saw: `Some(None)` when it is gone
    seen: Arc<Mutex<Option<Option<String>>>>,
}

/// What a write did to the field the editor was open on.
enum Written {
    /// the value now in Redis
    Value(String),
    Renamed(String),
    Deleted,
    Added(String),
}

/// Why a write didn't happen: the server refused it, the value in Redis is not the one
/// the editor opened on (`None`: it is gone), or it failed.
enum WriteError {
    Refused(String),
    Changed(Option<String>),
    Failed(cachemire_core::error::Error),
}

impl From<cachemire_core::error::Error> for WriteError {
    fn from(error: cachemire_core::error::Error) -> Self {
        WriteError::Failed(error)
    }
}

/// `json` (valid JSON) laid out two spaces a level when `pretty`, on one line otherwise.
/// Strings and numbers are copied as written: unlike re-serializing, no digit or escape changes.
pub(super) fn relayout(json: &str, pretty: bool) -> String {
    let mut out = String::with_capacity(json.len() + json.len() / 2);
    let mut depth = 0usize;
    let newline = |out: &mut String, depth: usize| {
        if pretty {
            out.push('\n');
            out.extend(std::iter::repeat_n("  ", depth));
        }
    };
    let mut chars = json.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push(c);
                while let Some(c) = chars.next() {
                    out.push(c);
                    match c {
                        '\\' => out.extend(chars.next()),
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '{' | '[' => {
                out.push(c);
                while chars.next_if(|c| c.is_ascii_whitespace()).is_some() {}
                if let Some(close) = chars.next_if(|c| matches!(c, '}' | ']')) {
                    out.push(close);
                } else {
                    depth += 1;
                    newline(&mut out, depth);
                }
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                newline(&mut out, depth);
                out.push(c);
            }
            ',' => {
                out.push(c);
                newline(&mut out, depth);
            }
            ':' => out.push_str(if pretty { ": " } else { ":" }),
            c if c.is_ascii_whitespace() => {}
            c => out.push(c),
        }
    }
    out
}

/// `text` laid out as `kind` (see [`format_yaml`] and [`format_xml`]); as it is when it
/// isn't valid, or is raw text.
fn format(text: &str, kind: EditKind) -> String {
    let formatted = match kind {
        EditKind::Json => serde_json::from_str::<Value>(text).ok().map(|_| relayout(text, true)),
        EditKind::Yaml => format_yaml(text),
        EditKind::Xml => format_xml(text),
        EditKind::Text => None,
    };
    formatted.unwrap_or_else(|| text.to_string())
}

/// Makes `lines` the lines of `text`, changing only the rows between the lines they
/// start and end with alike, so the editor's line numbers aren't all made again.
fn update_lines(lines: &VecModel<SharedString>, text: &str) {
    let new: Vec<&str> = text.split('\n').collect();
    let old = lines.row_count();
    let same = |i: usize, j: usize| lines.row_data(i).is_some_and(|line| line.as_str() == new[j]);
    let head = (0..old.min(new.len())).take_while(|&i| same(i, i)).count();
    let tail = (0..(old - head).min(new.len() - head)).take_while(|&i| same(old - 1 - i, new.len() - 1 - i)).count();
    let (gone, added) = (old - head - tail, &new[head..new.len() - tail]);
    // past a few hundred rows, one reset beats moving the rest a row at a time
    if gone.max(added.len()) > 200 {
        lines.set_vec(new.into_iter().map(SharedString::from).collect::<Vec<_>>());
        return;
    }
    for (i, line) in added.iter().enumerate().take(gone) {
        lines.set_row_data(head + i, (*line).into());
    }
    for _ in added.len()..gone {
        lines.remove(head + added.len());
    }
    for (i, line) in added.iter().enumerate().skip(gone) {
        lines.insert(head + i, (*line).into());
    }
}

/// Whether `text` wrapped to `columns` characters takes at most `max_lines` lines.
fn fits(text: &str, columns: i32, max_lines: i32) -> bool {
    let columns = columns.max(1) as usize;
    let lines: usize = text.split('\n').map(|line| line.chars().count().div_ceil(columns).max(1)).sum();
    lines <= max_lines.max(0) as usize
}

/// What the editor shows of the stored value `raw` as `kind`: [`editor_view`] for JSON,
/// the value's own text otherwise.
fn view_as(raw: &str, hash: bool, kind: EditKind) -> (String, bool, bool) {
    match kind {
        EditKind::Json => editor_view(raw, hash),
        _ => (raw.replace('\r', ""), false, false),
    }
}

/// What the editor shows for the stored value `raw`: its text (pretty JSON), whether the
/// value is plain text shown as a JSON string, and whether its JSON spans several lines.
fn editor_view(raw: &str, hash: bool) -> (String, bool, bool) {
    // (a hash field is JSON when it parses; a string key only when it is an object or array)
    let json = match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(_) | Value::Array(_)) => true,
        Ok(_) => hash,
        Err(_) => false,
    };
    let text = if json { relayout(raw, true) } else { serde_json::to_string_pretty(raw).unwrap_or_default() };
    (text, !json, json && raw.contains('\n'))
}

/// The format the editor opens `field` in from the table: what its text is, plain text as it is
/// (but as a JSON string when it holds `\r`, which the editor's text drops).
fn table_format(field: &Field) -> ShowFormat {
    match field.table_value() {
        _ if field.json.is_some() => ShowFormat::Json,
        Some(_) if field.raw.trim_start().starts_with('<') => ShowFormat::Xml,
        Some(_) => ShowFormat::Yaml,
        None if field.raw.contains('\r') => ShowFormat::Json,
        None => ShowFormat::Text,
    }
}

impl Ctx {
    /// Opens the editor on a cell of the table: the one under `column` (0 is "Field") in the row of
    /// field `name`, or of its array's item `item` (-1 for none). It is the whole field under
    /// "Field", and where the cell is the whole value or isn't a part of JSON.
    fn edit_table_cell(&self, name: &str, item: i32, column: i32, target: &RefCell<Option<EditTarget>>) {
        let Some(window) = self.weak.upgrade() else { return };
        let panel = window.global::<KeyPanel>();
        if !panel.get_editable() {
            return;
        }
        let title = usize::try_from(column).ok().filter(|i| *i > 0).and_then(|i| panel.get_table_columns().row_data(i));
        let (field, path, hash) = {
            let content = self.shared.content.lock();
            let Some(field) = content.loaded.iter().find(|f| f.name == name).cloned() else { return };
            let path = title.and_then(|title| cell::cell_path(&field, content.path.path.as_ref(), usize::try_from(item).ok(), &title));
            (field, path, content.is_hash())
        };
        if field.too_long.is_some() {
            crate::toast::show(&window, &t!("This value is too big to be loaded with the others: load it in the fields view first"));
            return;
        }
        let view = path.filter(|_| !field.is_binary()).and_then(|path| Some((cell::cell_view(&field.raw, &path)?, path)));
        let Some(((text, kind), path)) = view else { return self.edit_value(name, table_format(&field), target) };
        let editor = window.global::<ValueEditor>();
        let label = cell::path_label(&path);
        editor.set_field(if hash { format!("{name}  ·  {label}") } else { label }.into());
        *target.borrow_mut() = Some(EditTarget {
            connection: window.connection_id().to_string(),
            key: panel.get_key_id().to_string(),
            field: hash.then(|| name.to_string()),
            creating: false,
            cell: Some(path),
            kind,
            shown: text.clone(),
            as_text: false,
            multiline: false,
            opened: Some(field.raw.clone()),
            seen: Arc::default(),
        });
        editor.set_is_cell(true);
        editor.set_small(text.lines().count() <= SMALL_CELL.0 && text.chars().count() <= SMALL_CELL.1);
        editor.set_creating(false);
        editor.set_key_name(panel.get_name());
        editor.set_is_field(false);
        editor.set_name(name.into());
        editor.set_kind(kind.index());
        editor.set_text(text.into());
        editor.set_error(Default::default());
        editor.set_conflict(Default::default());
        editor.set_saving(false);
        editor.set_open(true);
    }

    /// Opens the editor on field `name` of the shown key, as the kind its row's `format` gives.
    fn edit_value(&self, name: &str, format: ShowFormat, target: &RefCell<Option<EditTarget>>) {
        let Some(window) = self.weak.upgrade() else { return };
        let panel = window.global::<KeyPanel>();
        if !panel.get_editable() {
            return;
        }
        let field = self.shared.content.lock().loaded.iter().find(|f| f.name == name && f.too_long.is_none()).cloned();
        let Some(field) = field else { return };
        // what isn't UTF-8 is shown with its bytes written out: saving would write those
        if field.is_binary() {
            crate::toast::show(&window, &t!("This value isn't UTF-8 text: it can't be edited here"));
            return;
        }
        let hash = self.shared.content.lock().is_hash();
        let kind = edit_kind_for(&field, format);
        let (text, as_text, multiline) = view_as(&field.raw, hash, kind);
        *target.borrow_mut() = Some(EditTarget {
            connection: window.connection_id().to_string(),
            key: panel.get_key_id().to_string(),
            field: hash.then(|| name.to_string()),
            creating: false,
            cell: None,
            kind,
            shown: text.clone(),
            as_text,
            multiline,
            opened: Some(field.raw.clone()),
            seen: Arc::default(),
        });
        let editor = window.global::<ValueEditor>();
        editor.set_is_cell(false);
        editor.set_small(false);
        editor.set_creating(false);
        editor.set_key_name(panel.get_name());
        editor.set_field(if hash { name.into() } else { Default::default() });
        editor.set_is_field(hash);
        editor.set_name(name.into());
        editor.set_kind(kind.index());
        editor.set_text(text.into());
        editor.set_error(Default::default());
        editor.set_conflict(Default::default());
        editor.set_saving(false);
        editor.set_open(true);
    }

    /// Opens the editor on a new field of the shown hash: no name, an empty string.
    fn add_field(&self, target: &RefCell<Option<EditTarget>>) {
        let Some(window) = self.weak.upgrade() else { return };
        let panel = window.global::<KeyPanel>();
        if !panel.get_editable() || !self.shared.content.lock().is_hash() {
            return;
        }
        *target.borrow_mut() = Some(EditTarget {
            connection: window.connection_id().to_string(),
            key: panel.get_key_id().to_string(),
            field: None,
            creating: true,
            cell: None,
            kind: EditKind::Json,
            shown: String::new(),
            as_text: true,
            multiline: false,
            opened: None,
            seen: Arc::default(),
        });
        let editor = window.global::<ValueEditor>();
        editor.set_is_cell(false);
        editor.set_small(false);
        editor.set_creating(true);
        editor.set_key_name(panel.get_name());
        editor.set_field(Default::default());
        editor.set_is_field(true);
        editor.set_name(Default::default());
        editor.set_kind(EditKind::Json.index());
        editor.set_text("\"\"".into());
        editor.set_error(Default::default());
        editor.set_conflict(Default::default());
        editor.set_saving(false);
        editor.set_open(true);
    }

    /// Why the field edited can't be named `name` ("" when it can): it needs one, and
    /// not one of another field of the hash among those read.
    fn check_name(&self, name: &str, target: &RefCell<Option<EditTarget>>) -> String {
        let target = target.borrow();
        let Some(target) = target.as_ref().filter(|t| t.field.is_some() || t.creating) else { return String::new() };
        if name.is_empty() {
            return t!("A field needs a name").into_owned();
        }
        if target.field.as_deref() == Some(name) {
            return String::new();
        }
        let taken = match self.shared.fetched.lock().get(&(target.connection.clone(), target.key.clone())) {
            Some(fetch) => match &fetch.all_names {
                Some(names) => names.iter().any(|n| n == name),
                None => fetch.fields.iter().any(|f| f.name == name),
            },
            None => self.shared.content.lock().loaded.iter().any(|f| f.name == name),
        };
        if taken { t!("This hash already has a field with this name").into_owned() } else { String::new() }
    }

    /// Makes the editor take its `text` as `kind`. Text shown as a JSON string turns into
    /// that text and back; a JSON object or array turns into YAML, and such YAML into JSON:
    /// a save then writes the converted value.
    fn set_kind(&self, kind: EditKind, text: &str, target: &RefCell<Option<EditTarget>>) {
        let Some(window) = self.weak.upgrade() else { return };
        let mut target = target.borrow_mut();
        let Some(target) = target.as_mut() else { return };
        let hash = target.field.is_some() || target.creating;
        let json = serde_json::from_str::<Value>(text).ok();
        // a cell is JSON or the text of a JSON string, which each turns into the other
        if target.cell.is_some() && target.kind != kind {
            let new = match (kind, json) {
                (EditKind::Json, _) => cell::cell_json(text, target.kind),
                (_, Some(Value::String(plain))) => plain,
                _ => text.to_string(),
            };
            target.kind = kind;
            window.global::<ValueEditor>().set_kind(kind.index());
            window.global::<ValueEditor>().set_text(new.into());
            return;
        }
        // (the text as `kind`, whether it is the same value shown another way)
        let (new, same) = match (target.kind, kind, json) {
            (from, to, _) if from == to => return,
            (EditKind::Json, _, Some(Value::String(plain))) if target.as_text => (plain, true),
            (EditKind::Json, EditKind::Yaml, Some(json @ (Value::Object(_) | Value::Array(_)))) => match to_yaml(&json) {
                Some(yaml) => (yaml, false),
                None => (text.to_string(), true),
            },
            (EditKind::Yaml, EditKind::Json, None) if yaml_document(text).is_some() => {
                let json = yaml_document(text).and_then(|value| serde_json::to_string_pretty(&value).ok()).unwrap_or_default();
                (target.as_text, target.multiline) = (false, false);
                (json, false)
            }
            (_, EditKind::Json, _) => {
                let (json, as_text, multiline) = editor_view(text, hash);
                (target.as_text, target.multiline) = (as_text, multiline);
                (json, true)
            }
            _ => (text.to_string(), true),
        };
        if same && text == target.shown {
            target.shown = new.clone();
        }
        target.kind = kind;
        let editor = window.global::<ValueEditor>();
        editor.set_kind(kind.index());
        editor.set_text(new.into());
    }

    /// Writes `text` (valid as the editor's kind) to what the editor is on, as field `name` of a
    /// hash; nothing when unchanged. JSON goes on one line (as typed when it was on several), text
    /// shown as a string as that text. Unless `overwrite`, a value changed in Redis is not written over.
    fn save_value(&self, text: &str, name: &str, overwrite: bool, target: &RefCell<Option<EditTarget>>) {
        let Some(target) = target.borrow().clone() else { return };
        if !check(text, target.kind).is_empty() {
            return;
        }
        if let Some(path) = target.cell.clone() {
            return self.save_cell(text, &path, overwrite, target);
        }
        let renamed = target.field.as_deref().filter(|field| *field != name).map(|_| name.to_string());
        if !target.creating && renamed.is_none() && text == target.shown {
            if let Some(window) = self.weak.upgrade() {
                window.global::<ValueEditor>().set_open(false);
            }
            return;
        }
        // a value that was a number, boolean or null, given a string, becomes that text
        let was_scalar = target
            .opened
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .is_some_and(|value| matches!(value, Value::Number(_) | Value::Bool(_) | Value::Null));
        // the editor shows text without `\r`: a value that had Windows line ends gets them back
        let crlf = target.opened.as_deref().is_some_and(|raw| raw.contains("\r\n")) && !text.contains('\r');
        let raw = match serde_json::from_str::<Value>(text) {
            _ if target.kind != EditKind::Json && crlf => text.replace('\n', "\r\n"),
            _ if target.kind != EditKind::Json => text.to_string(),
            Ok(Value::String(text)) if target.as_text || was_scalar => text,
            _ if target.multiline => text.to_string(),
            _ => relayout(text, false),
        };
        let added = target.creating.then(|| name.to_string());
        let expected = target.opened.clone().filter(|_| !overwrite && !target.creating);
        self.run_write(target, t!("Saved").into_owned(), move |state, connection, key, field| async move {
            let connection = Some(connection.as_str());
            if let Some(name) = added {
                return match explorer::write_new_hash_field(&state, connection, &key, &name, &raw).await? {
                    true => Ok(Written::Added(name)),
                    false => Err(WriteError::Refused(t!("This hash already has a field with this name").into_owned())),
                };
            }
            let written: Result<Written, WriteError> = match (field, renamed) {
                (Some(from), Some(to)) => {
                    match explorer::rename_hash_field(&state, connection, &key, &from, &to, &raw, expected.as_deref()).await? {
                        Checked::Done => Ok(Written::Renamed(to)),
                        Checked::Taken => Err(WriteError::Refused(t!("This hash already has a field with this name").into_owned())),
                        Checked::Changed(current) => Err(WriteError::Changed(current)),
                    }
                }
                (field, _) => match explorer::write_value(&state, connection, &key, field.as_deref(), &raw, expected.as_deref()).await? {
                    Checked::Changed(current) => Err(WriteError::Changed(current)),
                    Checked::Done | Checked::Taken => Ok(Written::Value(raw)),
                },
            };
            written
        });
    }

    /// Writes `text` as the cell at `path` of the value the editor opened on; nothing when it is the
    /// same. `overwrite` writes the cell in the value a first save found instead, so that only the
    /// cell is written over, unless the cell's row isn't there any more.
    fn save_cell(&self, text: &str, path: &[Step], overwrite: bool, target: EditTarget) {
        let Some(window) = self.weak.upgrade() else { return };
        let editor = window.global::<ValueEditor>();
        let Some(opened) = target.opened.clone() else { return };
        let new = cell::cell_json(text, target.kind);
        let seen = if overwrite { target.seen.lock().clone() } else { None };
        if seen.is_none() && cell::holds(&opened, path, &new) {
            editor.set_open(false);
            return;
        }
        // (a value gone from Redis is written whole again)
        let (base, checked) = match seen {
            Some(Some(now)) => (now, true),
            Some(None) => (opened.clone(), false),
            None => (opened.clone(), true),
        };
        let raw = cell::replace(&base, path, &new).filter(|_| cell::same_row(&opened, &base, path));
        let Some(raw) = raw else {
            editor.set_conflict(t!("This row is no longer the same in Redis: reload it.").as_ref().into());
            return;
        };
        self.run_write(target, t!("Saved").into_owned(), move |state, connection, key, field| async move {
            let expected = checked.then_some(base.as_str());
            match explorer::write_value(&state, Some(&connection), &key, field.as_deref(), &raw, expected).await? {
                Checked::Changed(current) => Err(WriteError::Changed(current)),
                Checked::Done | Checked::Taken => Ok(Written::Value(raw)),
            }
        });
    }

    /// "Reload" after a save found another value: the editor takes the value now in Redis,
    /// which becomes what a save is checked against; if it is gone, the editor closes.
    fn reload(&self, target: &RefCell<Option<EditTarget>>) {
        let Some(window) = self.weak.upgrade() else { return };
        let editor = window.global::<ValueEditor>();
        let Some(seen) = target.borrow().as_ref().and_then(|t| t.seen.lock().take()) else { return };
        editor.set_conflict(Default::default());
        editor.set_error(Default::default());
        let cell = target.borrow().as_ref().and_then(|t| Some((t.cell.clone()?, t.opened.clone()?)));
        match (seen, cell) {
            // a cell whose row moved: the table shows the value instead
            (Some(raw), Some((path, opened))) => {
                let view = cell::cell_view(&raw, &path).filter(|_| cell::same_row(&opened, &raw, &path));
                let Some((text, kind)) = view else {
                    let Some(target) = target.borrow().clone() else { return };
                    editor.set_open(false);
                    return self.show_written(&window, &target, Written::Value(raw));
                };
                if let Some(target) = target.borrow_mut().as_mut() {
                    (target.opened, target.kind) = (Some(raw), kind);
                }
                editor.set_kind(kind.index());
                editor.set_text(text.into());
            }
            (Some(raw), None) => {
                let mut target = target.borrow_mut();
                let Some(target) = target.as_mut() else { return };
                let (text, as_text, multiline) = view_as(&raw, target.field.is_some(), target.kind);
                (target.opened, target.shown, target.as_text, target.multiline) = (Some(raw), text.clone(), as_text, multiline);
                if let Some(field) = &target.field {
                    editor.set_name(field.as_str().into());
                }
                editor.set_text(text.into());
            }
            (None, _) => {
                let Some(target) = target.borrow().clone() else { return };
                editor.set_open(false);
                self.show_written(&window, &target, Written::Deleted);
            }
        }
    }

    /// Removes the hash field the editor is open on.
    fn delete_field(&self, target: &RefCell<Option<EditTarget>>) {
        let Some(target) = target.borrow().clone().filter(|t| t.field.is_some()) else { return };
        self.run_write(target, t!("Deleted").into_owned(), |state, connection, key, field| async move {
            explorer::delete_hash_field(&state, Some(&connection), &key, field.as_deref().unwrap_or_default()).await?;
            Ok(Written::Deleted)
        });
    }

    /// Runs `write` (given the state, connection, key and field) with the editor marked busy:
    /// once done, the editor closes and `done` is toasted, or it stays open with why it failed.
    fn run_write<F>(
        &self,
        target: EditTarget,
        done: String,
        write: impl FnOnce(Arc<AppState>, String, KeyName, Option<String>) -> F + Send + 'static,
    ) where
        F: Future<Output = Result<Written, WriteError>> + Send + 'static,
    {
        let Some(window) = self.weak.upgrade() else { return };
        window.global::<ValueEditor>().set_saving(true);
        window.global::<ValueEditor>().set_conflict(Default::default());
        let (connection, key, field) = (target.connection.clone(), KeyName::from_id(&target.key), target.field.clone());
        let written = write(self.state.clone(), connection, key, field);
        let ctx = self.clone();
        crate::app::spawn(&self.rt, written, move |_, window, written| {
            let editor = window.global::<ValueEditor>();
            editor.set_saving(false);
            match written.unwrap_or_else(|e| Err(WriteError::Failed(e))) {
                Ok(written) => {
                    editor.set_open(false);
                    crate::toast::show(window, &done);
                    ctx.show_written(window, &target, written);
                }
                Err(WriteError::Refused(why)) => editor.set_error(why.into()),
                Err(WriteError::Changed(current)) => {
                    let why = match (&current, &target.field) {
                        (Some(_), _) => t!("This value changed in Redis since you opened it."),
                        (None, Some(_)) => t!("This field no longer exists in Redis."),
                        (None, None) => t!("This key no longer exists in Redis."),
                    };
                    *target.seen.lock() = Some(current);
                    editor.set_conflict(why.as_ref().into());
                }
                Err(WriteError::Failed(e)) => editor.set_error(t!("Saving failed: %{error}", error = e.localized()).as_ref().into()),
            }
        });
    }

    /// After a write to `target`: what was fetched of its key is dropped, and the key is
    /// read again if it's still shown, scrolled to the field written (if it's still there).
    /// Over the table, a value written just takes its place there.
    fn show_written(&self, window: &MainWindow, target: &EditTarget, written: Written) {
        let slot = (target.connection.clone(), target.key.clone());
        let panel = window.global::<KeyPanel>();
        if let Written::Value(raw) = &written
            && panel.get_view() == KeyView::Table
            && panel.get_key_id() == target.key.as_str()
            && window.connection_id() == target.connection.as_str()
        {
            let name = target.field.clone().or_else(|| self.shared.content.lock().loaded.first().map(|f| f.name.clone()));
            if name.is_some_and(|name| self.show_edited_value(window, &slot.0, &slot.1, &name, raw.clone())) {
                return;
            }
        }
        self.shared.fetched.lock().remove(&slot);
        // a new hash is in Redis once a field is written
        self.shared.new_keys.lock().remove(&slot);
        if window.global::<KeyPanel>().get_key_id() != target.key.as_str() {
            return;
        }
        let shown = match (written, &target.field) {
            (Written::Value(_), field) => field.clone(),
            (Written::Renamed(to), from) => {
                if let Some(from) = from {
                    set_field_expanded(window, from, false);
                }
                set_field_expanded(window, &to, true);
                Some(to)
            }
            (Written::Added(name), _) => {
                set_field_expanded(window, &name, true);
                Some(name)
            }
            (Written::Deleted, from) => {
                if let Some(from) = from {
                    set_field_expanded(window, from, false);
                }
                None
            }
        };
        if let Some(field) = shown {
            let scroll = window.global::<crate::KeyScroll>();
            scroll.set_reveal_pending(true);
            scroll.set_reveal_field(field.as_str().into());
            scroll.set_reveal_index(-1);
        }
        self.load_key(LoadRequest { key: target.key.clone(), scroll: current_scroll(window), reuse: false, announce: false });
    }
}

/// Wires the value editor and the rows' edit buttons.
pub(super) fn init(window: &MainWindow, ctx: &Ctx) {
    let target: Rc<RefCell<Option<EditTarget>>> = Rc::default();
    let editor = window.global::<ValueEditor>();
    editor.on_highlight(|text, kind| StyledText::from_colored_paragraphs(colored_lines(&text, EditKind::from_index(kind))));
    editor.on_check(|text, kind| check(&text, EditKind::from_index(kind)).into());
    editor.on_kind_picked({
        let (ctx, target) = (ctx.clone(), target.clone());
        move |kind, text| ctx.set_kind(EditKind::from_index(kind), &text, &target)
    });
    editor.on_fits(|text, columns, max_lines| fits(&text, columns, max_lines));
    editor.on_sanitize(|text| if text.contains('\r') { text.replace('\r', "").into() } else { text });
    editor.on_format(|text, kind| format(&text, EditKind::from_index(kind)).into());
    let lines = Rc::new(VecModel::<SharedString>::default());
    editor.set_lines(ModelRc::from(lines.clone()));
    editor.on_text_changed(move |text| update_lines(&lines, &text));
    editor.on_check_name({
        let (ctx, target) = (ctx.clone(), target.clone());
        move |name| ctx.check_name(&name, &target).into()
    });
    editor.on_save({
        let (ctx, target) = (ctx.clone(), target.clone());
        move |text, name| ctx.save_value(&text, &name, false, &target)
    });
    editor.on_overwrite({
        let (ctx, target) = (ctx.clone(), target.clone());
        move |text, name| ctx.save_value(&text, &name, true, &target)
    });
    editor.on_reload({
        let (ctx, target) = (ctx.clone(), target.clone());
        move || ctx.reload(&target)
    });
    editor.on_delete({
        let (ctx, target) = (ctx.clone(), target.clone());
        move || ctx.delete_field(&target)
    });
    window.global::<KeyPanel>().on_add_field({
        let (ctx, target) = (ctx.clone(), target.clone());
        move || ctx.add_field(&target)
    });
    window.global::<KeyPanel>().on_edit_table_cell({
        let (ctx, target) = (ctx.clone(), target.clone());
        move |field, item, column| ctx.edit_table_cell(&field, item, column, &target)
    });
    window.global::<KeyPanel>().on_edit_value({
        let ctx = ctx.clone();
        move |field, format| ctx.edit_value(&field, ShowFormat::from_index(format), &target)
    });
}

#[cfg(test)]
mod tests;
