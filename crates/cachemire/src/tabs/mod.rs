//! Manages which keys have an open tab and which one is active. The tab bar
//! and keyspace tree both drive selection through [`select_key`].

use rustc_hash::{FxHashMap, FxHashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::app::App;
use crate::key_detail::{ScrollPos, current_expanded_fields, current_scroll, restore_expanded_fields};
use crate::redisql;
use crate::search;
use crate::t;
use crate::{
    AllValuesRowData, BadgeData, ExportPrefs, KeyPanel, KeyTree, KeyView, MainWindow, OpeningView, Preferences, SavedQueries, SearchTab,
    TabData, TabStrip,
};
use cachemire_core::key_name::KeyName;

/// Per-tab UI state outside the fetched key data: the search bar, scroll
/// position, open value-list rows. Saved/restored on tab switch; a new tab
/// always starts from `default()`, never the previous tab's state.
#[derive(Clone, Default)]
struct TabViewState {
    // the smart box's search badges and case-sensitivity toggle (see KeyDetail.filter-badges)
    badges: Vec<BadgeData>,
    case_sensitive: bool,
    json_filter: String,
    // which of the key panel's views the tab was left on
    view: KeyView,
    // where the key panel was scrolled to, so the tab comes back to the same place
    scroll: ScrollPos,
    // the value-list rows left open, so the tab comes back with them still open
    expanded_fields: FxHashSet<String>,
    // whether a hash's fields are listed in descending order (see KeyPanel.sort-descending)
    descending: bool,
    // the formats: the rows' (the Value header's) and the key header's exports' (see ExportPrefs)
    shown_format: i32,
    escaped: bool,
    // a field to scroll to the next time the tab is shown (a link's)
    reveal: Option<String>,
    // when the tab was last left (`None`: never shown), for `shrink_idle_tabs`
    left_at: Option<Instant>,
}

/// How long a tab stays in the background before its hash keeps only the rows around where
/// it was left, and how often the tabs are looked at.
const IDLE_BEFORE_SHRINK: Duration = Duration::from_secs(5 * 60);
const IDLE_CHECK_EVERY: Duration = Duration::from_secs(60);

/// The background tabs left alone for [`IDLE_BEFORE_SHRINK`], those of other connections
/// included: what was fetched of their hash shrinks to the rows around where they were left
/// (see `KeyDetail::shrink_idle`), unless a search or the path filter needs it all.
fn shrink_idle_tabs(app: &App, window: &MainWindow) {
    let sizes = crate::key_detail::view_sizes(window);
    let mut tabs = app.tabs.borrow_mut();
    let tabs = &mut *tabs;
    let shown = (tabs.connection.as_str(), tabs.active.as_deref());
    let parked = tabs.parked.iter_mut().map(|(connection, parked)| (connection.as_str(), &mut parked.view_state));
    for (connection, states) in std::iter::once((tabs.connection.as_str(), &mut tabs.view_state)).chain(parked) {
        for (key, state) in states.iter_mut() {
            let idle = state.left_at.is_some_and(|left| left.elapsed() >= IDLE_BEFORE_SHRINK);
            let needs_all = !state.badges.is_empty() || !state.json_filter.is_empty();
            if !idle || needs_all || special_kind(key).is_some() || (connection, Some(key.as_str())) == shown {
                continue;
            }
            let (view, open) = (state.view, &state.expanded_fields);
            app.key_detail.shrink_idle(connection, key, view, &mut state.scroll, open, sizes);
        }
    }
}

/// Where a link leads in a key: its tab, a hash's field opened and scrolled to, a filter.
pub struct LinkTarget {
    pub key: String,
    pub field: Option<String>,
    pub path: Option<String>,
}

impl TabViewState {
    /// What a new tab starts on: a key's view and the export switch as the settings say,
    /// a query's rows as a table.
    fn new(window: &MainWindow, key: &str) -> Self {
        let prefs = window.global::<Preferences>();
        let view = match prefs.get_opening_view() {
            _ if redisql::is_query_id(key) => KeyView::Table,
            OpeningView::Fields => KeyView::Fields,
            OpeningView::Table => KeyView::Table,
            OpeningView::Last => prefs.get_last_view(),
        };
        let escaped = window.global::<Preferences>().get_export_escaped();
        Self { view, shown_format: i32::from(escaped), escaped, ..Self::default() }
    }

    /// Shows what `target` leads to: its filter alone, and its field open in the list view.
    fn aim(&mut self, target: &LinkTarget) {
        self.badges.clear();
        self.json_filter = target.path.clone().unwrap_or_default();
        if let Some(field) = &target.field {
            self.view = KeyView::Fields;
            self.expanded_fields.insert(field.clone());
        }
        self.reveal.clone_from(&target.field);
    }
}

/// Which special (non-key) tab kind an id names, if any: a search tab (see
/// `search/mod.rs`) or a query tab (see `redisql/mod.rs`). Neither has a key panel of
/// its own, and each keeps its own state under its own id prefix.
enum Special {
    Search,
    Query,
}

fn special_kind(key: &str) -> Option<Special> {
    if search::is_search_id(key) {
        Some(Special::Search)
    } else if redisql::is_query_id(key) {
        Some(Special::Query)
    } else {
        None
    }
}

/// A special tab is being left: keeps its own state (see `Special`). Returns whether it is one with no
/// key panel (a search), so the caller can skip the key-panel handling that follows; a query tab
/// shows its result in the panel, whose state is kept like a key's.
fn leave_special(app: &App, window: &MainWindow, key: &str) -> bool {
    match special_kind(key) {
        Some(Special::Search) => {
            app.searches.borrow_mut().leave(window, key);
            true
        }
        Some(Special::Query) => {
            app.queries.borrow_mut().leave(window, key);
            false
        }
        None => false,
    }
}

fn forget_special(app: &App, key: &str) {
    match special_kind(key) {
        Some(Special::Search) => app.searches.borrow_mut().forget(key),
        Some(Special::Query) => app.queries.borrow_mut().forget(key),
        None => {}
    }
}

/// The tabs of a connection that isn't the current one: hidden until it is
/// switched back to.
struct ParkedTabs {
    open: Vec<String>,
    active: Option<String>,
    view_state: FxHashMap<String, TabViewState>,
}

/// The open tabs of the connection shown, and those every other one left behind.
#[derive(Default)]
pub struct Tabs {
    open: Vec<String>,
    active: Option<String>,
    view_state: FxHashMap<String, TabViewState>,
    // saved-connection id the key panel's content was last loaded under: the
    // same key name can hold something else on another server
    loaded_on: String,
    // the connection `open`/`active`/`view_state` belong to ("" while none is
    // connected), and the tabs every other connection left behind. Kept for
    // the run only, never saved.
    connection: String,
    parked: FxHashMap<String, ParkedTabs>,
    // whether the keyspace tree highlights the active tab's key (a key clicked in
    // the tree, or revealed): that highlight is always the active tab's key, so
    // this is all that needs remembering for a connection that isn't shown
    highlighted: bool,
    parked_highlights: FxHashSet<String>,
    // the next connection change drops the tabs it leaves instead of parking them
    discard_on_leave: bool,
}

impl Tabs {
    /// The connections whose tabs are parked, to be shown again when switched back to.
    pub fn parked_connections(&self) -> FxHashSet<String> {
        self.parked.keys().cloned().collect()
    }

    /// The next connection change drops the tabs of the one it leaves.
    pub fn discard_on_leave(&mut self) {
        self.discard_on_leave = true;
    }

    /// The key whose tab is active, if the active tab is a key's.
    pub fn active_key(&self) -> Option<&str> {
        self.active.as_deref().filter(|id| special_kind(id).is_none())
    }

    /// Adds `target`'s tab to those of `connection`, not the one shown, as the one it shows
    /// once switched to. `fresh` is the state the tab starts from if it isn't open there yet.
    fn park_target(&mut self, connection: &str, target: &LinkTarget, fresh: TabViewState) {
        let parked = self.parked.entry(connection.to_string()).or_insert_with(|| ParkedTabs {
            open: Vec::new(),
            active: None,
            view_state: FxHashMap::default(),
        });
        if !parked.open.contains(&target.key) {
            parked.open.push(target.key.clone());
        }
        parked.active = Some(target.key.clone());
        parked.view_state.entry(target.key.clone()).or_insert(fresh).aim(target);
        self.parked_highlights.remove(connection);
    }

    /// Keeps `open` as the tabs of `connection`, shown once it is switched to.
    pub fn park(&mut self, connection: &str, open: Vec<String>, active: Option<String>) {
        if !open.is_empty() {
            self.parked.insert(connection.to_string(), ParkedTabs { open, active, view_state: FxHashMap::default() });
        }
    }

    /// Hides the current connection's tabs and brings back those of
    /// `connection`, if it left any. `keep_previous` is false when the
    /// connection being left no longer exists (it was deleted).
    fn switch_connection(&mut self, connection: &str, keep_previous: bool) {
        if self.connection == connection {
            return;
        }
        let leaving = ParkedTabs {
            open: std::mem::take(&mut self.open),
            active: self.active.take(),
            view_state: std::mem::take(&mut self.view_state),
        };
        let was_highlighted = std::mem::take(&mut self.highlighted);
        if keep_previous && was_highlighted {
            self.parked_highlights.insert(self.connection.clone());
        }
        if keep_previous && !leaving.open.is_empty() {
            self.parked.insert(std::mem::take(&mut self.connection), leaving);
        }
        self.connection = connection.to_string();
        self.highlighted = self.parked_highlights.remove(connection);
        if let Some(back) = self.parked.remove(connection) {
            self.open = back.open;
            self.active = back.active;
            self.view_state = back.view_state;
        }
    }

    /// Closes `key`'s tab: whether it was the active one, and then the tab that is now (its left
    /// neighbour, else the first one left). `None` when it has no tab.
    fn close(&mut self, key: &str) -> Option<(bool, Option<String>)> {
        let pos = self.open.iter().position(|k| k == key)?;
        self.open.remove(pos);
        self.view_state.remove(key);
        if self.active.as_deref() != Some(key) {
            return Some((false, None));
        }
        self.active = self.open.get(pos.saturating_sub(1)).cloned();
        // the active tab changed: the tree highlight goes with the closed one
        self.highlighted = false;
        Some((true, self.active.clone()))
    }

    /// Closes every tab but `key`'s, which becomes the active one: the tabs closed, and whether
    /// it was the active one already. `None` when it has no tab.
    fn close_others(&mut self, key: &str) -> Option<(Vec<String>, bool)> {
        if !self.open.iter().any(|k| k == key) {
            return None;
        }
        let was_active = self.active.as_deref() == Some(key);
        let closed = self.open.iter().filter(|k| *k != key).cloned().collect();
        self.open.retain(|k| k == key);
        self.view_state.retain(|k, _| k == key);
        self.active = Some(key.to_string());
        if !was_active {
            // another tab became the active one: the tree highlight goes
            self.highlighted = false;
        }
        Some((closed, was_active))
    }
}

fn render(window: &MainWindow, tabs: &Tabs) {
    let rows: Vec<TabData> = tabs
        .open
        .iter()
        .map(|key| {
            let kind = special_kind(key);
            let label = match kind {
                Some(Special::Search) => t!("Search").into_owned(),
                Some(Special::Query) => t!("Query").into_owned(),
                None => KeyName::display_id(key).into_owned(),
            };
            TabData {
                key: key.as_str().into(),
                active: tabs.active.as_deref() == Some(key.as_str()),
                label: label.into(),
                search: matches!(kind, Some(Special::Search)),
                query: matches!(kind, Some(Special::Query)),
            }
        })
        .collect();
    window.global::<TabStrip>().set_active_is_search(tabs.active.as_deref().is_some_and(search::is_search_id));
    window.global::<TabStrip>().set_active_is_query(tabs.active.as_deref().is_some_and(redisql::is_query_id));
    window.global::<TabStrip>().set_tabs(ModelRc::new(VecModel::from(rows)));
    let active_index = tabs.active.as_deref().and_then(|active| tabs.open.iter().position(|k| k == active)).map(|i| i as i32).unwrap_or(-1);
    window.global::<TabStrip>().set_active_index(active_index);
    if tabs.active.is_none() {
        window.global::<KeyTree>().set_selected("".into());
    }
}

fn clear_detail_view(app: &App, window: &MainWindow) {
    app.key_detail.clear();
    window.global::<KeyPanel>().set_badge("".into());
    window.global::<KeyPanel>().set_loaded(false);
    crate::key_detail::show_key_name(window, "");
    window.global::<KeyPanel>().set_meta("".into());
    window.global::<KeyPanel>().set_all_values_field_chars(8);
    window.global::<KeyPanel>().set_all_values_rows(ModelRc::new(VecModel::from(Vec::<AllValuesRowData>::new())));
    window.global::<KeyPanel>().set_filter_badges(ModelRc::new(VecModel::from(Vec::<BadgeData>::new())));
    window.global::<KeyPanel>().set_filter_case_sensitive(false);
    window.global::<KeyPanel>().set_filter_query("".into());
    window.global::<KeyPanel>().set_filter_limit_message("".into());
    window.global::<KeyPanel>().set_json_filter("".into());
    window.global::<KeyPanel>().set_json_filter_status("".into());
    window.global::<KeyPanel>().set_json_filter_no_match(false);
    window.global::<KeyPanel>().set_json_filter_error("".into());
    window.global::<KeyPanel>().set_sort_descending(false);
    window.global::<KeyPanel>().set_view(KeyView::default());
    crate::key_detail::clear_table(window);
}

/// Reads the window's live filter state into `tabs.view_state` under `key`
/// — call this for the tab that's about to stop being active, before its
/// data on screen gets replaced by the next tab's.
fn save_view_state(app: &App, window: &MainWindow, tabs: &mut Tabs, key: &str) {
    // a search or a query tab keeps its own state (see Special)
    if leave_special(app, window, key) {
        return;
    }
    tabs.view_state.insert(
        key.to_string(),
        TabViewState {
            badges: window.global::<KeyPanel>().get_filter_badges().iter().collect(),
            case_sensitive: window.global::<KeyPanel>().get_filter_case_sensitive(),
            json_filter: window.global::<KeyPanel>().get_json_filter().to_string(),
            view: window.global::<KeyPanel>().get_view(),
            scroll: current_scroll(window),
            expanded_fields: current_expanded_fields(window),
            descending: window.global::<KeyPanel>().get_sort_descending(),
            shown_format: window.global::<ExportPrefs>().get_format(),
            escaped: window.global::<ExportPrefs>().get_header_escaped(),
            reveal: None,
            left_at: Some(Instant::now()),
        },
    );
}

/// Writes `key`'s saved state (or the default for an unvisited tab) into
/// the window, for `load_detail` to read (including, for open rows,
/// `current_expanded_fields`). Returns the scroll position it applies later.
fn restore_view_state(window: &MainWindow, tabs: &Tabs, key: &str) -> ScrollPos {
    if matches!(special_kind(key), Some(Special::Search)) {
        return ScrollPos::default();
    }
    let state = tabs.view_state.get(key).cloned().unwrap_or_else(|| TabViewState::new(window, key));
    window.global::<KeyPanel>().set_filter_badges(ModelRc::new(VecModel::from(state.badges)));
    window.global::<KeyPanel>().set_filter_case_sensitive(state.case_sensitive);
    window.global::<KeyPanel>().set_filter_query("".into());
    window.global::<KeyPanel>().set_filter_limit_message("".into());
    window.global::<KeyPanel>().set_json_filter(state.json_filter.into());
    window.global::<KeyPanel>().set_view(state.view);
    restore_expanded_fields(window, &state.expanded_fields);
    window.global::<KeyPanel>().set_sort_descending(state.descending);
    window.global::<ExportPrefs>().set_header_escaped(state.escaped);
    window.global::<ExportPrefs>().set_format(state.shown_format);
    state.scroll
}

/// Shows a tab's content in the main area: a key is loaded (or shown as it was
/// fetched), a search tab shows its box and hits, a query tab its box and result.
fn show_tab(app: &App, window: &MainWindow, key: String, scroll: ScrollPos, reuse: bool) {
    match special_kind(&key) {
        Some(Special::Search) => app.searches.borrow_mut().enter(window, &key),
        Some(Special::Query) => crate::redisql::enter(app, window, &key, scroll),
        None => {
            let reveal = app.tabs.borrow_mut().view_state.get_mut(&key).and_then(|state| state.reveal.take());
            if let Some(field) = reveal {
                reveal_field(window, field);
            }
            app.key_detail.load(key, scroll, reuse)
        }
    }
}

/// Asks the key panel to bring `field`'s row into view once it has it ("" for none).
fn reveal_field(window: &MainWindow, field: String) {
    let scroll = window.global::<crate::KeyScroll>();
    scroll.set_reveal_pending(!field.is_empty());
    scroll.set_reveal_field(field.into());
    scroll.set_reveal_index(-1);
}

/// Opens `target` on the connection shown: its key's tab opens or comes forward, with the
/// link's filter, and its field open and scrolled to. A field the key lacks only opens the key.
pub fn open_link(app: &App, window: &MainWindow, target: LinkTarget) {
    if app.tabs.borrow().active.as_deref() == Some(target.key.as_str()) {
        // the tab shown: its state is the window's, applied in place and read again
        let panel = window.global::<KeyPanel>();
        let mut state =
            TabViewState { expanded_fields: current_expanded_fields(window), view: panel.get_view(), ..TabViewState::default() };
        state.aim(&target);
        panel.set_filter_badges(ModelRc::new(VecModel::from(Vec::<BadgeData>::new())));
        panel.set_json_filter(state.json_filter.into());
        panel.set_view(state.view);
        restore_expanded_fields(window, &state.expanded_fields);
        reveal_field(window, state.reveal.unwrap_or_default());
        app.key_detail.load(target.key, ScrollPos::default(), true);
        return;
    }
    {
        let mut tabs = app.tabs.borrow_mut();
        let fresh = TabViewState::new(window, &target.key);
        tabs.view_state.entry(target.key.clone()).or_insert(fresh).aim(&target);
    }
    select_key(app, target.key);
}

/// Opens `target` once `connection`, not the one shown, is switched to: its tab waits there.
pub fn park_link(app: &App, window: &MainWindow, connection: &str, target: &LinkTarget) {
    let fresh = TabViewState::new(window, &target.key);
    app.tabs.borrow_mut().park_target(connection, target, fresh);
}

/// Makes `id`, a tab just created, the open and active one, leaving the previous
/// tab as it was; returns where it scrolls to.
fn open_new_tab(app: &App, window: &MainWindow, id: &str) -> ScrollPos {
    let mut tabs = app.tabs.borrow_mut();
    if let Some(prev) = tabs.active.clone() {
        save_view_state(app, window, &mut tabs, &prev);
    }
    tabs.open.push(id.to_string());
    tabs.active = Some(id.to_string());
    // the tree's highlight was the previous tab's key
    tabs.highlighted = false;
    window.global::<KeyTree>().set_selected("".into());
    let scroll = restore_view_state(window, &tabs, id);
    render(window, &tabs);
    scroll
}

/// Opens (or activates) the tab for a key and shows it; an already-open tab is
/// shown as fetched, not fetched again.
pub fn select_key(app: &App, key: String) {
    let Some(window) = app.window.upgrade() else { return };
    let (scroll, reuse) = {
        let mut tabs = app.tabs.borrow_mut();
        // clicking the active tab (or its key in the tree) again while
        // the key panel already shows it, loaded, has nothing to
        // fetch; a failed load has no badge, so that one is retried
        let connection_id = window.connection_id().to_string();
        let already_shown = tabs.active.as_deref() == Some(key.as_str())
            && (special_kind(&key).is_some() || (window.global::<KeyPanel>().get_loaded() && tabs.loaded_on == connection_id));
        if already_shown {
            return;
        }
        tabs.loaded_on = connection_id;
        // save the tab we're switching away from (if any) before its
        // on-screen state gets overwritten by the one we're opening
        if let Some(prev_key) = tabs.active.clone() {
            save_view_state(app, &window, &mut tabs, &prev_key);
        }
        // a tab already open comes back as it was fetched; a new one is fetched
        let reuse = tabs.open.contains(&key);
        if !reuse {
            tabs.open.push(key.clone());
        }
        tabs.active = Some(key.clone());
        let scroll = restore_view_state(&window, &tabs, &key);
        render(&window, &tabs);
        // a click in the tree has just highlighted this key; a click on a
        // tab leaves the old highlight, which is about to be removed
        tabs.highlighted = window.global::<KeyTree>().get_selected().as_str() == key;
        (scroll, reuse)
    };
    show_tab(app, &window, key, scroll, reuse);
}

/// Shows the active tab again as it was fetched, where it was: the text Rust colored
/// is made again, in the colors of the theme now in use.
pub fn repaint(app: &App, window: &MainWindow) {
    let (key, scroll) = {
        let mut tabs = app.tabs.borrow_mut();
        let Some(key) = tabs.active.clone() else { return };
        save_view_state(app, window, &mut tabs, &key);
        let scroll = restore_view_state(window, &tabs, &key);
        (key, scroll)
    };
    show_tab(app, window, key, scroll, true);
}

/// The tabs of the connection shown, in order, and the active one; the box of a
/// search or query tab shown is read into its tab first.
pub fn open_tabs(app: &App, window: &MainWindow) -> (Vec<String>, Option<String>) {
    let tabs = app.tabs.borrow();
    match tabs.active.as_deref().map(|active| (active, special_kind(active))) {
        Some((active, Some(Special::Search))) => app.searches.borrow_mut().keep_box(window, active),
        Some((active, Some(Special::Query))) => app.queries.borrow_mut().keep_box(window, active),
        _ => {}
    }
    (tabs.open.clone(), tabs.active.clone())
}

/// Keys renamed on the server, as (old id, new id): their tabs follow them, and the
/// one shown is read again under its new name.
pub fn rename_keys(app: &App, window: &MainWindow, moves: &[(String, String)]) {
    let reload = {
        let mut tabs = app.tabs.borrow_mut();
        let mut reload = None;
        for (old, new) in moves {
            let Some(pos) = tabs.open.iter().position(|k| k == old) else { continue };
            tabs.open[pos].clone_from(new);
            if let Some(state) = tabs.view_state.remove(old) {
                tabs.view_state.insert(new.clone(), state);
            }
            if tabs.active.as_deref() == Some(old.as_str()) {
                tabs.active = Some(new.clone());
                reload = Some(new.clone());
            }
            app.key_detail.forget(window.connection_id().as_str(), Some(old));
        }
        render(window, &tabs);
        reload
    };
    if let Some(key) = reload {
        app.key_detail.load(key, crate::key_detail::current_scroll(window), false);
    }
}

/// Keys deleted on the server, picked by `gone`: their tabs close.
pub fn close_keys(app: &App, window: &MainWindow, gone: impl Fn(&str) -> bool) {
    let closing: Vec<String> = app.tabs.borrow().open.iter().filter(|k| special_kind(k).is_none() && gone(k)).cloned().collect();
    for key in closing {
        on_tab_closed(app, window, key);
    }
}

/// "New search": a search tab, opened and shown.
pub fn open_search(app: &App) {
    let Some(window) = app.window.upgrade() else { return };
    let id = app.searches.borrow_mut().create(String::new());
    open_new_tab(app, &window, &id);
    app.searches.borrow_mut().enter(&window, &id);
}

/// "New query" (empty `text`), or a saved query opened from the sidebar: a new
/// Redisql tab, pre-filled but not run — the user reviews it before firing it.
pub fn open_query(app: &App, text: String) {
    let Some(window) = app.window.upgrade() else { return };
    let id = app.queries.borrow_mut().create(text);
    let scroll = open_new_tab(app, &window, &id);
    crate::redisql::enter(app, &window, &id, scroll);
}

/// Each connection has its own tabs: switching hides the ones on screen and
/// shows the new connection's (a failed connect or a delete leaves no
/// connection, so nothing shows). The key panel follows the active tab.
pub(crate) fn follow_connection(app: &App, window: &MainWindow) {
    let state = &app.state;
    let connection = window.connection_id().to_string();
    crate::redisql::saved::refresh(window, state);
    let active = {
        let mut tabs = app.tabs.borrow_mut();
        if tabs.connection == connection {
            return;
        }
        let mut scroll = ScrollPos::default();
        // what's typed in the active tab's filters goes with it
        if let Some(active) = tabs.active.clone() {
            save_view_state(app, window, &mut tabs, &active);
        }
        let discard = std::mem::take(&mut tabs.discard_on_leave);
        let still_exists = tabs.connection.is_empty() || state.connections.lock().get(&tabs.connection).is_some();
        let keep = still_exists && !discard;
        if !keep {
            app.key_detail.forget(&tabs.connection, None);
            tabs.open.iter().for_each(|id| forget_special(app, id));
        }
        tabs.switch_connection(&connection, keep);
        render(window, &tabs);
        // the tree was reloaded for this connection (which cleared its
        // highlight): bring back the one it had when it was left
        let highlighted_key = tabs.active.clone().filter(|_| tabs.highlighted);
        window.global::<KeyTree>().set_selected(highlighted_key.unwrap_or_default().into());
        if let Some(active) = tabs.active.clone() {
            tabs.loaded_on = connection;
            scroll = restore_view_state(window, &tabs, &active);
        }
        tabs.active.clone().map(|active| (active, scroll))
    };
    // (after the tabs are released: the list shows which connections have tabs parked)
    crate::connections::refresh(app, window);
    match active {
        Some((key, scroll)) => show_tab(app, window, key, scroll, true),
        None => clear_detail_view(app, window),
    }
}

fn on_tab_closed(app: &App, window: &MainWindow, key: String) {
    let Some((was_active, next_active)) = app.tabs.borrow_mut().close(&key) else { return };

    app.key_detail.forget(window.connection_id().as_str(), Some(&key));
    forget_special(app, &key);
    if was_active {
        window.global::<KeyTree>().set_selected("".into());
    }
    let is_empty = {
        let tabs = app.tabs.borrow();
        render(window, &tabs);
        tabs.open.is_empty()
    };
    if is_empty {
        clear_detail_view(app, window);
    } else if let Some(next_key) = next_active {
        let scroll = {
            let mut tabs = app.tabs.borrow_mut();
            tabs.loaded_on = window.connection_id().to_string();
            restore_view_state(window, &tabs, &next_key)
        };
        show_tab(app, window, next_key, scroll, true);
    }
}

fn on_close_other_tabs(app: &App, window: &MainWindow, key: String) {
    let needs_load = {
        let mut tabs = app.tabs.borrow_mut();
        let mut scroll = ScrollPos::default();
        let Some((closed, was_active)) = tabs.close_others(&key) else { return };
        let connection = window.connection_id();
        for closed in &closed {
            app.key_detail.forget(connection.as_str(), Some(closed));
            forget_special(app, closed);
        }
        render(window, &tabs);
        // the kept tab already shows its own content if it was the
        // active one; otherwise switch the key panel over to it
        if !was_active {
            tabs.loaded_on = window.connection_id().to_string();
            scroll = restore_view_state(window, &tabs, &key);
            window.global::<KeyTree>().set_selected("".into());
        }
        (!was_active).then_some(scroll)
    };
    if let Some(scroll) = needs_load {
        show_tab(app, window, key, scroll, true);
    }
}

/// A click on a hit of a search tab: the hit's key opens (or comes forward) with
/// the row of the hit open and scrolled to, in the list view and with no filter hiding it.
fn on_search_hit_opened(app: &App, window: &MainWindow, key: String, field: String) {
    {
        let mut tabs = app.tabs.borrow_mut();
        let view = tabs.view_state.entry(key.clone()).or_default();
        view.view = KeyView::Fields;
        view.badges.clear();
        view.json_filter.clear();
        if !field.is_empty() {
            view.expanded_fields.insert(field.clone());
        }
    }
    let scroll = window.global::<crate::KeyScroll>();
    scroll.set_reveal_pending(!field.is_empty());
    scroll.set_reveal_field(field.into());
    scroll.set_reveal_index(-1);
    select_key(app, key);
}

/// Wires the tab bar, and the buttons and links that open tabs.
pub fn init(app: &Rc<App>, window: &MainWindow) {
    let idle = slint::Timer::default();
    idle.start(slint::TimerMode::Repeated, IDLE_CHECK_EVERY, || crate::app::with(|app, window| shrink_idle_tabs(app, window)));
    std::mem::forget(idle);
    // runs `f` with the app and the window, from a callback
    fn on<A>(app: &Rc<App>, f: impl Fn(&App, &MainWindow, A) + 'static) -> impl Fn(A) + 'static {
        let app = app.clone();
        move |arg| {
            if let Some(window) = app.window.upgrade() {
                f(&app, &window, arg);
            }
        }
    }

    let new_search = on(app, |app, _, ()| open_search(app));
    window.global::<TabStrip>().on_new_search_clicked(move || new_search(()));
    let new_query = on(app, |app, _, ()| open_query(app, String::new()));
    window.global::<TabStrip>().on_new_query_clicked(move || new_query(()));
    // a saved query in the sidebar: a new tab (not reused — like "New query", always fresh)
    let saved_query = on(app, |app, _, id: String| {
        let saved = app.state.settings.lock().saved_query(&id);
        if let Some(saved) = saved {
            open_query(app, saved.text);
        }
    });
    window.global::<SavedQueries>().on_clicked(move |id| saved_query(id.to_string()));

    let selected = on(app, |app, window, key: String| {
        let switching = app.tabs.borrow().active.as_deref() != Some(key.as_str());
        select_key(app, key);
        // the tree's highlight marks the key that was clicked in the tree:
        // switching tabs takes it away (the reveal button brings it back)
        if switching {
            app.tabs.borrow_mut().highlighted = false;
            window.global::<KeyTree>().set_selected("".into());
        }
    });
    window.global::<TabStrip>().on_selected(move |key| selected(key.to_string()));

    let reveal = on(app, |app, window, ()| {
        let active = app.tabs.borrow().active.clone().filter(|key| special_kind(key).is_none());
        if let Some(key) = active {
            window.global::<KeyTree>().invoke_focus_key(key.into());
            app.tabs.borrow_mut().highlighted = true;
        }
    });
    window.global::<KeyTree>().on_reveal_active_tab(move || reveal(()));

    let reordered = on(app, |app, window, (key, new_index): (String, i32)| {
        let mut tabs = app.tabs.borrow_mut();
        if let Some(from) = tabs.open.iter().position(|k| k == &key) {
            let item = tabs.open.remove(from);
            let to = (new_index.max(0) as usize).min(tabs.open.len());
            tabs.open.insert(to, item);
        }
        render(window, &tabs);
    });
    window.global::<TabStrip>().on_reordered(move |key, new_index| reordered((key.to_string(), new_index)));

    let close_all = on(app, |app, window, ()| {
        app.key_detail.forget(window.connection_id().as_str(), None);
        let mut tabs = app.tabs.borrow_mut();
        tabs.open.iter().for_each(|id| forget_special(app, id));
        tabs.open.clear();
        tabs.active = None;
        tabs.highlighted = false;
        tabs.view_state.clear();
        render(window, &tabs);
        clear_detail_view(app, window);
    });
    window.global::<TabStrip>().on_close_all(move || close_all(()));

    let close_others = on(app, |app, window, key: String| on_close_other_tabs(app, window, key));
    window.global::<TabStrip>().on_close_others(move |key| close_others(key.to_string()));

    // Ctrl+W: closes the active tab like its × does
    let close_active = on(app, |app, window, ()| {
        let active = app.tabs.borrow().active.clone();
        if let Some(active) = active {
            window.global::<TabStrip>().invoke_closed(active.into());
        }
    });
    window.global::<TabStrip>().on_close_active(move || close_active(()));

    let closed = on(app, |app, window, key: String| on_tab_closed(app, window, key));
    window.global::<TabStrip>().on_closed(move |key| closed(key.to_string()));

    let hit_opened = on(app, |app, window, (key, field): (String, String)| on_search_hit_opened(app, window, key, field));
    window.global::<SearchTab>().on_hit_opened(move |key, field| hit_opened((key.to_string(), field.to_string())));
}

#[cfg(test)]
mod tests;
