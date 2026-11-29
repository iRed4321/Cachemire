//! Lists with arrow keys: the key tree, the table view and the search results each take the keys
//! once clicked, move a cursor with them, and open (or tick) the row it is on.

use super::*;
use crate::key_detail::tests::show_hash_table;
use crate::{KeyTree, KeyspaceRowData, TreeRowKind};
use slint::SharedString;
use slint::platform::Key;

fn press(h: &mut Harness, text: impl Into<SharedString>) {
    let text = text.into();
    h.window.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    h.window.window().dispatch_event(WindowEvent::KeyReleased { text });
    h.frame();
}

/// Presses `text` while `modifier` (Control, Shift) is held.
fn press_with(h: &mut Harness, modifier: Key, text: impl Into<SharedString>) {
    let modifier: SharedString = modifier.into();
    h.window.window().dispatch_event(WindowEvent::KeyPressed { text: modifier.clone() });
    press(h, text);
    h.window.window().dispatch_event(WindowEvent::KeyReleased { text: modifier });
}

/// What a callback was called with.
type Calls = Rc<RefCell<Vec<String>>>;

/// The calls so far, taken out.
fn take(calls: &Calls) -> Vec<String> {
    std::mem::take(&mut *calls.borrow_mut())
}

fn tree_rows(rows: &[(i32, TreeRowKind, &str)]) -> ModelRc<KeyspaceRowData> {
    let row = |&(indent, kind, name): &(i32, TreeRowKind, &str)| KeyspaceRowData {
        indent,
        kind,
        name: name.into(),
        full_name: name.into(),
        ..Default::default()
    };
    ModelRc::new(VecModel::from(rows.iter().map(row).collect::<Vec<_>>()))
}

/// The tree with `rows`, answering the arrow keys' questions as the app does; the rows opened
/// and those ticked in export mode.
fn tree(h: &Harness, rows: &[(i32, TreeRowKind, &str)]) -> (Calls, Calls) {
    let tree = h.window.global::<KeyTree>();
    tree.set_rows(tree_rows(rows));
    let weak = h.window.as_weak();
    tree.on_row_index(move |name| crate::keyspace::row_index(&weak.unwrap().global::<KeyTree>().get_rows(), &name));
    let weak = h.window.as_weak();
    tree.on_parent_row(move |index| crate::keyspace::parent_row(&weak.unwrap().global::<KeyTree>().get_rows(), index));
    let (opened, ticked) = (Rc::new(RefCell::new(Vec::new())), Rc::new(RefCell::new(Vec::new())));
    tree.on_row_clicked({
        let opened = opened.clone();
        move |name| opened.borrow_mut().push(name.to_string())
    });
    tree.on_export_row_toggled({
        let ticked = ticked.clone();
        move |name| ticked.borrow_mut().push(name.to_string())
    });
    (opened, ticked)
}

#[test]
fn the_tree_moves_with_the_arrow_keys_and_opens_the_row_on_enter() {
    use TreeRowKind::*;
    let mut h = Harness::new();
    let rows = [(0, FolderOpen, "app:"), (1, Hash, "app:a"), (1, Other, "app:b"), (0, FolderClosed, "cache:"), (0, Other, "plain")];
    let (opened, ticked) = tree(&h, &rows);
    h.frame();
    let reset = |h: &Harness| {
        h.window.set_sidebar_hidden(false);
        h.window.set_sidebar_view(crate::SidebarView::Keyspace);
        h.window.global::<KeyTree>().set_export_mode(false);
    };
    sweep(&mut h, 150..151, 40..600, 6, reset, |_| !opened.borrow().is_empty()).expect("a row of the tree");
    take(&opened);
    let opens = |h: &mut Harness, keys: &[Key], open: Key| {
        for &key in keys {
            press(h, key);
        }
        press(h, open);
        take(&opened)
    };

    assert_eq!(opens(&mut h, &[Key::Home], Key::Return), ["app:"]);
    assert_eq!(opens(&mut h, &[Key::DownArrow], Key::Return), ["app:a"]);
    assert_eq!(opens(&mut h, &[Key::DownArrow], Key::Space), ["app:b"], "Space opens too");
    assert_eq!(opens(&mut h, &[Key::LeftArrow], Key::Return), ["app:"], "Left on a key goes up to its folder");
    assert_eq!(opens(&mut h, &[], Key::LeftArrow), ["app:"], "Left on an open folder closes it");
    assert_eq!(opens(&mut h, &[Key::RightArrow], Key::Return), ["app:a"], "Right on an open folder goes in");
    assert_eq!(opens(&mut h, &[Key::End, Key::UpArrow], Key::RightArrow), ["cache:"], "Right on a closed folder opens it");
    assert_eq!(opens(&mut h, &[Key::Home, Key::UpArrow], Key::Return), ["app:"], "no row above the first");
    assert_eq!(opens(&mut h, &[Key::PageDown], Key::Return), ["plain"], "a page down stops at the last");

    // rows come above the cursor: it stays on its row, found again by name
    let mut more = vec![(0, Other, "aaa"), (0, Other, "abc")];
    more.extend(rows);
    h.window.global::<KeyTree>().set_rows(tree_rows(&more));
    h.frame();
    assert_eq!(opens(&mut h, &[], Key::Return), ["plain"]);

    h.window.global::<KeyTree>().set_export_mode(true);
    h.frame();
    press(&mut h, Key::Home);
    press(&mut h, Key::Space);
    assert_eq!((take(&opened), take(&ticked)), (vec![], vec!["aaa".to_string()]), "in export mode Space ticks the row");
}

#[test]
fn the_table_moves_from_the_clicked_row_ticks_and_opens_it_in_the_fields_view() {
    let mut h = Harness::new();
    show_hash_table(&h.window, 40, "row");
    h.settle();
    let opened = Rc::new(RefCell::new(Vec::new()));
    let panel = h.window.global::<KeyPanel>();
    panel.on_open_row_in_fields({
        let opened = opened.clone();
        move |field| opened.borrow_mut().push(field.to_string())
    });
    let field = |h: &Harness, i: usize| h.window.global::<KeyPanel>().get_table_rows().row_data(i).unwrap().field.to_string();

    // a click on a row's name cell, which gives the table the keys
    'find: for y in (150..500).step_by(8) {
        for x in (330..520).step_by(20) {
            h.click(x as f32, y as f32);
            h.frame();
            press(&mut h, Key::Return);
            if !opened.borrow().is_empty() {
                break 'find;
            }
        }
    }
    assert_eq!(take(&opened).len(), 1, "a row of the table opened on Enter");
    let selected = |h: &Harness| h.window.global::<KeyPanel>().get_table_selected_count();
    let before = selected(&h);

    press_with(&mut h, Key::Control, Key::Home);
    press(&mut h, Key::Return);
    assert_eq!(take(&opened), [field(&h, 0)], "Ctrl+Home: the first row");
    press(&mut h, Key::DownArrow);
    press(&mut h, Key::DownArrow);
    press(&mut h, Key::Return);
    assert_eq!(take(&opened), [field(&h, 2)]);
    press_with(&mut h, Key::Control, Key::End);
    press(&mut h, Key::Return);
    assert_eq!(take(&opened), [field(&h, 39)], "Ctrl+End: the last row");
    press(&mut h, Key::PageUp);
    press(&mut h, Key::Return);
    let up = take(&opened);
    assert!(up.len() == 1 && up[0] != field(&h, 39) && up[0] != field(&h, 38), "a page up: {up:?}");

    press(&mut h, Key::Space);
    assert_eq!(selected(&h), before + 1, "Space ticks the row");
    press(&mut h, Key::Space);
    assert_eq!(selected(&h), before, "and unticks it");
}

#[test]
fn the_search_results_move_from_the_clicked_hit_and_open_on_enter() {
    let mut h = Harness::new();
    h.window.global::<TabStrip>().set_tabs(ModelRc::new(VecModel::from(vec![crate::TabData {
        key: "\u{1}search:1".into(),
        active: true,
        label: "Search".into(),
        search: true,
        query: false,
    }])));
    h.window.global::<TabStrip>().set_active_is_search(true);
    let search = h.window.global::<SearchTab>();
    search.set_searched(true);
    let hits: Vec<crate::SearchRowData> = (0..60)
        .map(|i| crate::SearchRowData {
            key: crate::key_detail::search_plain_text(&format!("user:{i}"), "needle"),
            key_name: format!("user:{i}").into(),
            target_field: "bio".into(),
            ..Default::default()
        })
        .collect();
    search.set_rows(ModelRc::new(VecModel::from(hits)));
    h.settle();
    let opened = Rc::new(RefCell::new(Vec::new()));
    h.window.global::<SearchTab>().on_hit_opened({
        let opened = opened.clone();
        move |key, field| opened.borrow_mut().push(format!("{key} {field}"))
    });
    sweep(&mut h, 600..601, 120..600, 6, |_| {}, |_| !opened.borrow().is_empty()).expect("a hit");
    take(&opened);

    press(&mut h, Key::Home);
    press(&mut h, Key::Return);
    assert_eq!(take(&opened), ["user:0 bio"]);
    press(&mut h, Key::DownArrow);
    press(&mut h, Key::DownArrow);
    press(&mut h, Key::Space);
    assert_eq!(take(&opened), ["user:2 bio"], "Space opens too");
    press(&mut h, Key::End);
    press(&mut h, Key::Return);
    assert_eq!(take(&opened), ["user:59 bio"]);
    press(&mut h, Key::PageUp);
    press(&mut h, Key::Return);
    let up = take(&opened);
    assert!(up.len() == 1 && up[0] != "user:59 bio" && up[0] != "user:58 bio", "a page up: {up:?}");
}
