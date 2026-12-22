# UI architecture

The window is written in [Slint](https://slint.dev) (`crates/cachemire/ui/`), the Rust side only
glues it to the core: each feature has an `init` function that attaches callbacks to a Slint
*global*, and pushes results back by setting properties and models. There is no business logic in
this crate; see [architecture](crate::wiki::architecture) for the layers and
[runtime](crate::wiki::runtime) for threads.

## Where to look

- `ui/main.slint`: the root `MainWindow`, layout, overlays, global shortcuts, zoom, toast, hover hint.
- `ui/components/notifications.slint`: the notifications at the bottom right, under the dialogs, each kept until
  dismissed, with an optional link and button; one without a button also leaves after 5 s without the pointer
  on it (a `Timer` in `NotificationCard`). [`crate::notifications`] shows them (`show` returns an id for
  `dismiss`, `failed` titles a failure with its reason), opens their link and runs their button. A dismissed
  one is marked `leaving`: it slides out to the right, fading, then is taken out of the model.
- `ui/globals.slint`: one global per feature (state + callbacks Rust answers).
- `ui/components/*.slint`: the widgets and dialogs; `types.slint` holds the shared enums and structs,
  `theme.slint` the `Theme` global.
- `build.rs`: compiles the UI.
- `src/theme/mod.rs`: the themes and syntax themes; sets the `Theme` colors and keeps `paint()`.
- `src/main.rs`: includes the generated code (`mod ui`), calls every `init`.
- [`crate::app`]: the `App` struct, [`app::with`](crate::app::with) / [`app::later`](crate::app::later).
- [`crate::styled_text`], [`crate::toast`], [`crate::shortcuts`], [`crate::table_text`],
  [`crate::server_stats`], [`crate::value_actions`]: small cross-cutting UI helpers.
- `.claude/skills/add-ui-dialog/SKILL.md`: the recipe for adding a screen (summarised at the end).

## 1. Compilation: `build.rs` and `mod ui`

`build.rs` does one thing (and, on Windows, embeds the icon and version info).

1. `slint_build::compile_with_config("ui/main.slint", ..)` with
   - `EmbedResourcesKind::EmbedFiles`: fonts and images are embedded in the executable;
   - `with_bundled_translations("../../resources/lang")`: the `.po` files are compiled in, so
     `@tr(...)` strings switch language at run time (see [i18n](crate::wiki::i18n));
   - `DefaultTranslationContext::None`: no context is added to `@tr`.

Rust code that paints text itself (syntax colors in `key_detail/color.rs`, highlight colors in
`key_detail/highlight`, the query box in `redisql/highlight`) reads its colors from
[`theme::paint`](crate::theme::paint). Rule from the crate's `CLAUDE.md`: never hard-code `#rrggbb`
outside `theme.slint` and `src/theme/`.

In `main.rs`, the Slint output lives in a private `mod ui { slint::include_modules!(); }` re-exported
with `pub(crate) use ui::*`, so every module writes `crate::MainWindow`, `crate::KeyPanel`,
`crate::KeyView`... (with a lint `allow` for the generated `unwrap`/`todo`). `MainWindow` gets one
hand-written method, `connection_id()`, reading `ConnectionState.view.connection_id`.

## 2. Slint structure

```text
main.slint            MainWindow  (root, overlays, shortcuts, zoom, toast, hint)
  |-- globals.slint   ConnectionState, ConnectionEditor, AwsAccount, About, Preferences,
  |                   Shortcuts, KeyTree, SavedQueries, TabStrip, SearchTab, QueryTab, KeyPanel
  |-- components/
        theme.slint       Theme (colors, fonts, zoom, px()/pt(), metrics) + bundled fonts
        types.slint       enums and row/form structs shared with Rust
        widgets.slint     Hint, IconButton, FloatingCard, scrollbars, WheelScroller, resize handles...
        icons.slint       one Icon* component per glyph (drawn with Path)
        title-bar.slint   TitleBar (connection pill, AWS buttons, window buttons), its details and menu
        keyspace-panel    KeyspacePanel (tree + saved queries)
        content-header    TabBar and the three context menus
        key-detail*.slint KeyDetail and its parts (rows, table, values, widgets, types)
        search-panel      SearchPanel   (global search tab)
        query-panel       QueryEditor / QueryToolbar / ResultTabs (Redisql tab)
        settings.slint    SettingsModal
        *-dialog(s).slint small modals (see section 6)
```

### 2.1 Components by file

| File | What it holds |
|---|---|
| `main.slint` | `MainWindow`: title-bar, sidebar + resize handle, tab card, dropdowns and context menus, hover hint, toast, all modals |
| `globals.slint` | the feature globals (table below) and the `ConnectionView` struct |
| `components/theme.slint` | `Theme` global: colors, fonts, zoom, metrics |
| `components/types.slint` | enums (`ConnectionStatus`, `TreeRowKind`, `KeyView`, `SearchScope`, `ProfileTint`, `ShortcutAction`...) and structs (`KeyspaceRowData`, `TabData`, `SearchRowData`...) |
| `components/widgets.slint` | `Hint` global, `IconButton`, `CheckBox`, `FloatingCard`, `PastePopup`/`TextMenuPopup`, `VScrollBar`/`HScrollBar`, `EdgeFade`, `WheelScroller`, `HResizeHandle`/`VResizeHandle`, `ModalButton`, `SegmentedToggle`... |
| `components/icons.slint` | ~40 `Icon*` components |
| `components/title-bar.slint` | the custom title bar (the window has `no-frame: true`) |
| `components/connection-picker.slint` | `ConnectionDropdown` (the connection list), `ProfileChip`, `ConnectionModal` (the connection form), SSH fields |
| `components/cloud-picker.slint`, `cloud-settings.slint` | AWS profile dropdown; the cloud account dialog (`CloudSettings` global) |
| `components/connection-transfer.slint` | import/export of saved connections (`ConnectionTransfer` global) |
| `components/keyspace-panel.slint` | `KeyspacePanel`: tree, search box, export mode bar, saved queries |
| `components/content-header.slint` | `TabBar` (drag to reorder) and `TabContextMenu`, `SelectionContextMenu`, `RowContextMenu` |
| `components/key-detail.slint` | `KeyDetail`: header, smart box, view switcher, the two views |
| `components/key-detail-row.slint`, `-values`, `-table`, `-widgets`, `-types` | rows of the value list, the list itself, the table, `SmartBox`/`ViewSwitcher`/menus, `KeyScroll` + `ExportPrefs` globals and row structs |
| `components/search-panel.slint` | `SearchPanel` (global search tab) |
| `components/query-panel.slint` | `QueryEditor`, `QueryToolbar`, `ResultTabs` (Redisql) |
| `components/value-editor.slint` | `ValueEditor` global + `ValueEditorModal` |
| `components/key-name-dialog`, `folder-delete-dialog`, `secrets-dialogs`, `host-key-dialog` | the small modals |
| `components/settings.slint` | `SettingsModal` (all settings pages, SSH and connection profiles) |

### 2.2 The globals and who answers them

A global is the contract between a Slint area and a Rust module: `in-out` properties hold state,
`callback`s are what the UI asks, `pure callback`s are synchronous questions (their Rust handler must
be quick). Components read and write globals directly; `main.slint` mostly forwards component events
to them.

| Global | Feature | Answered by (Rust) |
|---|---|---|
| `ConnectionState` | connection in use (`ConnectionView`), saved and cloud connection lists, memory, read-only | [`crate::connections`], `crate::connections::connect`, [`crate::server_stats`] (sets `memory`) |
| `ConnectionEditor` | the connection form | [`crate::connections`], [`crate::connections::profiles`] |
| `AwsAccount` | cloud account status, profiles | [`crate::cloud`] |
| `CloudSettings`, `ConnectionTransfer` (declared in their component file) | cloud dialog; connection import/export | [`crate::cloud::settings`], [`crate::connections::transfer`] |
| `About` | version, update check | [`crate::updates`] |
| `Preferences` | settings window, SSH and connection profiles, search depth | [`crate::settings`], [`crate::connections::profiles`] |
| `Shortcuts` | the keys of the app's actions | [`crate::shortcuts`] |
| `KeyTree` | keyspace tree rows, footer, export mode, add/rename/delete | [`crate::keyspace`] |
| `SavedQueries` | saved Redisql queries in the sidebar | [`crate::redisql::saved`] (list), [`crate::tabs`] (opens one) |
| `TabStrip` | open tabs, active tab and its kind | [`crate::tabs`] |
| `SearchTab` | the global search tab shown | [`crate::search`] |
| `QueryTab` | the Redisql tab shown | [`crate::redisql`] |
| `KeyPanel` | the key panel (list/table, smart box, export, editing) | [`crate::key_detail`] and its submodules |
| `KeyScroll`, `ExportPrefs` (in `key-detail-types.slint`) | scroll positions and open rows; export format switches | `key_detail::scroll`, [`crate::tabs`] (saves them per tab), [`crate::settings`] |
| `ValueEditor`, `KeyNameDialog`, `FolderDeleteDialog` | edit modals | `key_detail::edit`, `keyspace::edit` |
| `KeyringDialog`, `SecretsPrompt`, `HostKeyDialog` | secret and SSH-trust prompts | [`crate::keyring_dialogs`], [`crate::host_key_dialog`] |
| `ClusterBrowser` (declared in its component file) | "Find Redis" in a Kubernetes cluster | [`crate::cluster_browser`] |
| `Notifications` (declared in its component file) | the notifications stacked in a corner: text, link, button | [`crate::notifications`] |
| `ScopeColor`, `Formats` (in `key-detail-widgets.slint`) | the smart box's scope colors; the names of the "Show as" formats | Slint-only (`key_detail::formats` follows the order of `Formats.names`) |
| `Theme` | design tokens, zoom, profile tint | zoom is Slint-only; the tint is set from [`crate::connections::profiles`] |
| `Hint` | the hover tooltip | Slint-only (components raise it, `main.slint` draws it) |

`MainWindow` itself has a few root callbacks answered in `main.rs`: `request-drag-window`,
`request-toggle-maximize`, `clipboard-has-text` (the right-click "Paste" row), and `show-toast`
(a public function Rust invokes).

## 3. The theme

`Theme` (in `theme.slint`) is the single source of design tokens.

- **Colors**: backgrounds (`bg-*`), borders, text levels, accents. They are `in` properties that
  [`theme::apply`](crate::theme::apply) sets (the values in the file are the default theme's): a theme
  (`theme::COMBOS`) is four colors, background, text, accent and highlight, and `derive` works out the
  rest: surfaces and borders are the background with some text mixed in, dimmer texts the reverse,
  selections the accent over the background, status colors (red, green...) fixed hues made readable, each
  swapped for a spare hue when it would be taken for the accent, the highlight or another one.
  A syntax theme (`theme::SYNTAXES`) gives the token colors of [`Paint`](crate::theme::Paint), each
  brought closer to the text color when it would not read on the background. Both are picked in the
  Display settings: a mode (follow the system, dark, light: `Preferences.theme-mode`), a dark and a light
  theme (`dark-theme`, `light-theme`; a theme is dark when its background is, [`is_dark`](crate::theme::is_dark))
  and `syntax-theme`; picking one applies it, bumps `Theme.paint-tick` (the query box is colored again)
  and shows the tab again (`tabs::repaint`). [`theme::picked`](crate::theme::picked) reads them, a single
  `theme` saved by an older version giving its side's theme and the mode. Following the system, the mode is
  Slint's `Palette.color-scheme` (`MainWindow.system-dark`, its change calling `system-scheme-changed`),
  or until Slint knows it the system's answer read once (`theme/system.rs`); dark when neither says.
  `apply` also refills the Display page's preview (`Preferences.sample-*`, from
  [`key_detail::display_sample`](crate::key_detail::display_sample)), colored as the rows are. The
  preview (`DisplayPreview`) shows on the Display page, and above the search's results when they hold
  the theme, syntax or font settings. Profile colors (`profile-color`) are fixed.
  `bg-app` is `bg-app-base` mixed with the profile tint when `env-tinted` is true (25%), and
  `chrome-border` mixes 50% (`env-border`). With `env-light` (the profile's light theming) both stay
  plain and only the title bar's connection pill, with the settings and "more" buttons beside it, takes the
  tint: `env-border`, and a background mixed with 10% of the color (15% on hover). This is how a connection profile (Production = red...) colors the window.
- **Fonts**: `font-ui` = Roboto, `font-mono` = JetBrains Mono, both bundled by `import "...ttf"` lines
  at the top of the file, unless the Display settings picked installed ones (`ui_font`, `mono_font`,
  "" for these; [`fonts::apply`](crate::fonts::apply) sets them). The menus' lists come from
  [`fonts::request`](crate::fonts::request): the families fontique finds (as Slint does), read once on a
  thread of their own (a blocking thread of the runtime when a menu waits on them), started when the Fonts section shows (`fonts-shown`, [`fonts::prepare`](crate::fonts::prepare)); a family is monospaced when its `i`, `M`, `W` and `a` take one width, one lacking
  them is left out. The list floats over the Settings window: its button writes where it is in the
  `FontMenu` global (`settings.slint`), and `SettingsModal` draws it under the button, or above it. Roboto has no 600 weight, so 600 renders as Bold.
- **Zoom**: `Theme.zoom` (1.0 = 100%, bounds 0.6..2.0, step 0.1 in `main.slint`). The Display setting
  (`Preferences.zoom`, saved as `zoom` percent) sets it at start and on release of its slider; Ctrl+0 returns to it.
  `Theme.px(base)` and `Theme.pt(base)` both multiply by `zoom` (the two are identical; `pt` marks a
  font size). Every size in a component is written `Theme.px(12px)` or `Theme.pt(13px)` so the whole
  UI scales together. Derived metrics (`radius-*`, `gap`, `icon-*`, `btn-*`, scrollbars) already apply it.
- **Zoom-independent storage**: values Rust or `MainWindow` keep for later (the sidebar's width, table
  column widths from [`crate::table_text`]) are stored unscaled and multiplied at the point of use.

## 4. The Rust glue pattern

```mermaid
flowchart LR
    A["Slint component"] -->|event| B["global callback"]
    B -->|"on_*"| C["handler (UI thread)"]
    C --> D["app::with(closure: app, window)"]
```

```mermaid
flowchart LR
    D["app::with(closure: app, window)"] -->|"spawn on app.rt (Tokio)"| E["explorer / session / settings (cachemire_core)"]
    E --> F["app::later(closure: app, window) (back on UI thread)"]
    F --> G["set_* properties, VecModel / ModelRc, toast"]
```

The pieces:

- **`init` per feature.** `main.rs` builds the [`App`](crate::app::App) (window handle, `AppState`,
  Tokio handle, tabs, searches, queries, key panel, keyspace...) and calls `tabs::init`,
  `keyspace::init`, `search::init`, `redisql::init`, `connections::init`, `cloud::init`... Each `init`
  does `window.global::<G>().on_xxx(...)`. Order in `main.rs`: first what needs the app's shared state,
  then what needs only the stores and the runtime (`server_stats`, `redisql::saved`, `shortcuts`,
  `settings`).
- **`app::with`** reaches the thread-local `App` and the window from a callback;
  **`app::later`** does it from any thread by going through `slint::invoke_from_event_loop`;
  [`app::spawn`](crate::app::spawn) and [`app::spawn_blocking`](crate::app::spawn_blocking) run a task
  and hand the (panic-checked) result to a closure on the UI thread. Details in
  [runtime](crate::wiki::runtime).
- **Weak handles.** Closures capture `window.as_weak()` or `Rc<App>` and upgrade on use; if the window
  is gone the work is dropped.
- **Models.** Lists are `ModelRc<VecModel<Row>>` set whole with `set_xxx(ModelRc::new(VecModel::from(rows)))`.
  Big, incrementally changing lists use a custom model: the keyspace tree's `TreeRows`
  (`keyspace/rows.rs`) inserts and removes many rows in one pass. The tree's repeater runs over the
  rows in view only (`window-start`, `window-count` in `keyspace-panel.slint`), each instance reading
  `rows[i]`, so a folder of any size makes a screenful of elements.
- **Handlers are functions.** A callback Rust answers (`on_x`) calls a named function, and Rust code
  that needs the same calls that function, never `invoke_x`: no re-entry through Slint while a
  `RefCell` of [`App`](crate::app::App) may be borrowed. `invoke_x` is for callbacks Slint implements.
- **Tickets.** Late results are dropped by a ticket taken at start (a [`Latest`](crate::latest::Latest):
  the keyspace walk, `run` in search and query tabs), which also stops the work, or by a counter
  (`view_epoch` in the key panel); see [state](crate::wiki::state).
- **Ticks.** To trigger something that is not a value (re-scroll the same row, refocus, pulse), Rust or
  Slint bumps an `int` property (`KeyTree.scroll-tick`, `KeyScroll.refocus-tick`, `toast-tick`,
  `pretty-ready-tick`) and the other side reacts with `changed` or a re-read.
- **Errors** shown to the user go through the `Localize` trait of [`crate::error`]
  (see [errors](crate::wiki::errors)).

### Enums mirrored between Slint and Rust

State that is "one of a few named values" is a Slint `enum` in `types.slint`, exported by `main.slint`,
and therefore a real Rust enum (`crate::KeyView`, `crate::SearchScope`, `crate::ConnectionStatus`...).
Where the same choice exists in core (language, opening view, export format), conversions are written
as exhaustive `match`es in [`crate::settings`] (`to_setting` / `from_setting`), so a new variant fails
to compile until handled. The comment above `KeyView` lists what a new view must touch: the enum,
`KeyDetail.views`, the `if` that shows it in `key-detail.slint`, and `show_view` in
`key_detail/mod.rs`.

## 5. The forked `StyledText`

Slint's built-in text cannot draw per-range colors, a marker-pen background or a selectable read-only
block fast enough for large JSON. The app therefore builds against a **fork of Slint** (see
`docs/slint-fork.md` in the repository) whose `StyledText` element gains
`from_colored_paragraphs`, `from_highlighted_paragraphs`, read-only selection with copy, click and
drag callbacks, and `overflow: elide`.

- [`crate::styled_text`] is the only file allowed to name `slint::private_unstable_api`; everything else
  imports `crate::styled_text::StyledText`. It is a one-line re-export.
- Rust builds the value, Slint draws it: the type travels through a Slint `styled-text` property or a
  struct field.
- Users in Rust: `key_detail/highlight` (search matches over colored paragraphs), `key_detail/value_lines`
  (the lines of an open row), `key_detail/table` (cells), `key_detail/edit` (the value editor's
  highlighting) and `redisql/highlight` (the query box, exposed as `QueryTab.highlight`, a pure callback).
- Users in Slint: `key-detail-row.slint` (collapsed preview and open lines), `query-panel.slint`,
  `value-editor.slint`. `StyledText` cannot be typed into, so the two editors draw it *behind* a nearly
  transparent `TextInput` that keeps the caret and edits, with `x`/`y` pinned so both line up; a hidden
  "probe" copy measures the text.

## 6. Dialogs, popups and overlays

Modals are components that `inherit Rectangle` filling the window, shown in `main.slint` by
`if Global.open: SomethingModal { width: 100%; height: 100%; }` at the end of the window body so they
paint over everything. Their state is a global with an `open` flag; Rust opens a dialog by setting the
properties then `set_open(true)`. A modal's dimmed backdrop is a `BackdropArea` (`widgets.slint`): a
`TouchArea` that also takes the mouse wheel (Ctrl+wheel aside, for the zoom), so nothing behind scrolls.

- Typical model: `host-key-dialog.slint` (global `HostKeyDialog` with `open`, display properties and
  two callbacks) and [`crate::host_key_dialog`] (`ask` fills the global, stores the continuation in
  `App::asked`, `init` answers `trusted`/`cancelled`). [`crate::keyring_dialogs`] does the same for the
  two secret prompts, sharing `DialogBackdrop` from `secrets-dialogs.slint`.
- A dialog that must resume a flow after the user answers keeps a boxed closure in
  [`App::asked`](crate::app::App) and calls it on answer (see host-key `Answer`).
- Dropdowns and context menus (connections, AWS profiles, tab menu, row menu, "Copy" / "Open row in fields view") are
  `if flag: BackdropArea` catchers (any click outside closes, the wheel scrolls nothing behind) followed by the menu component, so the menu
  paints on top. Positions are clamped to the window with `min(x, root.width - ..)`. The flags
  (`connections-open`, `tab-menu-open`, `row-menu-open`...) are pure UI state on `MainWindow`; they are
  not in globals.
- Text boxes use `PastePopup`/`TextMenuPopup`; "Paste" is offered only when the root callback
  `clipboard-has-text` (answered by [`value_actions::clipboard_has_text`](crate::value_actions::clipboard_has_text))
  says so. Components forward it up to `MainWindow`.

### Toasts

`MainWindow.show-toast(text, x, y)` shows a pill for 1.3 s anchored near the pointer.
[`toast::show`](crate::toast::show) (and `show_copied`, `show_refreshed`) calls `invoke_show_toast` with
the last pointer position. Slint cannot ask where the pointer is, so [`crate::toast`] tracks
`CursorMoved` from winit's window events: `main.rs` installs a single winit hook
(`install_window_events`) that calls `toast::on_window_event` (also keeps `device-scale` fresh) and, on
Windows, the icon and drag-latch handlers. Restarting the timer while a toast is visible works because
`toast-tick` folds into the timer interval. Under `cfg(test)` the last text is recorded for assertions.

### The hover hint

The `Hint` global (in `widgets.slint`) is raised by components with `Hint.show-below` /
`show-above` (and a footer variant); `main.slint` draws one window-level rectangle (no `TouchArea`, so it
never steals input) kept inside the window.

## 7. Shortcuts

[`crate::shortcuts`] owns the keys of the app's own actions. Thirteen `Spec`s (action, settings code,
`Scope`, default chords) give: zoom in/out/reset, search, close tab, connection list, refresh (scope `Window`); run statement/script,
suggest, history previous/next (scope `Query`); save value (scope `ValueEditor`). Keys chosen in
Settings are stored in the settings and applied by `set_keys` to the `Shortcuts` global as Slint
`keys` values.

- Window-wide actions are `KeyBinding { keys: Shortcuts.zoom-in; activated => ..}` elements in
  `main.slint`'s `root-scope` `FocusScope`. Every dialog sits under it, so the keys a dialog leaves
  reach them: all but zoom are `enabled: !modal-open`, and so is the Esc handling below. The query
  box (which must see keys before its text input) asks the pure callback `Shortcuts.pressed(keys, event)`, which Rust answers by matching a `Chord`.
- Recording: the settings page sets `Shortcuts.recording`; the next key press reaches the `recorded`
  callback, `bind` refuses chords that overlap another in the same or the window scope, or are
  function keys, and says why via `Refused::message`.
- The page's rows (actions plus the fixed "standard keys") and its search filter are built by
  `refresh`; the filter text lives in a thread-local.
- `Esc` is handled in `root-scope.key-pressed`: bumps `collapse-tick` (the key panel folds the open
  value under the pointer) and leaves export mode. While Settings is open, the `FocusScope` around
  `SettingsModal` holds the focus and takes it first (`escape()`: a profile form goes back to its list,
  else the window closes). The cloud settings (`CloudSettingsModal`) are wrapped the same way, Esc
  closing them as Cancel does; `root-scope` gets the focus back when either closes.

### Accessibility

Slint's `accessibility` feature is on (`Cargo.toml`): the element tree reaches the system's
accessibility API through AccessKit (AT-SPI on Linux, UI Automation on Windows), for screen readers.
What an element says comes from its `accessible-*` properties; an element without `accessible-role` is
left out (icons are, being `Path`s). The conventions:

- **Shared widgets** (`widgets.slint`) carry their role, name and default action: `IconButton` and
  `SquareIconButton` are buttons named by their `hint`, `ModalButton` by its text (`accessible-enabled`
  following `enabled`), `CheckRow` a checkbox, `SegmentedToggle` a radio group, the menu rows buttons.
  An `IconButton` with no `hint` would be a nameless button: give each one a hint.
- **A clickable element built from a `TouchArea`** gets, on the `TouchArea` itself (or on the component's
  root when the component is the control), `accessible-role` (`button`, `checkbox`, `radio-button`, `tab`,
  `list-item`, `combobox`), `accessible-label`, the state that applies (`accessible-checked`,
  `accessible-item-selected`, `accessible-expanded`, `accessible-enabled`) and
  `accessible-action-default => { area.clicked(); }`.
- **Keyboard**: a control the mouse alone could reach gets a `KeyActivation` (a `FocusScope` with
  `focus-on-click: false`: Tab reaches it, Enter or Space runs `activated`) and a `FocusRing` (a 2 px
  `Theme.accent-blue` border while it has the focus, which only the keyboard gives it). A button only
  drawn on hover shows while `focused` too (`IconButton.focused`). Rows that the list's own keys move
  through (the connection and profile lists' Up, Down, Enter) get the role and no Tab stop.
- **Lists with arrow keys**: the key tree, the table view and the search results are one Tab stop each, a
  `FocusScope` (`tree-keys`, `table-keys`, `hits-keys`) holding a cursor (`tree-cursor`, `focus-row`/`focus-col`,
  `hit-cursor`) that Up/Down, Page Up/Down and Home/End move and scroll into sight. Tab puts it on the
  selected row (the tree) or the first in sight. The tree: Right opens a folder or goes into it, Left closes
  it or goes up to its folder (`KeyTree.parent-row`; the cursor finds its row again by name with
  `KeyTree.row-index`, since rows come and go above it), Enter or Space opens the row (Space ticks it in
  export mode). The table: Left/Right and Home/End go along the row, Ctrl+Home/End to the first and last
  cell (top left, bottom right), Space ticks the row, Enter opens it in the fields view. The menu key or Shift+F10 opens the row's
  menu in the tree and the table. The cursor's ring shows only once a key was used, not after a click,
  and the `FocusScope`'s accessible label follows the row it is on. The fields view has no cursor: once a
  click on a row gave it the keys, Home/End (Ctrl or not) scroll to the top or bottom of what's loaded,
  Page Up/Down by a page (`view-keys` in `key-detail-values.slint`, which gets what a row's text leaves).
- **The table's Columns panel** (`key-detail-table.slint`): a round `FloatingButton` in the table's bottom right
  corner (the "back to the top" one stacks above it) shows or hides `ColumnsPanel` (hidden at start; open and width in the file's `ColumnsTab` global, for the session). Its
  search field filters it as typed (`KeyPanel.matching-columns`, every word, like Settings' search; Down goes to the
  list, Enter to the first match). The list is one Tab stop too (Up/Down, Enter, Escape back to the table); a pick puts the focused cell in that column,
  on its row (else the first in sight), and bumps `TableRow.reveal-tick`, so the cell scrolls into sight again.
- **Text boxes**: each `TextInput` has an `accessible-label` (the field's label, else its placeholder).
- **Messages**: a toast, a form's error or test result and the connection pill's status line are
  `accessible-live-region` (`polite`, `assertive` for a form error), so a screen reader reads them when
  they change.

## 8. Behaviours visible in `main.slint`

- **Window chrome**: `no-frame: true`; `TitleBar` emits `drag-requested`, `maximize-toggle-requested`,
  `minimize-requested`, `close-requested`. Drag and maximize are done in Rust against the winit window
  (`drag_window`, `set_maximized`) because flipping `maximized` in Slint reaches the OS a frame late.
  On Windows, `drag_latch` (cfg(windows), plain code) clears a winit state that otherwise blocks moves
  and resizes. A 1px frame rectangle is drawn when not maximized; `resize-border-width` is 5px, 0 when
  maximized.
- **Sidebar**: shown only when a connection was chosen (`connection-chosen`) and not
  `sidebar-hidden`; width `keyspace-width` is dragged with `HResizeHandle` (clamped 180..440 base px,
  divided by zoom). When no tab is open an empty-state hint with the app mark replaces the tab card;
  its text depends on `AwsAccount.error`, connection state and failure.
- **Tab card**: `TabBar`, then depending on `TabStrip.active-is-query` / `active-is-search`:
  `QueryEditor` (z: 10 so its completion list covers results), `ResultTabs` when several results,
  `SearchPanel`, or `KeyDetail` (a query's rows reuse `KeyDetail` with a `QueryToolbar` child).
- **Zoom**: Ctrl+plus/minus/0 through `KeyBinding`s; Ctrl+wheel through a `TouchArea` (`scroll-zoom`)
  that wraps the layout and accepts scroll events with `modifiers.control`. The fork's Flickable change
  lets Ctrl+wheel reach it. `ctrl-held` (set from Control key press/release) is passed to
  `KeyspacePanel` so its own scrollers do not pan during a zoom.
- **Focus**: `forward-focus: root-scope`; `refocus-tick` (from `KeyScroll`) hands focus back to
  `root-scope` when a row opening or folding destroyed the focused item. `key-search-focus-tick` is
  bumped by the Search shortcut so the key panel focuses its smart box; if no key is loaded it opens a
  search tab instead.
- **Scroll behaviours**: `WheelScroller` (in `widgets.slint`) turns wheel events into `scroll-by`
  with velocity, optionally sideways; the key panel's list and table use custom `VScrollBar`/`HScrollBar`
  (thicker, appear near the edge: `view-scrollbar-reach`, `linger`). Scroll *restore* per tab is in the
  `KeyScroll` global (see [keys_and_tabs](crate::wiki::keys_and_tabs)).
- **Edge fades**: every scroll area fades its content into its background at an edge with more past it
  (`EdgeFade`, `widgets.slint`), so it shows it scrolls while its bar is hidden. A scroll bar draws it
  over its area given `fade-width` (`fade-height`) and `fade-color`; an area with no bar, or with
  something drawn over it that the fade must stay under (a table's titles, the button back to the top),
  places its own `EdgeFade`. A new scroll area gets one too.
- **Tab dragging**: tab items have `drag-started`/`drag-moved`/`drag-ended`; the bar then calls
  `TabStrip.reordered(key, index)`.

## 9. Small Rust UI helpers

- [`crate::table_text`]: how a JSON cell is written as text (`cell_text`), a first column width guess
  (`column_width`, 7.5 px per character plus padding, clamped 6..40 chars), and `push_csv_row`
  (RFC 4180; a field that starts with `=`, `+`, `-` (non-number), `@`, tab or CR is prefixed with `'`
  against spreadsheet formula injection). Shared by the key panel's table and the query tab.
- [`crate::server_stats`]: one Tokio task polling `used_memory` every 3 s for the *active* connection,
  only if its pool is open (so it never connects by itself), and only touching the UI when the text
  changed. The title bar's `ConnectionDetails` (the pill's hover card) shows it, as "Memory".
- [`crate::value_actions`]: open a value in an external editor (temp file under `cachemire-values`,
  private permissions, files older than a day removed, tries a list of known GUI editors before the OS
  default), copy to clipboard (a process-wide `arboard::Clipboard` on Unix because X11 serves the
  content), `clipboard_has_text`, and `sanitize_filename` (also avoids Windows reserved names).

## 10. Adding a screen or a callback

Following `.claude/skills/add-ui-dialog/SKILL.md`:

1. Declare state and callbacks in a global of `globals.slint` (new global or an existing one); shared
   types go in `components/types.slint`. Export new globals/structs from `main.slint`.
2. Write the component in `components/<name>.slint`, import and place it in `main.slint`
   (`if X.open: XModal { width: 100%; height: 100%; }`).
3. Add a Rust module with `pub fn init(window: &MainWindow)` (or `init(app, window)` if it needs the
   `App`) that does `window.global::<G>().on_<callback>(..)`; declare `mod` and call `init` in
   `main.rs`.
4. Async work: `app::with(|app, _| app.rt.spawn(..))` then `app::later`; never block the UI thread.
5. Colors from `Theme`, sizes through `Theme.px`/`pt`, texts with `@tr(...)` followed by
   `cargo xtask i18n`; errors through `Localize`.
6. Accessibility: a role, a name and keyboard use for each control (see "Accessibility" above).
7. Do not name `private_unstable_api` outside `styled_text.rs`; no business logic in this crate.

UI tests (`src/ui_tests/`, headless, software renderer) are described in
[testing](crate::wiki::testing); other chapters: [state](crate::wiki::state),
[connections](crate::wiki::connections), [settings](crate::wiki::settings).

## Notes and loose ends

- `Theme.px` and `Theme.pt` have identical bodies.
- `table_text` (7.5 px per character) and `search` (7.4 px) each keep their own width constants.
- `value_actions` and `table_text` are generic and Redis-agnostic, but live in the app crate.
