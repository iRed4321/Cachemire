<div align="center">

**English** · [Français](docs/README.fr.md)

<img src="resources/icon.svg" alt="Cachemire" width="128" height="128">

# Cachemire

**Knit-pick your cache!**

Made for Redis hashes full of JSON: read each value as colored JSON, filter them all with a JSON path, and lay the matches out as a table you can export to CSV. Redisql, a small SQL-like query language, pulls rows out of several keys and joins them together. Works through SSH tunnels, inside Kubernetes clusters and with AWS ElastiCache.

<p>
  <a href="https://github.com/iRed4321/Cachemire/releases/latest"><img alt="Stable release" src="https://img.shields.io/github/v/release/iRed4321/Cachemire?label=stable"></a>
  <a href="https://github.com/iRed4321/Cachemire/releases"><img alt="Latest release" src="https://img.shields.io/github/v/release/iRed4321/Cachemire?include_prereleases&label=latest"></a>
  <a href="https://github.com/iRed4321/Cachemire/releases"><img alt="Downloads" src="https://img.shields.io/github/downloads/iRed4321/Cachemire/total"></a>
  <a href="https://github.com/iRed4321/Cachemire/actions/workflows/release.yml"><img alt="Release build" src="https://img.shields.io/github/actions/workflow/status/iRed4321/Cachemire/release.yml"></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/github/license/iRed4321/Cachemire"></a>
  <br>
  <a href="https://www.rust-lang.org"><img alt="Rust" src="https://img.shields.io/badge/Rust-dea584?logo=rust&logoColor=black"></a>
  <a href="https://slint.dev"><img alt="Slint" src="https://img.shields.io/badge/UI-Slint-2379f4"></a>
  <img alt="Platforms: Windows and Linux" src="https://img.shields.io/badge/platform-Windows%20%7C%20Linux-informational">
</p>

</div>

---

<p align="center">
  <img src="docs/screenshots/table-view.png" alt="A hash of JSON values shown as a table, one column per JSON key" width="45%">
  &nbsp;
  <img src="docs/screenshots/fields-view.png" alt="The same kind of hash as fields, one expanded to pretty-printed JSON" width="45%">
</p>

> **Built around my own use case.** Not all of Redis's features and types are supported yet: the rest will come progressively.

## Features

### Browse and read

- 🌳 **Key tree** built from the `:` in key names (`app:users:42` becomes `app` › `users` › `42`). It loads in the background, so it is usable right away and fills in as it goes. Search it with plain text or Redis globs (`user:*`).
- 📦 **Every Redis type**: string, hash, list, set, sorted set and stream, with the type and TTL in the key header. Big hashes load page by page as you scroll.
- 🎨 **Colored JSON**: one line per field while collapsed, pretty-printed when expanded. Select and copy text, or copy, open and download a value as JSON.
- 🔍 **Field search**: match fields by name, value or both, and find text inside an open value.

### Filter and tabulate

Type a JSON path starting with `$` in the key's search box and press <kbd>Enter</kbd>:

```
$.records               one key
$.records.*.name        the name of every record
$.records[0].address.city an array index
$..label                a key at any depth
```

The path is completed from the loaded values. Show the result as a **field/value list** or a **table** with resizable columns, copy selected rows as a JSON array, or export to CSV.

### Search and query across keys

- 🧭 **Search** the whole instance: a piece of text (case and accents ignored) looked for in every key's name, field names and values.
- 🧮 **Redisql**, a small query language to pull rows out of keys that hold JSON and join them like SQL:

  ```
  FROM KEY 'orders:items' AS i
  JOIN KEY 'products' AS p ON i.productId = p.id
  WHERE i.qty IN [1, 2, 3]
  SELECT i.productId, p.label, i.qty
  LIMIT 100
  ```

  The editor marks errors in place, completes keywords, keys and `alias.field`, keeps your run history, and lets you save named queries. Results open like any key, so filters, views and exports all work on them.

### Edit

- ✏️ **Value editor**: a row's pencil opens its value as JSON, with line numbers and colors, and saves it back to Redis once it is valid. A string key is rewritten whole, its TTL kept; hash fields can be added, renamed and deleted from the same window. In the table view, the selected cell's pencil (or <kbd>F2</kbd>) edits that cell alone.
- 🗂️ **Keys and folders**: right-click the tree to add a key, or to rename or delete a key or a whole folder.

### Tabs

Open keys, searches and queries in tabs. Drag them around; each remembers its filters and scroll position, and each connection keeps its own set.

### Connect

- **Connection URL**: `redis://user:pass@host:6379/0`, or `rediss://` for TLS. Test it before saving.
- 🔐 **SSH tunnels** with a password, a private key, or both. A server's host key is shown for you to trust the first time (or trusted from `~/.ssh/known_hosts`), then refused if it changes. SSH profiles let you share one login across tunnels.
- ☸️ **Kubernetes**: reach a server that only lives inside a Kubernetes cluster, signed in with your kubeconfig (context and namespace to choose), the way `kubectl port-forward` does. A Service with no pods behind it, or a server outside the cluster, is reached through a relay pod: one of your choice that has socat, nc or bash, or a small temporary one Cachemire starts while connected and deletes afterwards. An EKS cluster is signed in to with an AWS profile, no kubeconfig nor AWS CLI needed; "Find Redis…" lists a cluster's Services that look like Redis servers, and the password can come from a Kubernetes Secret.
- 🎛️ **Connection profiles**: a name and a color that tints the app while connected, so you always know you're on `Production`.
- ☁️ **AWS**: sign in with your local `~/.aws` profiles (SSO included) and list their ElastiCache endpoints and EKS clusters.
- 📥 **Import / Export** your connections as JSON, with or without passwords.
- 🔗 **Shareable links**: the link button beside a key's name copies a `cachemire://` link to the key, with its filter or one of its fields, and never a login or password. Opening it goes to that key on the matching saved connection or AWS endpoint. The Windows installer and the .deb register these links; an AppImage only does once it is integrated into the desktop.
- 🧩 **Clusters**: point at any node of a Redis or Valkey cluster (or an ElastiCache configuration endpoint) and browse, search and edit the whole keyspace, through an SSH tunnel or inside Kubernetes too.

### Safe by default

- 🛡️ Passwords go to the OS credential store (Credential Manager or Secret Service). If it is unavailable, Cachemire asks before keeping a password in its data file, and can instead save without it and ask for it when you connect.
- 🔑 An SSH server's host key is never trusted silently: you see its fingerprint first, keys in `~/.ssh/known_hosts` are honoured, and a key that changes is refused.
- 🔒 **Read-only profiles and connections**: tick *Read-only* on a connection profile, or on a single connection, and nothing can be written to Redis through it. The default `Production` profile is read-only.
- Deleting a folder asks first, with the number of keys it will remove.
- A value that changed in Redis while you were editing it is never overwritten silently: you choose to cancel, reload it or overwrite it.

### Polish

♿ **Accessibility**: screen readers (Orca, NVDA, Narrator) read every button, box, tab, list row and message, and <kbd>Tab</kbd> with <kbd>Enter</kbd> or <kbd>Space</kbd> reaches and uses the controls, a blue ring showing which one has the focus. The arrow keys move through the key tree (Right and Left open and close folders), tables and search results.

Zoom with <kbd>Ctrl</kbd>+<kbd>+</kbd>/<kbd>-</kbd>/<kbd>0</kbd> or <kbd>Ctrl</kbd>+scroll. ⌨️ **Configurable key bindings**. 🌍 **English and French**, following your system or chosen in **Settings**, switched without a restart.

## Install

Download the file for your system from the [releases page](https://github.com/iRed4321/Cachemire/releases/latest):

| System | File | What it is |
|---|---|---|
| Windows | `Cachemire-<version>-x64.msi` | the installer, for you only or for every user: Start menu entry, `cachemire://` links, updates |
| Windows | `Cachemire-Portable-<version>-x64.zip` | the portable exe: unzip it and run it |
| Linux (Debian, Ubuntu) | `cachemire_<version>-1_amd64.deb` | install it with `sudo apt install ./cachemire_<version>-1_amd64.deb` |
| Linux (any distribution) | `Cachemire-<version>-x86_64.AppImage` | make it executable (`chmod +x`) and run it |
| Linux (any distribution) | `Cachemire-<version>-x86_64.flatpak` | install it with `flatpak install --user ./Cachemire-<version>-x86_64.flatpak`, which also fetches the Freedesktop runtime from Flathub |

**Updates**: on Windows, **Settings › About** checks for a new version and installs it: an install for you only (the default) or the portable version replaces itself, in the background if you ask, and an install for every user runs its installer. On Linux, it opens the release page, from where you download the new file; the AppImage can also be updated by AppImageUpdate, Gear Lever and similar tools, and the Flatpak by installing the new file over it. With the automatic check (at start, then every hour), a new version is offered in a notification, in the bottom right corner; the first start after an update shows another, with a link to what's new.

## Build from source

You need a recent stable **Rust**. On Linux, you also need a running Secret Service and Wayland or X11, and these
packages to build (Debian and Ubuntu names):

```sh
sudo apt install pkg-config libfontconfig1-dev libfreetype6-dev libxkbcommon-dev libxkbcommon-x11-dev \
  libwayland-dev libx11-dev libxcb1-dev
```

```sh
cargo run --release
```

Add a connection from the title bar (**New connection…**), pick it, and browse. To try it locally: `docker run --rm -p 6379:6379 redis:7`, then add `redis://127.0.0.1:6379`.

| Command | For |
|---|---|
| `cargo run` | debug: quickest to compile, slowest to run |
| `cargo run --profile fast` | optimized, no LTO: rebuilds in seconds, good for trying the real thing |
| `cargo run --release` | LTO, stripped: the one to ship |

`cargo test` runs the unit tests and the headless UI ones. `cargo xtask e2e` runs the end-to-end tests: the app and its core against a throwaway Redis server, a local `redis-server` (or `valkey-server`) if there is one, else Docker's `redis:7.4-alpine`, else on Windows the `redis-server` of WSL. Each test takes an emptied database of its own.

Installers are built with `cargo lacet build windows` (MSI and portable zip), `cargo lacet build deb`, `cargo lacet build appimage` and `cargo lacet build flatpak` (or all three from one build with `cargo lacet build linux`), [lacet](https://github.com/iRed4321/lacet) being installed with `cargo install --git https://github.com/iRed4321/lacet cargo-lacet --locked`.

To try the MSI alone, `cargo xtask build-installer-test --version 1.2.0` packs a stand-in app, quick to build, as any version; on GitHub, run the *Installer test* workflow and download its artifact.

## Your data

Saved in your user data folder (`%APPDATA%\Cachemire` or `~/.local/share/Cachemire`): your connections, settings, saved queries, SSH host keys and query history. The portable Windows zip keeps everything in a `data` folder beside the executable instead.

## About this project

Most of Cachemire's code was written by AI ([Claude Code](https://claude.com/claude-code)), under my direction and review.

## License

Cachemire is free software under the [GNU GPL v3](LICENSE). You can use it and fork it freely; if you redistribute a version, it must stay under the same license, with its source and credit to the original author.

Bundled fonts: [Roboto](resources/fonts/Roboto-OFL.txt) and [JetBrains Mono](resources/fonts/JetBrainsMono-OFL.txt), under the SIL Open Font License.
