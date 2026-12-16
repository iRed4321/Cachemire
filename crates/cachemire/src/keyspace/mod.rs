//! The `KeyspacePanel` tree: one walk of the keyspace per connection fills an index
//! of every key by folder, so opening a folder needs no scan; the rows on screen
//! take in each page the walk brings, and a search filters the index.

use crate::app::App;
use crate::error::Localize;
use crate::latest::Latest;
use crate::t;
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use slint::{ComponentHandle, Model, ModelRc, Weak};
use tokio::runtime::Handle;

use crate::{KeyTree, KeyspaceRowData, MainWindow, TreeRowKind};
use cachemire_core::key_name::KeyName;
use cachemire_core::redis_value_type::RedisValueType;
use cachemire_core::state::AppState;

mod edit;
mod index;
mod rows;
mod search;
mod selection;
mod walk;

use index::{CachedChild, Index};
use rows::TreeRows;
use search::{Search, start_search};
use selection::Selection;
use walk::{Walk, load_root};

const DELIMITER: &str = ":";

/// Folders holding search matches auto-open while the tree is under this
/// many rows; past it they arrive closed, so a broad search doesn't build a
/// huge fully-expanded tree.
const SEARCH_AUTO_EXPAND_ROWS: usize = 2000;

/// Display order for one tree level: numeric labels first (numeric order),
/// then everything else alphabetically, case-insensitively; the original
/// label breaks ties so the order is stable (see [`Node::cmp_sibling`]).
type SortKey = (u8, u128, String);

fn label_order(label: &str) -> SortKey {
    match label.parse::<u128>() {
        Ok(n) => (0, n, String::new()),
        Err(_) => (1, 0, label.to_lowercase()),
    }
}

/// What a leaf key's glyph depends on; the tree only tells hashes and lists
/// apart from everything else, so that's all that's kept of the Redis type.
#[derive(Clone, Copy, PartialEq)]
enum LeafKind {
    Hash,
    List,
    Other,
}

impl From<&RedisValueType> for LeafKind {
    fn from(value_type: &RedisValueType) -> Self {
        match value_type {
            RedisValueType::Hash => LeafKind::Hash,
            RedisValueType::List => LeafKind::List,
            RedisValueType::String
            | RedisValueType::Set
            | RedisValueType::Zset
            | RedisValueType::Stream
            | RedisValueType::Missing
            | RedisValueType::Other(_) => LeafKind::Other,
        }
    }
}

struct Node {
    indent: i32,
    is_folder: bool,
    expanded: bool,
    leaf: LeafKind,
    full_name: String,
    // where this row's own name starts in `full_name`: what comes before is
    // the folder path it sits under, so the label is never stored twice
    label_start: usize,
    order: SortKey,
    // direct children this folder is known to have: None until it has been
    // scanned at least once, then kept (and shown) even while collapsed
    child_count: Option<usize>,
    // export mode's box (see `Selection::check_of`)
    checked: i32,
}

impl Node {
    fn new(indent: i32, full_name: String, label_start: usize, is_folder: bool, leaf: LeafKind, child_count: Option<usize>) -> Self {
        let mut node = Self {
            indent,
            is_folder,
            expanded: false,
            leaf,
            full_name,
            label_start,
            order: (0, 0, String::new()),
            child_count,
            checked: 0,
        };
        node.order = label_order(node.label());
        node
    }

    fn folder(indent: i32, full_name: String, label_start: usize, child_count: Option<usize>) -> Self {
        Self::new(indent, full_name, label_start, true, LeafKind::Other, child_count)
    }

    fn key(indent: i32, full_name: String, label_start: usize, leaf: LeafKind) -> Self {
        Self::new(indent, full_name, label_start, false, leaf, None)
    }

    /// The name shown in the row: a folder's without its trailing delimiter.
    fn label(&self) -> &str {
        self.full_name[self.label_start..].trim_end_matches(DELIMITER)
    }

    fn kind(&self) -> TreeRowKind {
        if self.is_folder {
            if self.expanded { TreeRowKind::FolderOpen } else { TreeRowKind::FolderClosed }
        } else {
            match self.leaf {
                LeafKind::Hash => TreeRowKind::Hash,
                LeafKind::List => TreeRowKind::List,
                LeafKind::Other => TreeRowKind::Other,
            }
        }
    }

    /// Sibling order: folders first, then by [`label_order`].
    fn cmp_sibling(&self, other: &Node) -> std::cmp::Ordering {
        other.is_folder.cmp(&self.is_folder).then_with(|| self.order.cmp(&other.order)).then_with(|| self.label().cmp(other.label()))
    }

    fn row_data(&self) -> KeyspaceRowData {
        KeyspaceRowData {
            indent: self.indent,
            kind: self.kind(),
            name: KeyName::display_id(self.label()).as_ref().into(),
            count: self.child_count.map(|n| n.to_string()).unwrap_or_default().into(),
            full_name: self.full_name.as_str().into(),
            loading: false,
            checked: self.checked,
        }
    }
}

struct Tree {
    nodes: Vec<Node>,
    /// every key the walk has found
    index: Index,
    walk: Walk,
    // key the tree is opening its way towards, while browsing (see
    // [`advance_reveal`]); None once its row is on screen
    pending_reveal: Option<String>,
    // Some while the tree shows search results instead of the browse listing
    search: Option<Search>,
    // folders a refresh found expanded and wants back open once their row exists
    // again, shallowest first (see `load_root` and `continue_pending_expand`)
    pending_expand: Vec<String>,
    // what export mode has ticked
    export: Selection,
    // the connection the tree shows ("" for none), and the folders each one
    // left open when another was connected, reopened when it comes back
    connection: String,
    parked_folders: FxHashMap<String, Vec<String>>,
}

impl Tree {
    /// The index the rows come from: the search's while there is one.
    fn shown(&self) -> &Index {
        self.search.as_ref().map_or(&self.index, |s| &s.index)
    }

    /// The folders open in the browse listing (none while a search is shown).
    fn open_folders(&self) -> Vec<String> {
        if self.search.is_some() {
            return Vec::new();
        }
        self.nodes.iter().filter(|n| n.is_folder && n.expanded).map(|n| n.full_name.clone()).collect()
    }
}

/// Plain data only (no Slint handles), so the walk's task can hold it; mutation
/// still only happens on the UI thread, in what `crate::app::later` runs
/// (see [`with_model`] for the row model itself).
type SharedTree = Arc<Mutex<Tree>>;

/// The panel's row model, as installed by `init`.
fn with_model(window: &MainWindow, f: impl FnOnce(&TreeRows)) {
    let rows = window.global::<KeyTree>().get_rows();
    if let Some(model) = rows.as_any().downcast_ref::<TreeRows>() {
        f(model);
    }
}

fn refresh_row(window: &MainWindow, tree: &Tree, pos: usize) {
    with_model(window, |model| model.set_row_data(pos, tree.nodes[pos].row_data()));
}

fn position_of(tree: &Tree, full_name: &str) -> Option<usize> {
    tree.nodes.iter().position(|n| n.full_name == full_name)
}

/// Index one past the last node of `pos`'s subtree (its descendants are the
/// contiguous run of deeper-indented nodes that follows it).
fn subtree_end(tree: &Tree, pos: usize) -> usize {
    let indent = tree.nodes[pos].indent;
    let mut end = pos + 1;
    while end < tree.nodes.len() && tree.nodes[end].indent > indent {
        end += 1;
    }
    end
}

/// Merges `new` into `parent`'s direct children (`None` = root), keeping
/// [`Node::cmp_sibling`] order: one pass over the parent's rows, whatever the
/// number added. Drops duplicates.
fn merge_children(window: &MainWindow, tree: &mut Tree, parent: Option<usize>, mut new: Vec<Node>) {
    if new.is_empty() {
        return;
    }
    new.sort_by(|a, b| a.cmp_sibling(b));

    let (parent_indent, start, end) = match parent {
        Some(p) => (tree.nodes[p].indent, p + 1, subtree_end(tree, p)),
        None => (-1, 0, tree.nodes.len()),
    };
    let child_indent = parent_indent + 1;
    let mut old = tree.nodes.drain(start..end).collect::<Vec<_>>().into_iter().peekable();
    let mut merged = Vec::with_capacity(old.len() + new.len());
    let (mut positions, mut rows) = (Vec::new(), Vec::new());
    for mut node in new {
        // past the siblings (and their subtrees) that sort before `node`
        let mut duplicate = false;
        while let Some(existing) = old.peek() {
            if existing.indent == child_indent {
                match existing.cmp_sibling(&node) {
                    std::cmp::Ordering::Greater => break,
                    std::cmp::Ordering::Equal if existing.full_name == node.full_name => {
                        duplicate = true;
                        break;
                    }
                    _ => {}
                }
            }
            merged.extend(old.next());
        }
        if duplicate {
            continue;
        }
        node.checked = tree.export.check_of(&node.full_name, node.is_folder);
        positions.push(start + merged.len());
        rows.push(node.row_data());
        merged.push(node);
    }
    merged.extend(old);
    tree.nodes.splice(start..start, merged);
    let inserted = positions.len();
    with_model(window, |model| model.insert_at(&positions, rows));

    if let Some(p) = parent
        && inserted > 0
    {
        let node = &mut tree.nodes[p];
        node.child_count = Some(node.child_count.unwrap_or(0) + inserted);
        refresh_row(window, tree, p);
    }
}

/// Nodes (all folders closed) for `children`, each folder with its count in `index`.
fn nodes_from_children(index: &Index, indent: i32, children: &[CachedChild]) -> Vec<Node> {
    children
        .iter()
        .map(|c| {
            if c.is_folder {
                Node::folder(indent, c.full_name.clone(), c.label_start, index.count(&c.full_name))
            } else {
                Node::key(indent, c.full_name.clone(), c.label_start, c.leaf)
            }
        })
        .collect()
}

fn collapse(window: &MainWindow, tree: &mut Tree, pos: usize) {
    let end = subtree_end(tree, pos);
    with_model(window, |model| model.remove_range(pos + 1..end));
    tree.nodes.drain(pos + 1..end);
    tree.nodes[pos].expanded = false;
    refresh_row(window, tree, pos);
}

/// Puts the children just added to the shown index on screen: merged under a
/// folder that is open (the root always is), a count update for a closed one.
/// With `auto_expand`, new folders open while the tree is small (search results).
fn show_additions(window: &MainWindow, tree: &mut Tree, added: Vec<(String, CachedChild)>, auto_expand: bool) {
    let mut by_parent: FxHashMap<String, Vec<CachedChild>> = FxHashMap::default();
    for (parent, child) in added {
        by_parent.entry(parent).or_default().push(child);
    }
    // shallowest first, so a folder is in place before its own children
    let mut parents: Vec<(String, Vec<CachedChild>)> = by_parent.into_iter().collect();
    parents.sort_by(|(a, _), (b, _)| a.matches(DELIMITER).count().cmp(&b.matches(DELIMITER).count()).then_with(|| a.cmp(b)));
    // the folders' rows by name, made again once rows have moved
    let mut folders: Option<FxHashMap<String, usize>> = None;
    for (parent, children) in parents {
        let parent_pos = if parent.is_empty() {
            None
        } else {
            let folders = folders.get_or_insert_with(|| {
                tree.nodes.iter().enumerate().filter(|(_, n)| n.is_folder).map(|(pos, n)| (n.full_name.clone(), pos)).collect()
            });
            match folders.get(&parent) {
                Some(&pos) => Some(pos),
                None => continue, // inside a folder that isn't shown
            }
        };
        if let Some(pos) = parent_pos
            && !tree.nodes[pos].expanded
        {
            tree.nodes[pos].child_count = tree.shown().count(&parent);
            refresh_row(window, tree, pos);
            continue;
        }
        let indent = parent_pos.map_or(0, |p| tree.nodes[p].indent + 1);
        let mut nodes = nodes_from_children(tree.shown(), indent, &children);
        if auto_expand && tree.nodes.len() + nodes.len() < SEARCH_AUTO_EXPAND_ROWS {
            for node in nodes.iter_mut().filter(|n| n.is_folder) {
                node.expanded = true;
                // re-derived from the inserts that follow (all its children so
                // far are among these additions: the folder itself is new)
                node.child_count = Some(0);
            }
        }
        merge_children(window, tree, parent_pos, nodes);
        folders = None;
    }
}

#[derive(Clone)]
struct ScanContext {
    weak: Weak<MainWindow>,
    state: Arc<AppState>,
    rt: Handle,
    tree: SharedTree,
    // a ticket per walk: a newer walk, or another connection shown, stops it and drops
    // its queued pages, so a reload can't splice stale keys into the new index
    walk: Latest,
    // the connection shown (`App::connection`), whose work the walk is part of
    connection: Latest,
    // set to stop the export under way
    export_cancel: Arc<AtomicBool>,
}

/// Opens the folder at `pos` with the children the shown index knows; those the
/// walk finds later join in as they come.
fn expand(window: &MainWindow, tree: &mut Tree, pos: usize) {
    tree.nodes[pos].expanded = true;
    let indent = tree.nodes[pos].indent + 1;
    let children = tree.shown().children(&tree.nodes[pos].full_name);
    let nodes = nodes_from_children(tree.shown(), indent, &children);
    // child_count is re-derived from the inserts, so reset it first
    tree.nodes[pos].child_count = Some(0);
    merge_children(window, tree, Some(pos), nodes);
    refresh_row(window, tree, pos);
}

/// Builds the rows anew from the shown index (after keys left it), the folders
/// that were open, and still exist, opened again.
fn rebuild(window: &MainWindow, tree: &mut Tree) {
    let mut open: Vec<String> = tree.nodes.iter().filter(|n| n.is_folder && n.expanded).map(|n| n.full_name.clone()).collect();
    open.sort_by_key(|name| name.matches(DELIMITER).count());
    tree.nodes.clear();
    with_model(window, |model| model.set_vec(Vec::new()));
    let nodes = nodes_from_children(tree.shown(), 0, &tree.shown().children(""));
    merge_children(window, tree, None, nodes);
    for name in open {
        if let Some(pos) = position_of(tree, &name) {
            expand(window, tree, pos);
        }
    }
    walk::show_footer(window, tree);
    if tree.export.on {
        selection::refresh(window, tree);
    }
}

/// The folders `key` lives under, shallowest first: `a:b:c` yields `a:`, `a:b:`.
fn ancestor_folders(key: &str) -> Vec<String> {
    key.match_indices(DELIMITER).map(|(i, _)| key[..i + DELIMITER.len()].to_string()).collect()
}

fn scroll_to_row(window: &MainWindow, row: Option<usize>) {
    window.global::<KeyTree>().set_scroll_row(row.map_or(-1, |pos| pos as i32));
    window.global::<KeyTree>().set_scroll_tick(window.global::<KeyTree>().get_scroll_tick().wrapping_add(1));
}

/// Walks `tree.pending_reveal`'s folder path, opening folders until its row
/// exists, then scrolls to it. A folder the walk hasn't found yet stops it; it
/// goes on with the next page (see [`continue_reveal`]).
fn advance_reveal(window: &MainWindow, tree: &mut Tree) {
    while let Some(target) = tree.pending_reveal.clone() {
        if let Some(pos) = position_of(tree, &target) {
            tree.pending_reveal = None;
            scroll_to_row(window, Some(pos));
            return;
        }
        let closed = ancestor_folders(&target)
            .into_iter()
            .map(|folder| position_of(tree, &folder))
            .find(|pos| pos.is_none_or(|p| !tree.nodes[p].expanded));
        match closed {
            // opened, so deeper rows exist now: look again
            Some(Some(pos)) => expand(window, tree, pos),
            // a folder with no row yet, or every folder open and no row for the
            // key: the walk may bring it in later
            _ => return,
        }
    }
}

fn continue_reveal(ctx: &ScanContext) {
    let Some(window) = ctx.weak.upgrade() else { return };
    advance_reveal(&window, &mut ctx.tree.lock());
}

/// Re-opens the `pending_expand` folders that now have a row; a folder whose
/// parent hasn't appeared yet stays queued for the next page.
fn continue_pending_expand(ctx: &ScanContext) {
    let Some(window) = ctx.weak.upgrade() else { return };
    let mut tree = ctx.tree.lock();
    for name in std::mem::take(&mut tree.pending_expand) {
        match position_of(&tree, &name) {
            Some(pos) if !tree.nodes[pos].expanded => expand(&window, &mut tree, pos),
            Some(_) => {}
            None => tree.pending_expand.push(name),
        }
    }
}

/// Selects `full_name`'s row and brings it into view (the "show active tab's
/// key" button): while browsing, opens folders until its row exists; during a
/// search the tree is left as-is, and the key lights up if present.
fn focus_key(ctx: &ScanContext, full_name: String) {
    let Some(window) = ctx.weak.upgrade() else { return };
    window.global::<KeyTree>().set_selected(full_name.clone().into());

    let mut tree = ctx.tree.lock();
    if tree.search.is_some() {
        let row = position_of(&tree, &full_name);
        scroll_to_row(&window, row);
        return;
    }
    tree.pending_reveal = Some(full_name);
    advance_reveal(&window, &mut tree);
}

fn on_row_clicked(app: &App, full_name: String) {
    let ctx = &app.keyspace.0;
    let Some(window) = ctx.weak.upgrade() else { return };
    window.global::<KeyTree>().set_selected(full_name.clone().into());

    if !full_name.ends_with(DELIMITER) {
        crate::tabs::select_key(app, full_name);
        return;
    }
    let mut tree = ctx.tree.lock();
    let Some(pos) = position_of(&tree, &full_name) else { return }; // e.g. a refresh raced the click
    if tree.nodes[pos].expanded {
        collapse(&window, &mut tree, pos);
    } else {
        expand(&window, &mut tree, pos);
    }
}

/// The keyspace tree: what it shows, and the walk filling it.
pub struct Keyspace(ScanContext);

impl Keyspace {
    /// An empty tree; nothing is connected at startup, so it is only filled by
    /// [`reload`], once the user connects.
    pub fn new(window: &MainWindow, state: Arc<AppState>, rt: Handle, connection: Latest) -> Self {
        // one persistent model, mutated incrementally (insert/remove/set_row_data)
        // so a batch of new rows never rebuilds the rows already on screen
        window.global::<KeyTree>().set_rows(ModelRc::new(TreeRows::default()));
        let tree = Tree {
            nodes: Vec::new(),
            index: Index::default(),
            walk: Walk::default(),
            pending_reveal: None,
            search: None,
            pending_expand: Vec::new(),
            export: Selection::default(),
            connection: String::new(),
            parked_folders: FxHashMap::default(),
        };
        Self(ScanContext {
            weak: window.as_weak(),
            state,
            rt,
            tree: Arc::new(Mutex::new(tree)),
            walk: Latest::default(),
            connection,
            export_cancel: Arc::new(AtomicBool::new(false)),
        })
    }
}

/// Connecting (possibly to a different server): the keyspace is walked anew, and
/// any search belonged to the previous one, so the box is cleared with the tree.
/// The folders open are kept for the connection left, and its own come back open.
/// Selects key `full_name` in the tree and brings its row into view (see `focus_key`).
pub fn reveal(app: &App, full_name: String) {
    focus_key(&app.keyspace.0, full_name);
}

pub fn reload(app: &App) {
    let ctx = &app.keyspace.0;
    let Some(window) = ctx.weak.upgrade() else { return };
    window.global::<KeyTree>().set_search_text("".into());
    let connection = window.connection_id().to_string();
    selection::reset(ctx);
    let reopen = {
        let mut tree = ctx.tree.lock();
        let leaving = std::mem::replace(&mut tree.connection, connection.clone());
        // no connection left (a disconnect, a delete): its folders go with its tabs
        if !leaving.is_empty() && !connection.is_empty() {
            let open = tree.open_folders();
            tree.parked_folders.insert(leaving, open);
        }
        tree.parked_folders.remove(&connection).unwrap_or_default()
    };
    load_root(ctx, false, reopen);
}

/// The folders open in the tree of the connection shown.
pub fn open_folders(app: &App) -> Vec<String> {
    app.keyspace.0.tree.lock().open_folders()
}

/// Keeps `folders` as those `connection` reopens once it is connected.
pub fn park_folders(app: &App, connection: &str, folders: Vec<String>) {
    app.keyspace.0.tree.lock().parked_folders.insert(connection.to_string(), folders);
}

/// Drops what is kept of a connection that was deleted.
pub fn forget(app: &App, connection: &str) {
    app.keyspace.0.tree.lock().parked_folders.remove(connection);
}

/// The row of `rows` whose full name is `name`, -1 for none.
pub(crate) fn row_index(rows: &ModelRc<KeyspaceRowData>, name: &str) -> i32 {
    rows.iter().position(|row| row.full_name == name).map_or(-1, |i| i as i32)
}

/// The folder row holding row `index`: the nearest one above it that is less indented, -1 for none.
pub(crate) fn parent_row(rows: &ModelRc<KeyspaceRowData>, index: i32) -> i32 {
    let Some(indent) = usize::try_from(index).ok().and_then(|i| rows.row_data(i)).map(|row| row.indent) else { return -1 };
    (0..index.max(0) as usize).rev().find(|&i| rows.row_data(i).is_some_and(|row| row.indent < indent)).map_or(-1, |i| i as i32)
}

/// Wires the tree's rows, its search box and its refresh button.
pub fn init(app: &Rc<App>, window: &MainWindow) {
    selection::init(app, window);
    edit::init(app, window);
    let tree = window.global::<KeyTree>();
    let weak = window.as_weak();
    tree.on_row_index(move |name| weak.upgrade().map_or(-1, |w| row_index(&w.global::<KeyTree>().get_rows(), &name)));
    let weak = window.as_weak();
    tree.on_parent_row(move |index| weak.upgrade().map_or(-1, |w| parent_row(&w.global::<KeyTree>().get_rows(), index)));
    window.global::<KeyTree>().on_row_clicked({
        let app = app.clone();
        move |full_name| on_row_clicked(&app, full_name.to_string())
    });
    window.global::<KeyTree>().on_focus_key({
        let app = app.clone();
        move |full_name| focus_key(&app.keyspace.0, full_name.to_string())
    });
    // the row menu's Copy: the key's name (a folder's prefix), as the tree shows it
    window.global::<KeyTree>().on_copy_requested(|name| {
        crate::app::with(|_, window| match crate::value_actions::copy_to_clipboard(&KeyName::display_id(&name)) {
            Ok(()) => crate::toast::show_copied(window),
            Err(e) => crate::notifications::failed(t!("Copying failed"), e.localized()),
        })
    });
    window.global::<KeyTree>().on_search_submitted({
        let app = app.clone();
        move |text| start_search(&app.keyspace.0, text.to_string())
    });
    // the refresh button or its shortcut: a new walk, any search shown found again on it,
    // and the active key tab fetched again
    window.global::<KeyTree>().on_refresh_requested({
        let app = app.clone();
        move || {
            let ctx = &app.keyspace.0;
            let Some(window) = ctx.weak.upgrade() else { return };
            crate::connections::connect_active_then(&window, ctx.state.clone(), &ctx.rt, || {
                crate::app::with(|app, _| {
                    let ctx = &app.keyspace.0;
                    let reopen = ctx.tree.lock().open_folders();
                    load_root(ctx, true, reopen);
                    if app.tabs.borrow().active_key().is_some() {
                        app.key_detail.refresh();
                    }
                });
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{KeyspaceRowData, LeafKind, Node, TreeRowKind, ancestor_folders, label_order, parent_row, row_index};
    use slint::{ModelRc, VecModel};
    use std::cmp::Ordering;

    #[test]
    fn numeric_labels_first_in_numeric_order_then_alpha_case_insensitive() {
        let mut labels = vec!["b", "10", "A", "2", "c", "1", "abc"];
        labels.sort_by_cached_key(|l| label_order(l));
        assert_eq!(labels, vec!["1", "2", "10", "A", "abc", "b", "c"]);
    }

    #[test]
    fn a_key_reveals_through_every_folder_above_it_shallowest_first() {
        assert_eq!(ancestor_folders("app:users:42:name"), vec!["app:", "app:users:", "app:users:42:"]);
        assert_eq!(ancestor_folders("plain-key"), Vec::<String>::new());
    }

    #[test]
    fn a_row_derives_its_label_from_the_full_name() {
        let folder = Node::folder(1, "app:users:".into(), 4, None);
        assert_eq!(folder.label(), "users");
        let key = Node::key(2, "app:users:42".into(), 10, LeafKind::Hash);
        assert_eq!(key.label(), "42");
        assert_eq!(key.kind(), TreeRowKind::Hash);
        assert_eq!(Node::key(0, "plain".into(), 0, LeafKind::Other).label(), "plain");
    }

    #[test]
    fn siblings_sort_folders_first_then_by_label_with_case_as_the_last_tie_break() {
        let folder = Node::folder(0, "z:".into(), 0, None);
        let key = |name: &str| Node::key(0, name.into(), 0, LeafKind::Other);
        assert_eq!(folder.cmp_sibling(&key("a")), Ordering::Less);
        assert_eq!(key("10").cmp_sibling(&key("9")), Ordering::Greater);
        assert_eq!(key("B").cmp_sibling(&key("b")), Ordering::Less);
        assert_eq!(key("b").cmp_sibling(&key("b")), Ordering::Equal);
    }

    /// Tree rows of `(indent, full name)`.
    fn tree_rows(rows: &[(i32, &str)]) -> ModelRc<KeyspaceRowData> {
        let row =
            |&(indent, name): &(i32, &str)| KeyspaceRowData { indent, full_name: name.into(), name: name.into(), ..Default::default() };
        ModelRc::new(VecModel::from(rows.iter().map(row).collect::<Vec<_>>()))
    }

    #[test]
    fn the_arrow_keys_find_a_row_by_name_and_the_folder_above_it() {
        let rows = tree_rows(&[(0, "app:"), (1, "app:users:"), (2, "app:users:1"), (1, "app:config"), (0, "plain")]);
        assert_eq!(row_index(&rows, "app:config"), 3);
        assert_eq!(row_index(&rows, "gone"), -1);
        assert_eq!(parent_row(&rows, 2), 1, "the nearest folder above, less indented");
        assert_eq!(parent_row(&rows, 3), 0, "past a deeper sibling");
        assert_eq!(parent_row(&rows, 0), -1);
        assert_eq!(parent_row(&rows, 4), -1, "a key at the top has none");
        assert_eq!((parent_row(&rows, -1), parent_row(&rows, 9)), (-1, -1));
    }
}
