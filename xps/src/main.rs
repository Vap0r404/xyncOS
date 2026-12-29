//! xps, the xync packaging system.

mod btrfs;
mod db;
mod hooks;
mod package;
mod repo;
mod root;
mod transaction;
mod version;

use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand};

use root::Root;

#[derive(Parser)]
#[command(version, about = "The xync packaging system")]
struct Cli {
    /// Operate on the system installed in this directory
    #[arg(long, global = true, value_name = "PATH", default_value = "/")]
    root: PathBuf,

    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
pub struct InstallOptions {
    /// Replace existing files that no package owns
    #[arg(long)]
    overwrite: bool,

    /// Continue on the live root when dependencies are not in the repository
    #[arg(long)]
    ignore_missing_deps: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Download the repository index
    Sync,
    /// Search package names and descriptions
    Search { query: String },
    /// Show details of a package
    Info { package: String },
    /// Install packages and their dependencies
    Install {
        #[arg(required = true)]
        packages: Vec<String>,
        #[command(flatten)]
        options: InstallOptions,
    },
    /// Upgrade all outdated packages
    Upgrade {
        #[command(flatten)]
        options: InstallOptions,
    },
    /// Remove packages
    Remove {
        #[arg(required = true)]
        packages: Vec<String>,
    },
    /// List snapshots, or restore one by id or name
    Rollback { snapshot: Option<String> },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if matches!(cli.command, Command::Sync | Command::Install { .. }) {
        std::fs::create_dir_all(&cli.root)?;
    }
    let root = Root::open(&cli.root)?;
    match cli.command {
        Command::Sync => repo::sync(&root),
        Command::Search { query } => repo::search(&root, &query),
        Command::Info { package } => repo::info(&root, &package),
        Command::Install { packages, options } => transaction::install(&root, &packages, &options),
        Command::Upgrade { options } => transaction::upgrade(&root, &options),
        Command::Remove { packages } => transaction::remove(&root, &packages),
        Command::Rollback { .. } if !root.is_live() => {
            bail!("rollback only works on the live root")
        }
        Command::Rollback { snapshot: None } => btrfs::list(),
        Command::Rollback { snapshot: Some(id) } => btrfs::rollback(&id),
    }
}
