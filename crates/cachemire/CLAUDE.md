# cachemire (Slint app)

UI-thread glue between `ui/*.slint` and `cachemire-core`. No business logic here.

## Layout

- `src/main.rs`: declares modules, `slint::include_modules!()` (re-exported as `ui::*`), backend choice.
- `build.rs`: compiles `ui/main.slint` with bundled translations.
- `src/theme/`: the themes (four colors each, the rest derived) and syntax themes; fills the Slint `Theme` global and
  `theme::paint()`, the colors of the text Rust paints.
- `src/app.rs`: `App` (thread_local). `app::with(|app, _| ..)` reaches it; `app::later` returns Tokio results to the UI thread.
- One module per feature (`connections/`, `cloud/`, `key_detail/`, `keyspace/`, `search/`, `redisql/`, `tabs/`…),
  each with an `init` that attaches the `on_*` callbacks; `app::wire` calls them all (`main.rs` and the UI tests).
- `ui/main.slint` root window; `ui/globals.slint` globals (callbacks Rust answers); `ui/components/*.slint` widgets.
- `src/i18n/`: the `t!` macro, over the table `build.rs` makes of `resources/lang/app.yml`.
- `src/error/`: `Localize` trait turning core errors into translated text.
- `src/styled_text.rs`: the only place allowed to name `slint::private_unstable_api`.

## Wiki chapters (`wiki/`)

`architecture`, `runtime` (threads, `App`), `state`, `errors`, `ui`, `keys_and_tabs`, `connections`, `redisql`, `settings`,
`i18n`, `platform` (windows, links, updates), `testing`, `glossary`. Start at `wiki/index.md`.

## Rules

- Flow: Slint callback -> handler -> `app::with` -> spawn on `app.rt` -> `app::later` -> set properties / `VecModel`.
- Rust never calls `invoke_x` of a callback Rust handles (`on_x`): the handler is a function, called directly.
- Slint enums mirrored in core use exhaustive matches (`to_setting`/`from_setting` in `src/settings.rs`).
- Colors: Slint reads the `Theme` global, Rust `theme::paint()`; never hard-code `#rrggbb` elsewhere. A new interface
  color is a `Theme` `in property` (default = the default theme's value) derived in `theme::derive` and set in `theme::apply`.
- The UI is compiled with Slint's language edition 1.19 (`build.rs`): an `if`/`for` child counts toward its parent's
  size, and a binding loop is an error. An overlay (dialog) sets `x` and `y` so it stays out of its parent's size.
- Memory: the allocator is mimalloc (`main.rs`), since glibc's never gave a closed big hash's memory back. A big hash
  keeps about 1000 rows loaded (`key_detail/paging`, `trim`); idle tabs shrink (`tabs::shrink_idle_tabs`). To measure,
  read `VmRSS` from `/proc/self/status` in a throwaway E2E UI test run with `cargo xtask e2e -- --cargo-profile fast <name>`.
- Messages: a failure goes to `notifications::failed(t!("Saving failed"), reason)` (5 s, or until dismissed if it has a button); a
  confirmation or what a click can't do to `toast::show` (gone after 1.3 s).
- UI tests: `src/ui_tests/` (`Harness` in `mod.rs`, headless, software renderer). Add only when asked.
- A scroll area fades out at an edge with more past it (`EdgeFade`, wiki `ui`): a `VScrollBar`/`HScrollBar` takes
  `fade-width`/`fade-height` and `fade-color` (the area's background); an area with no bar places its own.
- Accessibility (wiki `ui`, "Accessibility"): each control has a role, a name and keyboard use (`KeyActivation`,
  `FocusRing` in `widgets.slint`); an `IconButton` always gets a `hint`, its name for screen readers.
- After editing `@tr(...)`: `cargo xtask i18n`. Skills: `add-setting`, `add-ui-dialog`, `translations`.
