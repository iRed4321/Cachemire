# Architecture

The app is a thin Slint front end over a UI-free core library. This chapter gives the layers, the
startup sequence of `main`, a map of the app crate's modules, and the path one user action takes
from a Slint callback to the core and back.

Where to look:

- `crates/cachemire/src/main.rs`: startup, in the order described below.
- [`crate::app`]: the shared state of the UI thread and the helpers that cross threads.
- `crates/cachemire/ui/globals.slint`: what Rust reads and writes, grouped by feature.
- `crates/cachemire-core/src/state.rs`: the core's shared state, [`AppState`](cachemire_core::state::AppState).

## Layers

```mermaid
flowchart LR
  U["user"] -->|"click / key /<br/>typing"| S
  S["Slint (ui/*.slint) - UI thread<br/>components bind to GLOBALS:<br/>ConnectionState, KeyTree,<br/>KeyPanel, TabStrip,<br/>Preferences"]
  A["app crate: one module<br/>per feature (handlers)<br/>UI thread<br/>reads App (thread_local)<br/>via app::with"]
  T["Tokio runtime (redis-io<br/>thread, + blocking pool)<br/>other threads<br/>cachemire_core: Session,<br/>explorer, connection, ..."]
  X["Redis / SSH / AWS /<br/>OS keyring /<br/>JSON files"]
  S -->|callbacks| A
  A -->|"set_*<br/>properties,<br/>VecModel"| S
  A -->|"rt.spawn(...)"| T
  T -->|"app::later<br/>/ app::spawn"| A
  T --> X
```

Three rules hold the layers apart:

1. **Slint never reaches the core and the core never reaches Slint.** The app is the only place that
   knows both. The core must not depend on Slint or on the app's `t!`.
2. **Slint handles live on the UI thread only.** Tokio tasks cannot hold the window: they hold
   plain data and hand results back with [`app::later`](crate::app::later) (see
   [runtime](crate::wiki::runtime)).
3. **No business logic in the app.** Handlers translate between Slint values and core calls. The
   rules (what is valid, what is read-only, how a key tree is built) are in the core.

## Startup sequence

`main` in `main.rs` does, in this order:

| Step | What | Why it is there |
|---|---|---|
| 0 | Windows: `KUBE_RS_UNSTABLE_CREATE_NO_WINDOW`, then `install::run_task` (a helper task given as first argument: check a version, switch or update an install, uninstall) returns early | a helper never opens a window |
| 1 | [`logging::init`](crate::logging::init) with the `logs/` folder next to the data file, then rustls' `ring` provider | the log must exist before anything can fail |
| 2 | [`links::from_args`](crate::links) reads a `cachemire://` link from the arguments | a launch may be a link |
| 3 | [`lock_instance`](cachemire_core::state::lock_instance) | only one instance may save to the data directory |
| 4 | if the lock is [`Taken`](cachemire_core::state::InstanceLock::Taken): hand the link to the running instance or show "already running", then return | a second instance never opens a window |
| 5 | `select_backend`, `slint::set_xdg_app_id` | renderer choice (software on Windows), Wayland icon |
| 6 | `MainWindow::new`, [`window_state::install`](crate::window_state), [`toast::init`](crate::toast::init), [`notifications::init`](crate::notifications), the winit event hook | the window and what listens to it |
| 7 | window callbacks owned by `main`: drag, maximize, clipboard probe | tiny platform glue |
| 8 | `is_first_start`, then [`AppState::load`](cachemire_core::state::AppState::load) | reads connections, settings, history from disk (a file it can't read is moved aside) |
| 9 | [`i18n::apply`](crate::i18n::apply) with the saved language | needs the window (Slint translations) and the settings |
| 10 | [`runtime::spawn`](cachemire_core::runtime::spawn) | the Tokio runtime on its own thread |
| 11 | [`updates::announce_update`](crate::updates::announce_update) | "Cachemire was updated" once after an update |
| 12 | [`App::new`](crate::app::App::new) (it makes the key panel and the tree), [`app::install`](crate::app::install) | after this, `app::with` works |
| 13 | [`app::wire`](crate::app::wire): the `init` of every feature module | attach the `on_*` callbacks |
| 14 | open the link given, else [`last_session::restore`](crate::last_session::restore) | the only two things that connect at startup |
| 15 | [`last_session::keep_saved`](crate::last_session::keep_saved), [`links::watch`](crate::links) | timers and the link inbox |
| 16 | Windows: `shutdown::register_restart`, `shutdown::on_end` (the same saves as step 17, at a Windows shutdown) | a shutdown ends the process without returning from the event loop |
| 17 | `window.run()` (the Slint event loop), then [`last_session::save`](crate::last_session::save), the window state save, `delete_temporary_relays`, `persist::flush` (up to 5 s for the saves still queued), the instance lock let go, [`updates::restart_if_updated`](crate::updates::restart_if_updated) | exit |

[`app::wire`](crate::app::wire) is the one place the handlers are attached, for the app and for the UI
tests (`ui_tests::install_app`) alike. The `init`s that need the shared [`App`](crate::app::App) take
`&Rc<App>`: `tabs`, `keyspace`, `search`, `redisql`, `connections`, `cloud`, `connections::profiles`, `links`.
The others take the window, and some `Arc<AppState>` and the runtime handle: `install`, `updates`,
`redisql::saved`, `shortcuts`, `settings`, and the dialogs'; `server_stats` takes nothing.

Nothing auto-connects at startup. The user picks a connection, unless the setting "restore the last
session" is on, in which case [`last_session`](crate::last_session) reconnects. See
[state](crate::wiki::state).

## Module map of the app crate

| Module | Role | Chapter |
|---|---|---|
| [`app`](crate::app) | `App`, `with`, `later`, `spawn`, `spawn_blocking` | [runtime](crate::wiki::runtime) |
| [`error`](crate::error) | `Localize`, the app's `Error` | [errors](crate::wiki::errors) |
| [`connections`](crate::connections) | picker, form, connect, profiles, import/export | [connections](crate::wiki::connections) |
| [`cloud`](crate::cloud) | AWS account sign-in, cloud endpoints | [connections](crate::wiki::connections) |
| [`keyring_dialogs`](crate::keyring_dialogs), [`host_key_dialog`](crate::host_key_dialog) | ask about secrets, ask about SSH host keys | [connections](crate::wiki::connections) |
| [`cluster_browser`](crate::cluster_browser) | "Find Redis" in a Kubernetes cluster | [connections](crate::wiki::connections) |
| [`keyspace`](crate::keyspace) | key tree: walk, rows, edit, selection | [keys_and_tabs](crate::wiki::keys_and_tabs) |
| [`key_detail`](crate::key_detail) | key panel: load, fields, table, edit, export | [keys_and_tabs](crate::wiki::keys_and_tabs) |
| [`search`](crate::search) | search tabs | [keys_and_tabs](crate::wiki::keys_and_tabs) |
| [`special_tabs`](crate::special_tabs) | what search and query tabs share: ids, box text, the one shown | [keys_and_tabs](crate::wiki::keys_and_tabs) |
| [`tabs`](crate::tabs) | the tab strip, per-connection tab sets | [keys_and_tabs](crate::wiki::keys_and_tabs) |
| [`redisql`](crate::redisql) | query panel and query tabs, saved queries | [redisql](crate::wiki::redisql) |
| [`settings`](crate::settings) | Settings dialog glue | [settings](crate::wiki::settings) |
| [`i18n`](crate::i18n) | `apply` the language | [i18n](crate::wiki::i18n) |
| [`links`](crate::links), [`updates`](crate::updates), [`install`](crate::install), [`window_state`](crate::window_state), [`last_session`](crate::last_session), [`logging`](crate::logging) | platform-ish services; `install` runs the Windows helper tasks and the install switch | [platform](crate::wiki::platform) |
| `shutdown` (Windows only) | a Windows shutdown: save and quit, or hold it | [platform](crate::wiki::platform) |
| [`server_stats`](crate::server_stats) | polls memory use of the connected server every 3 s | [state](crate::wiki::state) |
| [`shortcuts`](crate::shortcuts) | configurable keyboard shortcuts | [ui](crate::wiki::ui) |
| [`styled_text`](crate::styled_text), [`table_text`](crate::table_text), [`theme`](crate::theme), [`fonts`](crate::fonts) | text/colour helpers for Slint, themes, the font lists | [ui](crate::wiki::ui) |
| [`toast`](crate::toast) | transient toasts placed at the pointer | [errors](crate::wiki::errors) |
| [`notifications`](crate::notifications) | notifications: failures, updates, results with a button | [errors](crate::wiki::errors) |
| [`value_actions`](crate::value_actions) | clipboard and value actions | [keys_and_tabs](crate::wiki::keys_and_tabs) |
| `drag_latch` (Windows only) | window drag workaround | [platform](crate::wiki::platform) |
| `ui_tests` (tests only) | headless UI harness | [testing](crate::wiki::testing) |

Most feature modules follow one shape: a public `init(app, window)` that attaches the callbacks of
their globals, private handlers, and a sibling `tests.rs`. A module that owns long-lived UI-thread
state exposes it as a struct stored in [`App`](crate::app::App) (for example
[`Tabs`](crate::tabs::Tabs), [`Keyspace`](crate::keyspace::Keyspace),
[`KeyDetail`](crate::key_detail::KeyDetail)).

## Data flow of one user action

Take "the user clicks a connection in the title bar's picker". The same shape applies to nearly
every action.

```mermaid
sequenceDiagram
  participant Sl as Slint
  participant UI as UI thread
  participant Tk as Tokio
  Sl->>UI: 1. ConnectionState.selected(id)<br/>callback raised by the picker
  Note over UI: 2. connections::init handler:<br/>app::with(connect_to(window, state, rt, id, true))
  Note over UI: 3. connect_then: missing secrets? ask the keyring<br/>dialog, resume later<br/>attempt = state.connect_attempt.fetch_add(1) + 1<br/>ConnectionState.view = { connecting: true, .. }<br/>(UI feedback first)
  UI->>Tk: 4. app::spawn(rt, async<br/>connect_connection(&state, &id).await, then)
  Note over Tk: core: unlock secrets (blocking pool), resolve,<br/>open pool + SSH tunnel
  Note over Tk: 5. the task ends, and app::spawn<br/>schedules then with app::later
  Tk->>UI: then(app, window, outcome)
  Note over UI: 6. attempt superseded? drop the outcome<br/>unknown SSH host key? open the host-key dialog,<br/>maybe retry<br/>state.connections.mark_used(id)<br/>ConnectionState.view = Connected{..}<br/>or failed_view(error.localized())<br/>tabs::follow_connection, keyspace reload ...
  UI->>Sl: 7. bindings re-evaluate: the pill,<br/>the tree, the tabs change on screen
```

Points worth noticing:

- **Feedback before work** (step 3): the UI changes to "connecting" synchronously, then the slow
  part runs elsewhere.
- **Answer on the UI thread** (steps 5-6): the closure given to `app::spawn` runs with the
  [`App`](crate::app::App) and the window, so it may touch Slint freely.
- **Stale answers are dropped by tickets.** A [`Latest`](crate::latest::Latest) hands out tickets
  (the keyspace walk, a search, a query run, the connection shown...): a newer one drops the older
  one's answer and stops its work. The connect attempt number
  ([`AppState::connect_attempt`](cachemire_core::state::AppState::connect_attempt)) and the key
  panel's epoch do the same as counters. See [runtime](crate::wiki::runtime) and [state](crate::wiki::state).
- **Errors become text at the edge.** The core returns typed errors; the app turns them into the
  interface language with [`Localize`](crate::error::Localize) right where it sets a property or a
  toast. See [errors](crate::wiki::errors).

The same flow for a *setting* is shorter, because saving is a quick local file write done directly in
the callback: callback, core `set_*` (which persists), then on success the global's property is set
(the `saved` helper in `settings.rs`). See [settings](crate::wiki::settings).

## Where logic belongs

| Question | Answer |
|---|---|
| Does it talk to Redis, disk, keyring, AWS or SSH? | The core. |
| Does it decide what is allowed (read-only, valid URL)? | The core ([`ensure_writable`](cachemire_core::state::ensure_writable), `Invalid`). |
| Does it set a Slint property, a model or a toast? | The app. |
| Does it need a translated sentence? | The app (`t!` and [`Localize`](crate::error::Localize)); the core's `Display` stays English. |
| Is it a colour or a size? | `theme.slint` (colours derived in `src/theme/`), never hard-coded elsewhere. See [ui](crate::wiki::ui). |
