//! One cell of the table as a part of its field's JSON: where it is in the value, its text
//! for the editor, and the value with that part alone replaced, the rest kept as written.

use std::ops::Range;

use rustc_hash::FxHashMap;
use serde_json::Value;
use serde_json::value::RawValue;

use super::relayout;
use crate::key_detail::field::Field;
use crate::key_detail::formats::EditKind;
use crate::key_detail::value_list::matched_values;
use cachemire_core::json_path::JsonPath;

/// One step down a JSON value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Key(String),
    Index(usize),
}

/// The steps from `root` to `target`, a value inside it (the same one in memory).
fn path_to(root: &Value, target: &Value) -> Option<Vec<Step>> {
    fn walk(value: &Value, target: &Value, path: &mut Vec<Step>) -> bool {
        if std::ptr::eq(value, target) {
            return true;
        }
        let mut enter = |step: Step, child: &Value| {
            path.push(step);
            let found = walk(child, target, path);
            if !found {
                path.pop();
            }
            found
        };
        match value {
            Value::Object(object) => object.iter().any(|(key, child)| enter(Step::Key(key.clone()), child)),
            Value::Array(items) => items.iter().enumerate().any(|(i, child)| enter(Step::Index(i), child)),
            _ => false,
        }
    }
    let mut path = Vec::new();
    walk(root, target, &mut path).then_some(path)
}

/// Where the cell of `column` is in `field`'s JSON, for its table row of array item `item` (if
/// any) under the filter bar's path. `None` when the cell is the whole value, or isn't in JSON.
pub(super) fn cell_path(field: &Field, filter: Option<&JsonPath>, mut item: Option<usize>, column: &str) -> Option<Vec<Step>> {
    let json = field.json.as_ref()?;
    let mut value = match filter.and_then(|path| matched_values(field, path)) {
        None => json,
        Some(matches) => match matches.as_slice() {
            [single] => single,
            several => several.get(item.take()?)?,
        },
    };
    if let (Value::Array(items), Some(i)) = (value, item) {
        value = items.get(i)?;
    }
    let mut path = path_to(json, value)?;
    if value.is_object() {
        path.push(Step::Key(column.to_string()));
    }
    (!path.is_empty()).then_some(path)
}

/// `path` as the editor's title shows it: `records[3].label`.
pub(super) fn path_label(path: &[Step]) -> String {
    let mut label = String::new();
    for step in path {
        match step {
            Step::Key(key) if label.is_empty() => label.push_str(key),
            Step::Key(key) => label.extend([".", key]),
            Step::Index(i) => label.push_str(&format!("[{i}]")),
        }
    }
    label
}

/// The bytes `path` leads to in the JSON text `raw`; `None` when nothing is there.
fn span(raw: &str, path: &[Step]) -> Option<Range<usize>> {
    let mut at: &RawValue = serde_json::from_str(raw).ok()?;
    for step in path {
        at = match step {
            Step::Key(key) => serde_json::from_str::<FxHashMap<String, &RawValue>>(at.get()).ok()?.get(key).copied()?,
            Step::Index(i) => serde_json::from_str::<Vec<&RawValue>>(at.get()).ok()?.get(*i).copied()?,
        };
    }
    let start = at.get().as_ptr() as usize - raw.as_ptr() as usize;
    Some(start..start + at.get().len())
}

/// The spaces the line holding byte `at` of `text` starts with.
fn indent_at(text: &str, at: usize) -> &str {
    let line = &text[text[..at].rfind('\n').map_or(0, |i| i + 1)..];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// The JSON text `raw` with `new` (valid JSON) where `path` leads, on several lines if what was
/// there is; a key its object doesn't have yet is added at its end. `None` when `path` leads nowhere.
pub(super) fn replace(raw: &str, path: &[Step], new: &str) -> Option<String> {
    if let Some(at) = span(raw, path) {
        let pretty = raw[at.clone()].contains('\n');
        let mut new = relayout(new, pretty);
        if pretty {
            new = new.replace('\n', &format!("\n{}", indent_at(raw, at.start)));
        }
        return Some(format!("{}{new}{}", &raw[..at.start], &raw[at.end..]));
    }
    let (Step::Key(key), parent) = path.split_last()? else { return None };
    let at = span(raw, parent)?;
    let inside = raw[at.clone()].strip_prefix('{')?.strip_suffix('}')?;
    // laid out like the entries before it
    let (lead, body) = (&inside[..inside.len() - inside.trim_start().len()], inside.trim_end());
    let colon = if lead.is_empty() { ":" } else { ": " };
    let entry = format!("{}{colon}{}", serde_json::to_string(key).ok()?, relayout(new, false));
    let object = if body.is_empty() { format!("{{{entry}}}") } else { format!("{{{body},{lead}{entry}{}}}", &inside[body.len()..]) };
    Some(format!("{}{object}{}", &raw[..at.start], &raw[at.end..]))
}

/// What the editor shows of the cell at `path` in the JSON text `raw`: a string as its text,
/// anything else as JSON, an empty text for a key not there yet. `None` when it can't be there.
pub(super) fn cell_view(raw: &str, path: &[Step]) -> Option<(String, EditKind)> {
    let Some(at) = span(raw, path) else { return replace(raw, path, "null").map(|_| (String::new(), EditKind::Text)) };
    let json = &raw[at];
    Some(match serde_json::from_str::<String>(json) {
        // (the editor's text drops `\r`: a string holding some is edited as JSON, which keeps it)
        Ok(text) if !text.contains('\r') => (text, EditKind::Text),
        _ => (relayout(json, true), EditKind::Json),
    })
}

/// The JSON a cell edited as `text` is written as: a string when it is edited as text.
pub(super) fn cell_json(text: &str, kind: EditKind) -> String {
    match kind {
        EditKind::Json => text.to_string(),
        _ => Value::String(text.to_string()).to_string(),
    }
}

/// Whether the cell at `path` of `raw` is already `new`: the same string, or the same JSON
/// but for its layout.
pub(super) fn holds(raw: &str, path: &[Step], new: &str) -> bool {
    let Some(at) = span(raw, path) else { return false };
    match (serde_json::from_str::<String>(&raw[at.clone()]), serde_json::from_str::<String>(new)) {
        (Ok(old), Ok(new)) => old == new,
        _ => relayout(&raw[at], false) == relayout(new, false),
    }
}

/// Whether `path` leads to the same row in `now` as in `before`, the cell itself aside: an array
/// item by its other content (its neighbors for a cell that is the item), anything else always.
pub(super) fn same_row(before: &str, now: &str, path: &[Step]) -> bool {
    let Some(last) = path.iter().rposition(|step| matches!(step, Step::Index(_))) else { return true };
    let row = if last + 1 == path.len() { &path[..last] } else { &path[..=last] };
    let others = |raw: &str| {
        let blank = replace(raw, path, "null")?;
        span(&blank, row).map(|at| relayout(&blank[at], false))
    };
    others(before).is_some_and(|before| others(now) == Some(before))
}
