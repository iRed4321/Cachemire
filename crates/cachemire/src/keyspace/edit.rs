//! Writing from the tree's right-click menu: a new key (an empty hash, which Redis
//! holds once its first field is written), and renaming or deleting a key or a
//! folder (every key under it, once confirmed with their count). The tree and tabs follow.

use std::cell::RefCell;
use std::rc::Rc;

use crate::t;
use slint::ComponentHandle;

use super::search::id_matches;
use super::{DELIMITER, LeafKind, Tree, focus_key, rebuild, show_additions};
use crate::app::App;
use crate::error::Localize;
use crate::latest::{Latest, Ticket};
use crate::{FolderDeleteDialog, KeyNameAction, KeyNameDialog, KeyTree, MainWindow};
use cachemire_core::explorer::{self, FolderMove};
use cachemire_core::key_name::KeyName;

/// The folder `name` sits in (its own name for a folder), "" at the root.
fn folder_of(name: &str) -> &str {
    if name.ends_with(DELIMITER) {
        return name;
    }
    &name[..name.rfind(DELIMITER).map_or(0, |i| i + DELIMITER.len())]
}

/// Why `id` can't be a new key's name ("" when it can).
fn check_key_name(id: &str) -> String {
    if id.is_empty() {
        t!("A key needs a name").into_owned()
    } else if id.ends_with(DELIMITER) {
        t!("A key name can't end with ':'").into_owned()
    } else {
        String::new()
    }
}

/// The connection a tree action was asked on: it acts there, whichever is shown when it
/// runs, and the tree follows only while that one is still shown (`shown`).
#[derive(Clone)]
struct On {
    id: String,
    shown: Ticket,
}

impl On {
    /// The connection shown now.
    fn shown(app: &App, window: &MainWindow) -> Self {
        Self { id: window.connection_id().to_string(), shown: app.connection.current() }
    }
}

/// What the name dialog acts on: the key or folder it renames ("" while it makes a key),
/// on which connection, and a ticket per opening, so an answer only reaches its own dialog.
#[derive(Default)]
struct NameDialog {
    target: String,
    on: Option<On>,
    opened: Latest,
}

/// Opens the name dialog: for a key in `row`'s folder, or on `row` to rename it.
fn open_dialog(window: &MainWindow, action: KeyNameAction, original: &str, text: &str) {
    let dialog = window.global::<KeyNameDialog>();
    dialog.set_action(action);
    dialog.set_original(KeyName::display_id(original).as_ref().into());
    dialog.set_text(KeyName::display_id(text).as_ref().into());
    dialog.set_error("".into());
    dialog.set_busy(false);
    dialog.set_open(true);
}

/// The dialog's outcome, once back on the UI thread: closed, or left open with why. A dialog
/// closed or opened again since (`asked` superseded) is left alone; a failure is then notified.
fn finish(window: &MainWindow, asked: &Ticket, error: Option<String>) {
    let dialog = window.global::<KeyNameDialog>();
    if !asked.is_latest() || !dialog.get_open() {
        if let Some(error) = error {
            crate::notifications::failed(t!("Saving failed"), error);
        }
        return;
    }
    dialog.set_busy(false);
    match error {
        Some(error) => dialog.set_error(error.into()),
        None => dialog.set_open(false),
    }
}

/// Adds key `id` to `tree`'s index (and the search's, when it matches) and puts it on screen.
fn place(window: &MainWindow, tree: &mut Tree, id: &str, leaf: LeafKind) {
    let mut added = Vec::new();
    tree.index.place(id, leaf, &mut added);
    match tree.search.as_mut() {
        None => show_additions(window, tree, added, false),
        Some(search) if id_matches(&search.pattern, id) => {
            let mut matched = Vec::new();
            search.index.place(id, leaf, &mut matched);
            show_additions(window, tree, matched, true);
        }
        Some(_) => {}
    }
}

/// A new key `id` (an empty hash): shown in the tree, its folders opened, and its tab opened.
fn created(app: &App, window: &MainWindow, connection: &str, id: String) {
    app.key_detail.mark_new(connection, &id);
    place(window, &mut app.keyspace.0.tree.lock(), &id, LeafKind::Hash);
    focus_key(&app.keyspace.0, id.clone());
    crate::tabs::select_key(app, id);
}

/// Keys renamed on `connection`, as (old id, new id): moved in the tree, their tabs following them.
fn moved(app: &App, window: &MainWindow, connection: &str, moves: Vec<(String, String)>) {
    {
        // the indexes only, move by move: the rows are made once, from them, at the end
        let mut tree = app.keyspace.0.tree.lock();
        let mut added = Vec::new();
        for (old, new) in &moves {
            let leaf = tree.index.leaf(old).unwrap_or(LeafKind::Other);
            tree.index.remove(old);
            tree.index.place(new, leaf, &mut added);
            if let Some(search) = tree.search.as_mut() {
                search.index.remove(old);
                if id_matches(&search.pattern, new) {
                    search.index.place(new, leaf, &mut added);
                }
            }
            added.clear();
        }
        rebuild(window, &mut tree);
    }
    let selected = window.global::<KeyTree>().get_selected();
    for (old, new) in &moves {
        if app.key_detail.is_new(connection, old) {
            app.key_detail.forget_new(connection, |k| k == old);
            app.key_detail.mark_new(connection, new);
        }
        if selected.as_str() == old {
            window.global::<KeyTree>().set_selected(new.as_str().into());
        }
    }
    crate::tabs::rename_keys(app, window, &moves);
}

/// Key or folder `row` was deleted on `connection`: it leaves the tree, and its tabs close.
fn removed(app: &App, window: &MainWindow, connection: &str, row: &str) {
    let folder = row.ends_with(DELIMITER);
    let gone = |k: &str| if folder { k.starts_with(row) } else { k == row };
    {
        let mut tree = app.keyspace.0.tree.lock();
        let tree = &mut *tree;
        for index in std::iter::once(&mut tree.index).chain(tree.search.as_mut().map(|s| &mut s.index)) {
            if folder {
                index.remove_folder(row);
            } else {
                index.remove(row);
            }
        }
        rebuild(window, tree);
    }
    app.key_detail.forget_new(connection, gone);
    crate::tabs::close_keys(app, window, gone);
}

/// "Add key…": the dialog, its name starting with the folder of `row` ("" for none).
fn open_add(app: &App, window: &MainWindow, asked: &RefCell<NameDialog>, row: &str) {
    let mut asked = asked.borrow_mut();
    asked.target = String::new();
    asked.on = Some(On::shown(app, window));
    asked.opened.next();
    open_dialog(window, KeyNameAction::Add, "", folder_of(row));
}

/// "Rename…" on key or folder `row`: the dialog, holding its name.
fn open_rename(app: &App, window: &MainWindow, asked: &RefCell<NameDialog>, row: &str) {
    let mut asked = asked.borrow_mut();
    asked.target = row.to_string();
    asked.on = Some(On::shown(app, window));
    asked.opened.next();
    match row.strip_suffix(DELIMITER) {
        Some(folder) => open_dialog(window, KeyNameAction::RenameFolder, row, folder),
        None => open_dialog(window, KeyNameAction::RenameKey, row, row),
    }
}

/// The dialog's Create: once no key has the name, the key is made (in the app only).
fn submit_add(app: &App, on: On, asked: Ticket, id: String) {
    let Some(window) = app.window.upgrade() else { return };
    let problem = check_key_name(&id);
    if !problem.is_empty() {
        return finish(&window, &asked, Some(problem));
    }
    if on.shown.is_latest() && app.keyspace.0.tree.lock().index.leaf(&id).is_some() {
        return finish(&window, &asked, Some(t!("A key with this name already exists").into_owned()));
    }
    let (state, connection, name) = (app.state.clone(), on.id.clone(), KeyName::from_id(&id));
    let exists = async move { explorer::key_exists(&state, Some(&connection), &name).await };
    crate::app::spawn(&app.rt, exists, move |app, window, exists| match exists.flatten() {
        Ok(true) => finish(window, &asked, Some(t!("A key with this name already exists").into_owned())),
        Ok(false) => {
            finish(window, &asked, None);
            if on.shown.is_latest() {
                created(app, window, &on.id, id);
            }
        }
        Err(e) => finish(window, &asked, Some(t!("Creating failed: %{error}", error = e.localized()).into_owned())),
    });
}

/// The dialog's Rename on key `from`: renamed unless `to` is a key already.
fn submit_rename_key(app: &App, on: On, asked: Ticket, from: String, to: String) {
    let Some(window) = app.window.upgrade() else { return };
    let problem = check_key_name(&to);
    if !problem.is_empty() {
        return finish(&window, &asked, Some(problem));
    }
    if to == from {
        return finish(&window, &asked, None);
    }
    // a new hash isn't in Redis yet: only its name in the app changes, once no key has the new one
    if app.key_detail.is_new(&on.id, &from) {
        return rename_new_key(app, &window, on, asked, from, to);
    }
    let (state, connection, old, new) = (app.state.clone(), on.id.clone(), KeyName::from_id(&from), KeyName::from_id(&to));
    let renamed = async move { explorer::rename_key(&state, Some(&connection), &old, &new).await };
    crate::app::spawn(&app.rt, renamed, move |app, window, renamed| match renamed.flatten() {
        Ok(true) => {
            finish(window, &asked, None);
            crate::toast::show(window, &t!("Renamed"));
            if on.shown.is_latest() {
                moved(app, window, &on.id, vec![(from, to)]);
            }
        }
        Ok(false) => finish(window, &asked, Some(t!("A key with this name already exists").into_owned())),
        Err(e) => finish(window, &asked, Some(t!("Renaming failed: %{error}", error = e.localized()).into_owned())),
    });
}

/// Renames key `from`, made in the app and not in Redis yet, to `to` unless the tree or the
/// server already has a key of that name.
fn rename_new_key(app: &App, window: &MainWindow, on: On, asked: Ticket, from: String, to: String) {
    if on.shown.is_latest() && app.keyspace.0.tree.lock().index.leaf(&to).is_some() {
        return finish(window, &asked, Some(t!("A key with this name already exists").into_owned()));
    }
    let (state, connection, name) = (app.state.clone(), on.id.clone(), KeyName::from_id(&to));
    let exists = async move { explorer::key_exists(&state, Some(&connection), &name).await };
    crate::app::spawn(&app.rt, exists, move |app, window, exists| match exists.flatten() {
        Ok(true) => finish(window, &asked, Some(t!("A key with this name already exists").into_owned())),
        Ok(false) => {
            finish(window, &asked, None);
            if on.shown.is_latest() {
                moved(app, window, &on.id, vec![(from, to)]);
            }
        }
        Err(e) => finish(window, &asked, Some(t!("Renaming failed: %{error}", error = e.localized()).into_owned())),
    });
}

/// The dialog's Rename on folder `from`: every key under it moved under `to`, unless
/// one of their new names is a key already.
fn submit_rename_folder(app: &App, on: On, asked: Ticket, from: String, text: &str) {
    let Some(window) = app.window.upgrade() else { return };
    let name = text.strip_suffix(DELIMITER).unwrap_or(text);
    if name.is_empty() {
        return finish(&window, &asked, Some(t!("A folder needs a name").into_owned()));
    }
    let to = format!("{name}{DELIMITER}");
    if to == from {
        return finish(&window, &asked, None);
    }
    let (state, connection) = (app.state.clone(), on.id.clone());
    let renamed = async move { explorer::rename_folder(&state, Some(&connection), &KeyName::from_id(&from), &KeyName::from_id(&to)).await };
    crate::app::spawn(&app.rt, renamed, move |app, window, renamed| match renamed.flatten() {
        Ok(FolderMove::Moved { moves, failed }) => {
            match failed {
                None => {
                    finish(window, &asked, None);
                    crate::toast::show(window, &t!("Renamed"));
                }
                Some(e) => finish(window, &asked, Some(t!("Renaming failed: %{error}", error = e.localized()).into_owned())),
            }
            if on.shown.is_latest() {
                moved(app, window, &on.id, moves.into_iter().map(|(old, new)| (old.id(), new.id())).collect());
            }
        }
        Ok(FolderMove::Taken(key)) => {
            let taken = t!("The key %{name} already exists", name = KeyName::display_id(&key.id())).into_owned();
            finish(window, &asked, Some(taken))
        }
        Err(e) => finish(window, &asked, Some(t!("Renaming failed: %{error}", error = e.localized()).into_owned())),
    });
}

/// "Delete" on key `row` (the menu asked twice): removed from Redis.
fn delete_key(app: &App, window: &MainWindow, row: String) {
    let on = On::shown(app, window);
    if app.key_detail.is_new(&on.id, &row) {
        return removed(app, window, &on.id, &row);
    }
    let (state, connection, name) = (app.state.clone(), on.id.clone(), KeyName::from_id(&row));
    let deleted = async move { explorer::delete_key(&state, Some(&connection), &name).await };
    crate::app::spawn(&app.rt, deleted, move |app, window, deleted| match deleted.flatten() {
        Ok(()) => {
            crate::toast::show(window, &t!("Deleted"));
            if on.shown.is_latest() {
                removed(app, window, &on.id, &row);
            }
        }
        Err(e) => crate::notifications::failed(t!("Deleting failed"), e.localized()),
    });
}

/// The folder deletion being asked: the folder, the connection it is on, and the count of
/// its keys (a ticket per count, which another connection shown also stops).
#[derive(Default)]
struct FolderDeletion {
    folder: String,
    on: Option<On>,
    counting: Latest,
}

/// "Delete" on folder `row`: the dialog opens and counts the keys under it, to ask with the count.
fn ask_delete_folder(app: &App, window: &MainWindow, deletion: &Rc<RefCell<FolderDeletion>>, row: String) {
    let dialog = window.global::<FolderDeleteDialog>();
    dialog.set_folder(KeyName::display_id(&row).as_ref().into());
    dialog.set_count(0);
    dialog.set_counting(true);
    dialog.set_busy(false);
    dialog.set_error("".into());
    dialog.set_open(true);
    let on = On::shown(app, window);
    let (state, connection, name) = (app.state.clone(), on.id.clone(), KeyName::from_id(&row));
    let mut current = deletion.borrow_mut();
    let ticket = current.counting.next_within(&on.shown);
    let counted = ticket.clone().run(async move { explorer::count_keys_under(&state, Some(&connection), &name).await });
    current.folder = row;
    current.on = Some(on);
    crate::app::spawn(&app.rt, counted, move |_, window, counted| {
        let counted = match counted {
            Ok(Some(counted)) => counted,
            Ok(None) => return,
            Err(e) => Err(e),
        };
        if !ticket.is_latest() {
            return;
        }
        let dialog = window.global::<FolderDeleteDialog>();
        match counted {
            Ok(count) => {
                dialog.set_count(i32::try_from(count).unwrap_or(i32::MAX));
                dialog.set_counting(false);
            }
            Err(e) => {
                dialog.set_open(false);
                crate::notifications::failed(t!("Counting failed"), e.localized());
            }
        }
    });
}

/// The dialog's Delete: every key under the folder removed from Redis, on the connection it was asked on.
fn delete_folder(app: &App, window: &MainWindow, on: On, row: String) {
    let dialog = window.global::<FolderDeleteDialog>();
    dialog.set_busy(true);
    dialog.set_error("".into());
    let (state, connection, name) = (app.state.clone(), on.id.clone(), KeyName::from_id(&row));
    let deleted = async move { explorer::delete_folder(&state, Some(&connection), &name).await };
    crate::app::spawn(&app.rt, deleted, move |app, window, deleted| {
        let dialog = window.global::<FolderDeleteDialog>();
        dialog.set_busy(false);
        match deleted.flatten() {
            Ok(count) => {
                dialog.set_open(false);
                crate::toast::show(window, &t!("%{count} keys deleted", count = count));
                if on.shown.is_latest() {
                    removed(app, window, &on.id, &row);
                }
            }
            Err(e) => dialog.set_error(t!("Deleting failed: %{error}", error = e.localized()).into_owned().into()),
        }
    });
}

/// Wires the row menu's writing entries and the name dialog.
pub(super) fn init(app: &Rc<App>, window: &MainWindow) {
    let asked: Rc<RefCell<NameDialog>> = Rc::default();
    let tree = window.global::<KeyTree>();
    tree.on_add_key_requested({
        let asked = asked.clone();
        move |row| crate::app::with(|app, window| open_add(app, window, &asked, &row))
    });
    tree.on_rename_requested({
        let asked = asked.clone();
        move |row| crate::app::with(|app, window| open_rename(app, window, &asked, &row))
    });
    let deletion: Rc<RefCell<FolderDeletion>> = Rc::default();
    tree.on_delete_requested({
        let deletion = deletion.clone();
        move |row| {
            crate::app::with(|app, window| {
                if row.ends_with(DELIMITER) {
                    ask_delete_folder(app, window, &deletion, row.to_string());
                } else {
                    delete_key(app, window, row.to_string());
                }
            })
        }
    });
    let dialog = window.global::<FolderDeleteDialog>();
    dialog.on_confirmed({
        let deletion = deletion.clone();
        move || {
            crate::app::with(|app, window| {
                let dialog = window.global::<FolderDeleteDialog>();
                let asked = deletion.borrow();
                if !dialog.get_counting()
                    && !dialog.get_busy()
                    && let Some(on) = asked.on.clone()
                {
                    delete_folder(app, window, on, asked.folder.clone());
                }
            })
        }
    });
    // (a deletion under way still ends: the dialog only stops asking)
    dialog.on_cancelled(move || {
        deletion.borrow().counting.stop();
        crate::app::with(|_, window| {
            let dialog = window.global::<FolderDeleteDialog>();
            if !dialog.get_busy() {
                dialog.set_open(false);
            }
        });
    });
    window.global::<KeyNameDialog>().on_submit({
        let app = app.clone();
        move |text| {
            let Some(window) = app.window.upgrade() else { return };
            let dialog = window.global::<KeyNameDialog>();
            if dialog.get_busy() {
                return;
            }
            let (from, on, ticket) = {
                let asked = asked.borrow();
                let Some(on) = asked.on.clone() else { return };
                (asked.target.clone(), on, asked.opened.current())
            };
            dialog.set_busy(true);
            match dialog.get_action() {
                KeyNameAction::Add => submit_add(&app, on, ticket, KeyName::from_id(&text).id()),
                KeyNameAction::RenameKey => submit_rename_key(&app, on, ticket, from, KeyName::from_id(&text).id()),
                KeyNameAction::RenameFolder => submit_rename_folder(&app, on, ticket, from, &KeyName::from_id(&text).id()),
            }
        }
    });
}
