# Changelog

Every stable release of Cachemire; `Unreleased` is what the next one brings. Betas aren't listed: their notes are on the [releases page](https://github.com/iRed4321/Cachemire/releases).

## Unreleased

### Added

- **Connection list**: a setting (General) only shows the pinned AWS connections of the current AWS profile; the other pinned connections always show
- **AppImage**: AppImageUpdate and similar tools can update it, from the version after this one
- **Connection list**: drag a pinned connection or AWS profile to move it among the others
- **Settings**: a button in About opens the log folder, and the Experimental page is now called Advanced
- **Notifications**: messages in the window's bottom right corner, sliding out when dismissed or, without a button, after 5 seconds without the pointer on them: Cachemire was updated (with a link to the release), a key export ended, something failed, a link can't be opened yet, the install was switched
- **Updates**: an update found at startup is offered in a notification, with its install button on Windows, instead of opening Settings; the last connection no longer waits for it
- **Windows**: a first install is now for you only, with no administrator prompt; a box on its first page installs for every user
- **Windows**: Settings, About can switch between an install for every user and one for you only, which needs no administrator to update
- **Windows**: with an install for you only, or the portable version, updates can download and install themselves in the background
- **Windows**: an update installed in the background puts a "Restart to update" button in the title bar, which opens the new version
- **Table view**: edit a cell with the pencil shown on the selected one, or F2; only that cell changes in the value
- **Theme**: pick a dark and a light theme; following the system (the default), Cachemire switches between them as its mode changes, or stays dark or light
- **Kubernetes**: a setting (Tunnels) picks the image of the temporary relay pods of connections that name none
- **Linux**: a Flatpak bundle is released beside the .deb and the AppImage
- **Connections**: "Save and open" in the new connection form saves the connection and connects to it at once

### Changed

- **Refresh**: one refresh button, above the key tree, reloads both the keys and the open key; F5 does it too (changeable in Settings, Key bindings)
- **Key header**: a copy button copies the key's name, in place of the refresh button; clicking the name only selects text now
- **Key tabs**: when a key can't be loaded, a notification says why
- **Settings**: the SSH profiles page is now called Tunnels
- **Scrolling**: lists, pages and editors fade out at an edge with more to scroll to, even while their scroll bar is hidden
- **Kubernetes**: temporary relay pods run busybox 1.38 by default

### Fixes

- **Connection**: going back to a connection during a long export or search no longer reopens it, stopping that work
- **Connection**: the first click after the server closed an idle connection, or after a sleep, no longer fails
- **Connection**: switching to another connection stops the key listing still running for the one left
- **Connection**: switching connection closes the one left, its SSH tunnel or relay pod included, once its work ends
- **Connection**: connecting or disconnecting no longer fails when the connections file can't be written
- **Connection form**: the buttons no longer run out of the window when confirming a deletion
- **Connection import**: connections keep their profile (read-only, tint) and Kubernetes settings through an export and import
- **Connection list**: pinned connections and AWS profiles can be edited, with a button next to their star
- **Connection list**: an AWS profile's connections show as soon as they're listed, without reopening the list
- **Connection profiles**: a deleted or lost profile now leaves its connections read-only; a profile AWS entries use can't be deleted
- **Export**: "Export every field" and the table's CSV hold the whole key, not only the rows loaded
- **Export**: the CSV gets a column for every key a row has, not only those all rows share
- **Export**: JSON exports and copies keep numbers as stored (`10.10`, big integers); the view shows `1.0` and `1e300` as written
- **Export**: cancelling or failing an export no longer deletes the file it was going to replace
- **Key tabs**: a hash whose fields expire or are deleted while scrolling no longer repeats or skips fields
- **Key tabs**: editing or renaming a hash field keeps the field's expiry (Redis 7.4+, Valkey 9)
- **Key tabs**: listing a big hash's fields on Redis before 7.4 no longer downloads every value
- **Key tabs**: an internal error while showing a hash page no longer stops the rest of the hash from loading
- **Key tabs**: a JSON path applied while a hash is still loading keeps every page
- **Key tabs**: a JSON path that matches nothing says so in the table view, not that there is nothing to show
- **Key tree**: the right-click menu's delete confirmation fits in French too
- **Key tree**: a folder delete, rename or new key acts on the connection it was asked on, even after switching
- **Key tree**: the name dialog stays open while saving; renaming a key not yet saved checks the server first
- **Key tree**: renaming a big folder is several times faster; a large open folder no longer slows the window
- **Kubernetes**: after the computer sleeps, EKS and relay pod connections work again at once instead of failing for minutes
- **Linux**: the .deb names the system libraries it needs, so it no longer installs where it can't start
- **Redisql**: picking a completion right after an edit, or on names like `İstanbul`, no longer crashes the app
- **Redisql**: `SELECT *, id` lists every field instead of an empty `*.*` column
- **Search**: a key that changes type mid-search no longer hides its 49 neighbours; searches work through cluster proxies
- **Security**: on Linux the data and log folders are now readable by their owner only
- **Settings**: saving settings and connections no longer pauses the window; a failed save shows a notification
- **Title bar**: a long address no longer runs out of the connection's details
- **Tunnels**: one failed incoming connection no longer cuts a cluster node off for the rest of the session
- **Value editor**: a number field changed to text is saved without quotes; Windows line ends survive editing as text
- **Window**: tooltips and short messages raised from a dialog now show above it, not behind
- **Window**: Ctrl+W, Ctrl+F, F5 and Ctrl+P no longer act on the window behind an open dialog
- **Windows**: uninstalling with "delete my data" also removes the saved passwords from the Credential Manager
- **Windows**: an update from Settings always checks its download, and says if the installer failed or was cancelled

## 3.4.1 - 2026-12-13

### Fixes

- **Connection**: TLS (`rediss://`) and Kubernetes connections no longer fail with a crash at connecting
- **Security**: p521 and ecdsa updated, protecting P-521 SSH keys, fixing RUSTSEC-2026-0662

## 3.4.0 - 2026-12-07

### Added

- **Clusters**: Redis and Valkey clusters are supported, even through an SSH tunnel; AWS ones are listed too
- **Kubernetes**: connect to a server inside a Kubernetes cluster, through a relay pod if needed (yours, or a temporary one); the password can come from a Secret
- **EKS**: sign in with an AWS profile, without kubeconfig or AWS CLI; "Find Redis…" lists a cluster's Redis servers and fills in the connection
- **Connection list**: search, pinned connections, profile filters and more details on each connection; Ctrl+P opens it
- **Title bar**: the connection's status, name and address, with a menu to copy, reconnect, edit or disconnect
- **Table view**: right-click a row to open it in the fields view
- **Accessibility**: screen readers can read and use the whole interface
- **Keyboard**: Tab reaches every control, and the arrow keys move through the key tree, tables and search results
- **Windows**: updating from the app shows only a progress bar, then reopens Cachemire
- **Windows**: `cachemire` works in Win+R, and the installer asks about both shortcuts on its first page
- **Windows**: a setting makes Windows wait before shutting down while Cachemire is open

### Fixes

- **AppImage**: runs on older Linux distributions too, as it now carries its own glibc and libraries
- **Memory**: big hashes and background tabs use much less memory, and freed memory goes back to the system
- **Updates**: at startup, the last connection waits until the update is installed or turned down
- **Window**: moving it to a screen with another scale no longer crashes Cachemire or gives the window a wrong size
- **Windows**: shutting down or restarting no longer waits on Cachemire, which saves its tabs and closes
- **Windows**: an update no longer asks again about the shortcuts

## 3.3.5 - 2026-12-07

### Fixes

- **Linux**: the .deb package and the AppImage start again on Ubuntu 24.04 and Debian 13

## 3.3.4 - 2026-12-07

### Fixes

- **Dependencies**: the libraries it's built on are updated (aws-sdk-sts, getrandom, redis and 57 more)
- **Security**: curve25519-dalek and serde_json updated, fixing RUSTSEC-2026-0620, RUSTSEC-2026-0649 and RUSTSEC-2026-0650

## 3.3.3 - 2026-11-30

### Fixes

- **Dependencies**: the libraries it's built on are updated (aws-config, aws-sdk-elasticache, aws-sdk-sso and 10 more)

## 3.3.2 - 2026-11-23

### Fixes

- **Dependencies**: the libraries it's built on are updated (aws-config, aws-sdk-elasticache, aws-sdk-sso and 38 more)
- **Security**: rsa updated, fixing RUSTSEC-2023-0071

## 3.3.1 - 2026-11-22

### Fixes

- **Security**: the `url` library is updated past a crash on crafted `blob:` URLs (RUSTSEC-2026-0592)

## 3.3.0 - 2026-11-22

### Added

- **Settings**: categories on the side, a search across every setting, and an About page (the title bar's **i**)
- **Appearance** (Settings, Display): dark and light themes (Nord, Dracula, Catppuccin, Gruvbox, Solarized...), their own syntax colors, any installed font for the interface and the values, and the zoom the app starts at
- **Key bindings** (Settings): every shortcut listed, and the app's own can be given other keys
- **Key header**: one row with a single search box for fields and values (Tab or `f:` / `v:` picks where, `$` or `.` filters the JSON), searches kept as colored pills, and an **Export…** menu
- **YAML, XML and raw text**: values can be shown, edited and formatted as YAML, XML or raw text, and the table view makes columns from them
- **Links**: copy a `cachemire://` link to a key or one of its fields; opening it goes there, on the right connection
- **SSH host keys**: a new server's key is shown with its fingerprint to trust or refuse, and `~/.ssh/known_hosts` is used
- **Read-only**: a connection or a connection profile can block every write to Redis (the default Production profile does)
- **Light theming**: a connection profile can tint only the connection bar instead of the whole window
- **Safer edits**: deleting a folder asks first, and saving a value that changed in Redis meanwhile offers to reload or overwrite
- **Passwords without a keyring**: Cachemire asks before saving one in clear text, or asks for it at each connection instead
- **Also**: new tabs can open in the table view, the tree's menu copies a key's name, and the Windows portable zip keeps its data next to the exe

### Changed

- **AWS**: one title bar button to sign in and pick a profile, with a filter, recent and pinned profiles, a remembered filter by connection profile, and a reload of the AWS config. ElastiCache clusters in cluster mode are no longer listed
- **Text selection**: a double click selects a word, a triple click a paragraph, and Shift+click extends the selection
- **TLS**: `rediss://` connections also trust the certificate authorities installed on your computer

### Fixes

- **Connection**: `valkey://` URLs are accepted, and a TLS server behind an SSH tunnel is checked against its real name
- **Dialogs**: scrolling over a dialog or an open menu no longer scrolls the view behind it
- **Export**: a failed export no longer leaves a half-written file, and non-UTF-8 key names are kept exactly
- **Performance**: big queries and key exports no longer slow the rest of the app down
- **Query**: a string over 16 MB is refused with a clear message instead of being read whole
- **Search**: accented letters are found however they're stored, in key and instance searches
- **Security**: SSO ignores refusals from other sign-ins, exported keys are private, secrets are wiped and kept out of logs
- **Tabs**: search and query tabs no longer ignore Enter or Run after a while
- **Values**: binary values show their bytes as `\xNN` and an edit can no longer damage them

## 3.2.2 - 2026-11-16

### Fixes

- **Dependencies**: the libraries it's built on are updated (aws-config, aws-runtime, aws-sdk-elasticache and 34 more)

## 3.2.1 - 2026-11-09

### Fixes

- **Dependencies**: the libraries it's built on are updated (aws-smithy-runtime-api, aws-smithy-types, russh and 28 more)

## 3.2.0 - 2026-11-02

### Added

- **Value editor**: a row's pencil button edits its value as JSON, with line numbers and colors, then saves it to Redis. The **+** button adds a field to a hash, and a field can be renamed or deleted
- **Keyspace**: right-click a key or folder to rename or delete it, or the empty space to add a key. A connection's open folders come back when you return to it
- **Table view**: click a cell and move with the arrow keys; **Ctrl+C** copies its value
- **Restore the last connection** (Settings, off by default): at startup, Cachemire reopens the connection it was closed on, with its tabs and folders
- **Large values**: hash fields are shown up to 4 MB (was 128 KB), and strings over 10,000 bytes are shortened on screen; bigger values can still be opened, saved or copied whole

### Fixes

- **App**: a second launch says Cachemire is already open; a failed task no longer leaves a dialog or button stuck busy
- **Connection**: recovers from dropped SSH tunnels and silent disconnects, waits through a slow keyring prompt, and handles failed switches cleanly
- **Export**: unreadable keys are skipped and counted, folder exports never overwrite existing files, and failed copies or saves are reported
- **Keyspace**: keys your Redis user can't read no longer stop the tree or a search; results no longer list keys twice
- **Performance**: exports and searches no longer stall Redis on big keys or strings; big keyspaces and hashes don't freeze the window
- **Query**: big joins no longer run out of memory, rows no longer repeat, and re-run or closed queries stop reading Redis
- **Query**: `'it''s'` finds it's, a result capped at 5,000 rows says so, and completion no longer offers `OR`
- **Saved data**: an unreadable settings or connections file is never overwritten, and settings saved by a newer version are kept
- **Security**: data files, exports and opened values are readable by your user only; CSV exports can't trigger spreadsheet formulas
- **SSH profiles**: a changed password is now kept after restarting
- **Table view**: shows every shared key, copies exactly the ticked rows, and keeps updating during a search
- **Updates**: a corrupted installer download is caught before installing, and the administrator prompt comes up sooner
- **Values**: long values no longer crash the app, nor show the previous key's data after switching; truncated streams say so
- **Window**: scrollbars are easier to grab, and on Windows moving or resizing no longer stops working until a restart

## 3.1.3 - 2026-11-02

### Fixes

- **Dependencies**: the libraries it's built on are updated (aws-sdk-elasticache, aws-sdk-sso, aws-sdk-ssooidc and 26 more)

## 3.1.2 - 2026-10-27

### Fixes

- **Dependencies**: the libraries it's built on are updated (aws-config, aws-credential-types, aws-runtime and 68 more)
- **Security**: crypto-bigint and ctutils updated, fixing RUSTSEC-2026-0385 and RUSTSEC-2026-0387

## 3.1.1 - 2026-10-22

### Fixes

- **Security**: tokio updated, fixing RUSTSEC-2026-0384

## 3.1.0 - 2026-10-22

### Added

- **Export** of a single key or folder now asks where to save the file and lets you rename it, with the usual name filled in
- **Check for Updates at startup** (Settings, off by default): when a newer version is out on the channel you picked, the info window opens at startup to offer it, with a one-click install on Windows and a link to the release page on Linux
- **AWS**: the SSO sign-in is remembered between launches and shared with the AWS CLI (in `~/.aws/sso/cache`), so the browser only opens again once it has run out; it also uses the CLI's current browser sign-in, which comes back to Cachemire by itself
- **Table view**: every column holding plain text, numbers or booleans has a small triangle in its title: click it to sort the rows in natural order (`item2` before `item10`), click again to flip between ascending and descending; on a hash, the Field column's triangle flips the order of the whole hash, as in the field list
- **Hints** on every icon button, saying what it does when hovered

### Fixes

- **Appearance**: the logo shown when no key is open now takes the connection profile's colors
- **AWS**: browser sign-in no longer fails with "No access" when the first profile's role isn't granted to you
- **Connection**: IPv6 addresses (`redis://[::1]:6379`) now work, directly or through an SSH tunnel
- **Export**: on Windows, keys differing only by case (`User`, `user`) no longer overwrite each other
- **Export**: a key deleted during an export no longer leaves an empty file
- **Query**: `alias.` completion now finds the right key in queries holding letters like `ẞ` or `İ`
- **Query**: a second `WHERE`, `SELECT` or `LIMIT` is now an error instead of being silently dropped
- **Search**: typing an unclosed `[` in the key tree's search no longer crashes the app
- **Search**: find-in-value and match highlighting now ignore case on lines holding `İ` or `ẞ`
- **Security**: TLS library behind `rediss://` and AWS updated, fixing four vulnerabilities (RUSTSEC-2026-0346 to 0349)
- **Security**: TLS checks behind `rediss://` and AWS no longer trust distrusted intermediate certificates (RUSTSEC-2026-0381, RUSTSEC-2026-0382)
- **Updates**: the update check falls back to the releases feed when GitHub's API answers with a 403 error
- **Window**: on Windows, the taskbar's hover preview now shows the Cachemire icon
- **Window**: the window can no longer shrink below 720 px, where its layout stops fitting
- **Window**: under 960 px wide, the title bar's connection pill shrinks to the connection's name
- **Window**: when maximized, the screen edges no longer resize the window, so the top-right corner hits Close

## 3.0.0 - 2026-10-15

The first public release of Cachemire! Versions 1 and 2 were internal tools, never published. 3.0.0 is a complete rewrite in Rust: a fast, native app for Windows and Linux, polished to be shared.

Cachemire is made for Redis hashes full of JSON: read each value as colored JSON, filter them all with a JSON path, and lay the matches out as a table.

### Browse and read

- **Key tree** built from the `:` in key names, usable right away while it loads in the background, searchable with plain text or Redis globs
- **Every Redis type**: string, hash, list, set, sorted set and stream, with the type and TTL in the key header. Big hashes load page by page as you scroll
- **Colored JSON**, one line per field while collapsed and pretty-printed when expanded. Copy, open or download any value
- **Field search** by name, value or both, and find-in-value inside an open field
- **Large values stay light**: a field over 128 KB shows its size instead of being downloaded, and is read only when you open, save or copy it

### Filter and tabulate

- **JSON path filter** (`records.*.name`, `..label`), completed from the loaded values
- **Table view** with resizable columns; copy the selected rows as a JSON array, or export to CSV

### Search and query across keys

- **Instance-wide search** through every key's name, field names and values
- **Redisql**, a small SQL-like query language to pull rows out of JSON keys and join them, with error marks, completion, run history and saved queries

### Connect

- `redis://` and `rediss://` (TLS) connection URLs, tested before saving
- **SSH tunnels** with a password, a private key or both, and remembered host keys
- **AWS**: sign in with your `~/.aws` profiles (SSO included) and list the ElastiCache endpoints
- **Connection profiles** that tint the app with a color, so you always know you're on production
- Passwords kept in the OS credential store; import and export of connections as JSON

### And also

- Tabs for keys, searches and queries, each remembering its filters and scroll position
- English and French, switched without a restart
- Updates checked from the app, installed in one click on Windows

### Known limits

- Cluster mode isn't supported yet: such a server is refused with a clear message
- Cachemire only reads: editing keys and values is planned
