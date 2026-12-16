# Connections (app side)

How the Slint UI turns a click on a saved connection into a connected session, how the
connection form saves and tests, how the secret and host-key dialogs interrupt and resume
an attempt, and how AWS cloud connections and import/export are wired. All business logic
is in the core ([connection](cachemire_core::wiki::connection),
[secrets](cachemire_core::wiki::secrets), [aws](cachemire_core::wiki::aws)); this crate only glues.

## Where to look

| File | Role |
|------|------|
| `src/connections/mod.rs` | list rows ([`refresh`](crate::connections::refresh)), form callbacks (save, test, delete), [`disconnect`](crate::connections::disconnect) |
| `src/connections/connect.rs` | [`connect_to`](crate::connections::connect_to), [`connect_active`](crate::connections::connect_active), the attempt counter, the title bar view |
| `src/connections/profiles/mod.rs` | connection profiles (name + tint + read-only) and [`apply_tint`](crate::connections::profiles::apply_tint) |
| `src/connections/transfer/mod.rs` | import / export of connections as JSON |
| `src/cloud/mod.rs`, `src/cloud/settings.rs` | AWS account button, profile picker, cloud settings form |
| `src/keyring_dialogs.rs` | "keyring unavailable" and "passwords needed" dialogs |
| `src/host_key_dialog.rs` | "trust this SSH server?" dialog |

The shared pattern of every handler is the one from [runtime](crate::wiki::runtime) and
[architecture](crate::wiki::architecture): Slint callback, then [`app::with`](crate::app::with),
then a task on the runtime, then [`app::later`](crate::app::later) back to the UI thread.
[`app::spawn`](crate::app::spawn) and [`app::spawn_blocking`](crate::app::spawn_blocking) pair the
last two steps; a panic in the task reaches the callback as an error.

## Slint side

The callbacks live on Slint globals (generated, so shown as plain code):

- `ConnectionState`: `selected(id)`, `established()`, `disconnect-requested()`,
  `copy-connection-string()`; properties `view` (a `ConnectionView`: status, address, name,
  `ssh_via`, `ssh_failed`, `status_detail`...), `connections`, `cloud_connections`.
- `ConnectionEditor`: `saved(form)`, `saved-and-opened(form)`, `test-requested(form)`, `deleted(id)`, `browse-key()`;
  output properties `error`, `testing`, `test_ok`, `test_status`.
- `KeyringDialog`, `SecretsPrompt`, `HostKeyDialog`: the three dialogs.
- `AwsAccount`, `CloudSettings`, `ConnectionTransfer`.

All are wired by `init` functions called from `main.rs`:
[`connections::init`](crate::connections::init), [`cloud::init`](crate::cloud::init),
[`cloud::settings::init`](crate::cloud::settings::init),
[`keyring_dialogs::init`](crate::keyring_dialogs::init),
[`host_key_dialog::init`](crate::host_key_dialog::init),
[`transfer::init`](crate::connections::transfer::init),
[`profiles::init`](crate::connections::profiles::init).

## Clicking a saved connection

`ConnectionState.selected(id)` calls
[`connect_to`](crate::connections::connect_to)`(window, state, rt, id, announce = true)`.
That is a thin wrapper over the private
`connect_then`, which does the following.

```mermaid
sequenceDiagram
    participant U as UI thread
    participant T as Tokio / blocking
    Note over U: selected(id) -> connect_then
    alt missing_secrets(id) not empty
        Note over U: keyring_dialogs::ask_secrets(..., resume), return
    end
    Note over U: attempt = state.connect_attempt += 1, app.picked = id, view.connecting = true
    U->>T: app::spawn(connect_connection(state, id))
    Note over T: unlock secrets (keyring), resolve_connection, reuse / PING / rebuild pool,<br/>[SSH tunnel] -> 3 redis conns
    T-->>U: outcome
    Note over U: app::later(|app, window, done| ...)
    alt attempt superseded
        Note over U: drop the outcome
    else unknown SSH host key
        Note over U: host_key_dialog::ask(.., retry), return
    else ok
        Note over U: remember_server(id, kind) (asked in the task: server_info::server_kind)<br/>connections.mark_used(id) (saves last_connected_at)
    end
    Note over U: build ConnectionView (connected / failed_view), show(): set view, apply_tint<br/>announce? ConnectionState.established() -> refresh list + keyspace::reload<br/>then() (the continuation, if any), tabs::follow_connection
```

Points worth knowing:

- **Only the latest attempt counts.** `AppState::connect_attempt` is an atomic counter bumped on
  every attempt and checked again on the UI thread when the result lands. A superseded outcome is
  dropped; since the check and the switch to the new active connection both happen on the UI
  thread, nothing can start between them. The cloud "resume" logic compares this counter too.
- **The connection in use changes only here**, in `show`: the view's `connection_id` is the one
  record of it (nothing is saved). On success `mark_used` notes the time for the picker; a failed
  save is only logged, never a failed connect.
- **`announce`** raises `established`, which refreshes the list and reloads the keyspace tree.
  [`connect_active`](crate::connections::connect_active) and
  [`connect_active_then`](crate::connections::connect_active_then) pass `false`: they re-verify the
  connection last picked (`app.picked`), used by the refresh button (the continuation runs the
  new keyspace walk once a stale pool was reopened). With nothing picked they bump the counter,
  and show "No saved connection".
- **Callers of `connect_to`**: the click, the last-session restore, a pending link
  ([`links`](crate::links)), and the cloud "resume".
- **A failure** goes through `failed_view`: the error is logged with its
  [`ErrorKind`](cachemire_core::error::ErrorKind), `status_detail` is the localised text
  ([`Localize`](crate::error::Localize), see [errors](crate::wiki::errors)), and `ssh_failed` is
  `kind == Tunnel` (kept in the view; nothing colors it).
- **What the view shows** comes from `picker::shown`, whatever the state: the name, address, SSH
  server (`user@host[:port]`), connection profile and server kind of the connection being
  connected to, in use, or that failed (`with_shown`). While connecting, the connection in use keeps
  its `connection_id`.
- [`disconnect`](crate::connections::disconnect) (the title bar menu's "Disconnect") clears
  `picked`, discards the tabs and the remembered last session, invalidates the pool (closing its
  tunnel), and refreshes.
- **Reconnect** (in the pill when the connection is lost, and in the menu) is `connect_to` on
  `app.picked`, announcing: the keyspace reloads once it is back.

## The title bar's connection pill

`components/title-bar.slint`. The pill shows `ConnectionView`:

- in use: the name, the address, an outlined lock + `SSH` (or `K8s`) badge for a tunnel, a chevron;
- connecting: the name, a spinner and "connecting…" (or "connecting through user@host…");
- lost (status `Disconnected`): the name, a broken-link icon, the reason (`status_detail`) and a
  **Reconnect** button. A dot before the name is green once connected, grey otherwise (no hover
  on it). A line along the bottom of the pill takes the connection profile's color (`has-profile`,
  `profile-tint`); the other states say what goes on in words, not in a color.

Settings is the button on its left; the one on its right opens `ConnectionMenu` (copy the
connection string, reconnect, edit, disconnect). Resting the pointer on the pill for 500 ms sets
`details-shown`, and `main.slint` draws `ConnectionDetails` under it: the profile, the reason of a
failure, the server (`ConnectionView.server`, from the remembered
[`ServerKind`](cachemire_core::connection::ServerKind)), the address, the SSH tunnel and the access.

## The connection list

`ConnectionDropdown` (`components/connection-picker.slint`) works like the AWS profiles' list; Rust
builds it in [`picker::list`](crate::connections::picker), on `ConnectionState.list-requested`
(when it opens, on each change of the filter, the source, a chip or a pin, and when `connections::refresh` bumps
`ConnectionState.revision`, as a cloud listing comes in while it is open):

- the filter keeps the connections holding every typed word in their name, address, profile, kind,
  SSH host or Kubernetes context/namespace (not shown, but searched); the source switch (only with cloud connections) keeps the saved ones or the cloud
  account's; the connection profile chips (only when the connections fall under two or more) keep
  one profile. The source and chip are kept in the settings (`connection_filters`);
- the pinned connections (`pinned_connections` in the settings, by id) are drawn two per line on
  top and left out of the rows. A pinned cloud connection its profile doesn't list now (signed out,
  another profile, a restart) is drawn from what was last seen of it (`pinned_cloud`, refreshed by
  `cloud::remember_pins` on each listing and pin), saying "AWS · profile"; picking it
  (`connections::select`) goes through `cloud::open_pinned`, which signs in, lists that profile and
  connects (`cloud::resume`), or says the endpoint is gone if that profile is the one listed. With `pins_by_cloud_profile` on, only
  the cloud pins of the AWS profile in use show (signed out, of the last one used), apart in
  `ConnectionState.cloud_pins`; the saved ones always do. A tile dragged among the others (`PinTile` and
  `PinGrid`, shared with the AWS profiles) calls `pin_moved` with the pin whose place it takes, so the
  order holds with some pins filtered out;
- the rows come in two sections, saved then cloud, each last used
  first (`last_connected_at`; for a cloud connection, during the run only), titled only when both exist;
- each row is one line: the name and address, then only what the connection has, its profile,
  `Cluster` (nothing for a server on its own or before the first connection), `SSH` or `Kubernetes`
  and read-only, and when it was used ("in use" with a green dot, "open" with a green ring for one
  kept in the background, both also on pinned tiles). The pencil, on rows and pinned tiles, opens the form (`picker::edit`, filling
  `ConnectionEditor`) or a cloud connection's settings (a pinned one its profile doesn't list now too, by
  what `pinned_cloud` says of it). Up, Down, Enter and Escape work from the filter.

## Dialogs that interrupt an attempt

The three dialogs share one holder, `app.asked` ([`Asked`](crate::keyring_dialogs::Asked)), which stores
the continuation closure to run with the answer. Each dialog, when shown, replaces its slot;
cancelling drops it.

### Missing passwords ("left out" secrets)

A connection saved with `SecretsPolicy::LeaveOut` has secrets nobody stores (see
[secrets](cachemire_core::wiki::secrets)). `connect_then` (and `test_form`) check
[`missing_secrets`](cachemire_core::connection::store::ConnectionStore::missing_secrets); if
non-empty, [`ask_secrets`](crate::keyring_dialogs::ask_secrets) opens `SecretsPrompt` showing only
the fields needed, and stores `(id, resume)`. On **Connect** the three fields become a
[`Secrets`](cachemire_core::secret_vault::Secrets), are handed to
[`provide_secrets`](cachemire_core::connection::store::ConnectionStore::provide_secrets) (memory only),
the fields are cleared, and `resume` re-enters `connect_then`. **Cancel** clears the fields and drops
the continuation. The fields are blanked in both cases.

### Keyring unavailable on a save

Saving (form, import, cloud settings) starts with
`SecretsPolicy::VaultOrFail`. If it fails with
[`KeyringError::CantStore`](cachemire_core::secret_vault::KeyringError::CantStore), recognised by
[`is_unavailable`](crate::keyring_dialogs::is_unavailable), the handler calls
[`ask_keyring`](crate::keyring_dialogs::ask_keyring) with a `Retry` closure. The dialog offers
"save in the file" (`PlainText`), "save without" (`LeaveOut`, only when `can_leave_out`; the
cloud tunnel form passes `false`) or cancel. The answer runs the **same save again** with the
chosen policy. This is the app half of the rule "a plain-text save asks the user first".

### Unknown SSH host key

When the outcome is an error for which [`host_key_dialog::unknown`](crate::host_key_dialog::unknown)
returns a server (that is [`Error::Tunnel`](cachemire_core::error::Error::Tunnel) holding
[`TunnelError::UnknownHostKey`](cachemire_core::connection::ssh_tunnel::TunnelError::UnknownHostKey)),
[`ask`](crate::host_key_dialog::ask) shows host:port, key type and fingerprint. The answer is an
[`Answered`](crate::host_key_dialog::Answered):

- `Trusted`: [`HostKeys::trust`](cachemire_core::connection::ssh_tunnel::HostKeys::trust) wrote the key to the app's
  `ssh_known_hosts`, and the whole attempt is started again;
- `NotSaved(e)`: it could not be remembered, shown as a failed connection;
- `Cancelled`: the title bar goes to Disconnected.

In `connect_then` the answer first checks that the attempt is still current. In the form's test
(`test_form`) the same dialog re-runs the test on "trust". A *changed* key has no dialog: it
is an ordinary error with the explanatory message.

## A connection through SSH and TLS, end to end

```mermaid
sequenceDiagram
    participant U as UI thread
    participant T as Tokio runtime
    participant S as SSH server :22
    participant R as redis-host:6379
    U->>T: connect_connection (spawn)
    Note over T: spawn_blocking(staged(unlock_secrets)), keyring prompt?<br/>resolve_connection (fill from SSH profile)<br/>ConnectionCache::pool, ConnectionPool::open (<= 30 s)<br/>ssh_tunnel::open (<= 20 s)
    T->>S: russh connect
    Note over T: HostKeyCheck: known? changed? new? new + not accepted -> Err(UnknownHostKey)
    Note over T: authenticate: private key, then password
    T->>R: probe direct-tcpip
    Note over T: [rediss] TLS handshake over channel, name check<br/>bind 127.0.0.1:P, spawn forward_loop
    Note over T: create_connection(via P): plain TCP 127.0.0.1:P, first conn,<br/>AUTH/SELECT, cluster check, 2 more conns in parallel<br/>(a cluster: 3 cluster conns, each node through the tunnel)
    T-->>U: Result<ConnectionItem, Error>
    Note over U: later(): unknown key? dialog -> trust -> connect_then again<br/>else mark_used, view = Connected, established, follow_connection
```

When TLS is on, each forwarded client connection gets its own TLS handshake against the real host
name inside the tunnel (details in [connection](cachemire_core::wiki::connection)). A failure
at any stage arrives as an [`Error::Tunnel`](cachemire_core::error::Error::Tunnel) (SSH side),
[`Error::Redis`](cachemire_core::error::Error::Redis) (login, network) or
[`Timeout`](cachemire_core::error::Timeout), each with its own wording and kind.

## The connection form

`payload_from_form` builds a
[`ConnectionPayloadInput`](cachemire_core::connection::ConnectionPayloadInput) from the `ConnectionForm`:
text fields are always `Some`; the three secret fields are `None` when blank, meaning "keep what
is stored". An empty SSH port is 22; a non-numeric or zero one is
[`Invalid::SshPort`](cachemire_core::error::Invalid::SshPort).

The form has two exclusive tunnel sections, SSH and "Inside a Kubernetes cluster" (turning one on
turns the other off). The Kubernetes one holds the context (a dropdown read by
[`kube_tunnel::contexts`](cachemire_core::connection::kube_tunnel::contexts) when the switch is turned
on or the form opens, still typeable), the namespace, then "Start a temporary relay pod" with its image
(placeholder: the default image of the Tunnels settings, else the app's own without its digest,
`kube-default-relay-image`), or else the relay pod's
name, all blank by default; the payload carries them as `kube_*` and the URL host is the name inside the
cluster. The title bar's details add "temporary relay pod" after the context and namespace.
"EKS cluster, signed in with an AWS profile" swaps the context for an AWS profile (a dropdown of the
local profiles, `aws-profiles-requested`) and an EKS cluster name. "Password from the Secret" and its key
make the connection read its password there. "Find Redis…" opens the cluster browser on the form's cluster.

The EKS cluster and the namespace have dropdowns too, read in the background by
`connections/kube_lists.rs` ([`aws::eks::clusters`](cachemire_core::aws::eks::clusters),
[`kube_tunnel::namespaces`](cachemire_core::connection::kube_tunnel::namespaces)). The form calls
`kube-lists-requested` when a cluster field changes; a list is read only once the form names an item of
the list above it (a listed profile, cluster or context, or no context for the current one), so typing
signs in nowhere. `App::kube_lists` keeps what each list was read for: an answer for something else is
dropped, and opening the form reads them all again. A refused or failed listing leaves the list out (logged).
A dropdown is `ConnectionModalField` given `choices`: an arrow at the box's right opens a `PopupWindow`
under it (eight rows, then it scrolls); a pick fills the box, which stays typeable.

## The cluster browser ("Find Redis")

[`cluster_browser`](crate::cluster_browser) drives the `ClusterBrowser` global
(`components/cluster-browser.slint`): it runs
[`kube_tunnel::discover`](cachemire_core::connection::kube_tunnel::discover) on a cluster (a ticket per look,
`looks`, stops and drops a stale one) and lists what it found with why, how it is reached and where its password is. Two ways in:

- an EKS cluster's row in the connection list (ids `eks:<cluster>`, `PickerRow.browse`: no pin, no pencil;
  [`cloud`](crate::cloud) lists them after the ElastiCache endpoints, and shows only them, with a toast, when
  the endpoints are refused): a pick opens a new connection form on that cluster;
- "Find Redis…" in the form: a pick fills the open form in.

A pick sets the URL (`redis://service.namespace:port`), the namespace, a temporary relay pod for a Service
with no selector (unless a relay pod is named), the password's Secret, and the name when empty.
"Other address…" opens the form on the cluster with nothing found.

- **Save** (`save_form` then
  `save_payload`): runs `create_with_id` or `update` inside
  `staged`, on a blocking thread, since the keyring may prompt. The new id is generated outside
  the closure (the rehearsal and the real run must agree). After an update the pool is
  invalidated so it does not keep reaching the server as before the edit. On success the form closes,
  the list refreshes, the tint is applied and [`links::retry_pending`](crate::links::retry_pending) runs
  (a link may have been waiting for a connection to its server). **Save and open**, on a new connection's form
  (`saved-and-opened`), then opens it as a click in the list does (`select`). `CantStore` opens the keyring
  dialog, which saves again the same way; anything else is shown in `ConnectionEditor.error`.
- **Test** (`test_form`): validates the payload, asks for any missing
  passwords the form leaves blank, then `staged(unlock_secrets + preview)` builds the connection **as the
  form would save it, without saving**, and [`test_connection`](cachemire_core::connection::test_connection)
  pings it. Result goes to `test_ok` / `test_status`. An unknown host key opens the host-key dialog.
- **Delete**: removes the connection from the store, drops its pool (and tunnel), forgets its
  keyspace state and saved queries, runs the keyring cleanup on a blocking thread, and, when it was
  in use, resets the title bar.
- **Copy connection string** copies [`connection_string`](cachemire_core::connection::store::ConnectionStore::connection_string)
  (credentials included) to the clipboard.
- **Browse** beside the key opens a native file dialog on `~/.ssh`
  ([`browse_ssh_key`](crate::connections::browse_ssh_key)), shared with the cloud form.

[`refresh`](crate::connections::refresh) rebuilds the `ConnectionRowData` models (saved and cloud
rows) from the stores, marking the one the window shows, the ones parked in background tabs, and each row's
profile badge. A profile id that no longer exists counts as none.

## Connection profiles

[`profiles`](crate::connections::profiles) edits the *connection profiles* (name, tint, read-only, light theming)
stored in the settings. [`apply_tint`](crate::connections::profiles::apply_tint) tints the window (only the border of the connection pill and its two buttons for a light tint) for the
connection in use and sets `ConnectionState.read_only` (and forces the key panel non-editable)
using [`is_read_only`](cachemire_core::state::is_read_only). A profile cannot be deleted while a connection uses it
(the message lists up to three names, then `+N`). The tint enum has `to_tint` / `from_tint` as
exhaustive matches, so a colour added on one side fails to compile.

## Import and export

[`transfer`](crate::connections::transfer) is the `ConnectionTransfer` window.

- **File format**: `{exportedAtUtc, includesPasswords, count, connections: [...]}`; each
  connection has `id, name, connectionUrl, host, port, db, username, password, readOnly` and
  optional `ssh`, `kubernetes` and `profile` (`name, color, readOnly, lightTint`) objects. `host/port/db`
  are also written for older versions. A file that is just an array is accepted. A draft needs a name
  and a URL or host. A connection whose profile is gone is exported `readOnly`, as it is read here.
- **Profiles**: on import a profile is matched by name (case-insensitive) and made from the file's if
  none has it (`import_profile`); a read-only one in the file over a writable one here makes the
  connection itself read-only, so an import never turns a read-only connection writable.
- **Passwords**: exported as `null` unless "include passwords" is ticked; then
  `staged(unlock_secrets)` reads them first.
- **Import**: parsing happens off the UI thread; drafts are listed with "added as a copy" when the
  name is taken. Names are chosen once (`free_name`, case-insensitive) before the `staged` call so the
  rehearsal and the real run agree. `import_all` saves **all or none**, never activates, never merges
  or overwrites. A keyring failure uses the same dialog with `can_leave_out = true`.
- The write is [`persist::save`](cachemire_core::persist::save), so atomic.

## Cloud (AWS) in the UI

[`cloud`](crate::cloud) holds a [`Cloud`](crate::cloud::Cloud) in `app.cloud`: connected flag,
local profiles, selected profile, a `generation` counter and a pending [`resume`](crate::cloud::resume).

- **AWS pill** (title bar): signed out, it reads "Sign in to AWS" and calls `AwsAccount.clicked`; signed in,
  it shows the profile, and a click opens the profile list (where each profile's gear opens its account's settings).
  `AwsAccount.clicked` signed in signs out (bumping `generation`, clearing the cloud connections and
  disconnecting if one was in use); otherwise `aws::login` runs on the runtime, then the profiles are read. The browser sign-in page texts come from `t!` through `sign_in_page`.
  The window is raised afterwards ([`bring_to_front`](crate::cloud::bring_to_front)).
- **Profile pick** (`profile_selected`): clears the old listing, bumps `generation`, then
  [`aws::redis_connections`](cachemire_core::aws::redis_connections) lists the endpoints. The result is
  ignored if `generation` moved on meanwhile (stale listing). On success the settings prune what the account no longer
  has (`observe_cloud_listing`; the cleanups run on a blocking thread), `apply_cloud` gives each item its
  profile and tunnel, and `set_cloud_connections` makes them known for the run.
- **Profile list** (`AwsProfileDropdown`): a filter (`list_requested`, which fills `AwsAccount.profiles`; an edit scrolls back to the top),
  the three profiles used last (`remember_cloud_profile` dates each listing) then the others, each on one
  line with its account's connection profile and `SSH` when it has a tunnel (only what it has), a star, a gear, and "Sign out of AWS" at the bottom. A profile's
  account is the one listed now, the one it last listed, or its SSO `account_id` ([`account_of`](crate::cloud::account_of));
  with none known, it has no gear.
  The profiles are read at sign-in; the reload button beside the count (`reload_requested`) reads
  [`aws::profiles`](cachemire_core::aws::profiles) again and lists them with the same filter and chip.
- **Chips and pins**: `profile_row` also gives each profile its chip key (`profile:<id>`, `none`, `unknown`);
  `chip_lines` makes a chip per key in use (none when one key covers them all) and splits them into lines by
  an estimated width, since Slint has no wrapping layout. `AwsAccount.chip` is the one picked ("" for all):
  `chip_picked` saves it (`set_cloud_chip`), and `list` shows the saved one while it exists, so it outlasts a
  closed list and a restart. The star calls `pin_toggled`: `set_cloud_pinned` keeps the pinned names in the
  settings, in order, and a drag moves one (`pin_moved`, `move_cloud_pinned`). Pinned profiles leave `profiles` for `AwsAccount.pins`, drawn two per line above the
  list, with the same gear once their account is known; Enter in the filter box picks the first of them when the list is empty.
- **Resume**: [`resume`](crate::cloud::resume) is how the last session reaches a cloud
  connection: it signs in if needed, lists the profile, then calls `connect_to`, unless the user made another
  attempt in between (the stored `attempt` no longer equals the counter).
- **Cloud settings form** ([`cloud::settings`](crate::cloud::settings)): per account or per endpoint (an
  endpoint overrides its account), a connection profile and an SSH tunnel with three modes: inherit, none, custom. The tunnel
  secrets go through `staged(set_cloud_scope)` and the keyring dialog (without "leave out"). After saving,
  `reapply` re-applies the settings to the listing and invalidates every cloud pool so tunnels are rebuilt.

## Errors from this area

Every error reaches the user as text through [`Localize`](crate::error::Localize); the table gives
the place it appears. The core variants and their translation are covered in [errors](crate::wiki::errors).

| Where | Shown in |
|-------|----------|
| connect failure | title bar `status_detail`, `ssh_failed` for tunnel errors |
| form save / delete | `ConnectionEditor.error` |
| form test | `ConnectionEditor.test_status` (`test_ok` false) |
| import / export | `ConnectionTransfer.message` (`message_ok` false) |
| profile edit | `Preferences.error` |
| cloud sign-in / listing | `AwsAccount.error` |
| cloud settings | `CloudSettings.error` |
| write failure of the last-used time | the log only |

## Things noticed

- `connect_then` calls `crate::tabs::follow_connection` on every outcome except the early
  returns (missing secrets, host-key dialog); the dialogs' answers call it themselves.
- Settings `accept_new_ssh_host_keys` (off by default) is toggled from the Settings dialog in `src/settings.rs`;
  when on, the host-key dialog never appears for new keys.
