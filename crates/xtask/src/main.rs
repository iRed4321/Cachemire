//! Cachemire's own development tasks, run as `cargo xtask <task>` (see `cargo xtask --help`): the
//! translation files, the end-to-end tests, the wiki, the installer test and a local install. Releases
//! and packages are `cargo lacet`'s (https://github.com/iRed4321/lacet).

mod e2e;
mod i18n;
mod install;
mod installer_test;
mod tools;
mod wiki;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(bin_name = "cargo xtask", about = "Development tasks for Cachemire")]
struct Cli {
    #[command(subcommand)]
    task: Task,
}

#[derive(Subcommand)]
enum Task {
    /// Extract the UI texts and merge them into each language's .po
    I18n,
    /// Run the end-to-end tests against a throwaway Redis server and cluster: in Docker, else a local
    /// redis-server, else WSL's (or the ones `CACHEMIRE_E2E_REDIS` and `CACHEMIRE_E2E_CLUSTER` name)
    E2e {
        /// How to start the server and cluster
        #[arg(long, value_enum, default_value = "auto")]
        server: e2e::Via,
        /// More arguments for `cargo nextest run` (`-- --profile ci`, `-- --no-fail-fast`)
        #[arg(last = true)]
        nextest_args: Vec<String>,
    },
    /// The real MSI (`cargo lacet msi`) around a stand-in app (`installer-test`), quick to build, to try the installer; in target/installer-test
    BuildInstallerTest {
        /// The version to build it as, any one (e.g. 1.2.0 or 1.3.0-beta.2)
        #[arg(long)]
        version: String,
    },
    /// The docs of both crates and the wiki chapters (`target/doc`), their Mermaid and Graphviz diagrams included
    Wiki {
        /// Open the home page in the browser
        #[arg(long)]
        open: bool,
    },
    /// Cargo install plus the desktop entry and icons (Linux) or the Start menu shortcut (Windows)
    Install {
        /// Linux only: install just the desktop entry and icons
        #[arg(long)]
        skip_binary: bool,
    },
}

fn main() {
    let result = match Cli::parse().task {
        Task::I18n => i18n::run_task(),
        Task::E2e { server, nextest_args } => e2e::run_task(server, nextest_args),
        Task::BuildInstallerTest { version } => installer_test::run_task(&version),
        Task::Wiki { open } => wiki::run_task(open),
        Task::Install { skip_binary } => install::run_task(skip_binary),
    };
    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
