//! xps, the xync packaging system.

mod btrfs;
mod build;
mod db;
mod hooks;
mod package;
mod repo;
mod root;
mod sign;
mod sources;
mod transaction;
mod version;

use std::num::NonZeroUsize;
use std::path::PathBuf;

use anyhow::{Result, bail, ensure};
use clap::{ArgGroup, Args, Parser, Subcommand};

use repo::Repo;
use root::{Root, is_superuser};
use sources::{Invoker, Spec, become_root};

#[derive(Parser)]
#[command(version, about = "The xync packaging system")]
struct Cli {
    /// Operate on the system installed in this directory
    #[arg(long, global = true, value_name = "PATH", default_value = "/")]
    root: PathBuf,

    #[command(subcommand)]
    command: Command,
}

#[derive(Args, Default)]
pub struct InstallOptions {
    /// Replace existing files that no package owns
    #[arg(long)]
    overwrite: bool,

    /// Continue on the live root when dependencies are not in the repository
    #[arg(long)]
    ignore_missing_deps: bool,
}

impl InstallOptions {
    fn args(&self) -> Vec<&'static str> {
        let flags =
            [(self.overwrite, "--overwrite"), (self.ignore_missing_deps, "--ignore-missing-deps")];
        flags.into_iter().filter(|(is_set, _)| *is_set).map(|(_, flag)| flag).collect()
    }
}

#[derive(Subcommand)]
enum Command {
    /// Download the repository index, and the lists of the other sources
    Sync {
        /// Only the lists of the other sources, which does not need root
        #[arg(long)]
        others: bool,
        /// Only for xps itself: only the repository index
        #[arg(long, conflicts_with = "others", hide = true)]
        ours: bool,
    },
    /// Search names and descriptions in all sources
    Search {
        /// A text, or SOURCE:TEXT to see everything that one source has
        query: String,
    },
    /// Show details of a package
    Info {
        /// A name, or SOURCE:NAME
        package: String,
    },
    /// List what is installed, or compare the sources of one program
    List { package: Option<String> },
    /// Choose which source of a program starts when you type its name
    Default {
        package: String,
        /// xyncos, flathub, arch, debian or nix
        source: String,
    },
    /// Start a program from one source, whatever the default is
    Run {
        /// SOURCE:NAME, for example arch:git
        program: String,
        /// Passed on to the program
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Install packages and their dependencies
    Install {
        /// Names of packages, SOURCE:NAME for flathub, arch, debian or nix, or paths of .xps files
        #[arg(required = true)]
        packages: Vec<String>,
        #[command(flatten)]
        options: InstallOptions,
    },
    /// Upgrade all outdated packages
    Upgrade {
        /// Also what is from the other sources
        #[arg(long)]
        all: bool,
        /// Only what is from the other sources, which does not need root
        #[arg(long, conflicts_with = "all")]
        others: bool,
        #[command(flatten)]
        options: InstallOptions,
    },
    /// Remove packages
    Remove {
        /// Names of packages, or SOURCE:NAME
        #[arg(required = true)]
        packages: Vec<String>,
    },
    /// Only for xps itself: after root changed packages, update what the user has
    #[command(hide = true)]
    Refresh,
    /// List snapshots, or restore one by id or name
    Rollback { snapshot: Option<String> },
    /// Delete the oldest snapshots
    Prune {
        /// How many to keep, instead of `keep_snapshots` in the configuration
        #[arg(long, value_name = "N")]
        keep: Option<NonZeroUsize>,
        /// Only show what would be deleted
        #[arg(long)]
        dry_run: bool,
    },
    /// Build a package from a recipe, into the current directory
    Build {
        /// The recipe
        #[arg(default_value = "xps.toml")]
        recipe: PathBuf,
        /// Install the package too
        #[arg(long)]
        install: bool,
        /// Do not check that what the build needs is installed
        #[arg(long)]
        no_check: bool,
        /// Sign the package with the secret key in this file, and write the signature to FILE.sig
        #[arg(long, value_name = "FILE")]
        sign_key: Option<PathBuf>,
        /// Only for xps itself: do the part that is not trusted, and leave the package here
        #[arg(long, value_name = "DIR", hide = true)]
        into: Option<PathBuf>,
    },
    /// Print a new pair of keys to sign a repository with
    Keygen,
    /// Write the signature of a file, such as repo.toml, to FILE.sig
    #[command(group(ArgGroup::new("key").required(true)))]
    Sign {
        file: PathBuf,
        /// Read the secret key from this environment variable
        #[arg(long, value_name = "NAME", group = "key")]
        key_env: Option<String>,
        /// Read the secret key from this file
        #[arg(long, value_name = "PATH", group = "key")]
        key_file: Option<PathBuf>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if matches!(cli.command, Command::Sync { .. } | Command::Install { .. }) {
        std::fs::create_dir_all(&cli.root)?;
    }
    let root = Root::open(&cli.root)?;
    match cli.command {
        Command::Sync { others, ours } => sync(&root, others, ours),
        Command::Search { query } => {
            as_user(&root, &["search", "--", &query], || sources::search(&root, &query))
        }
        Command::Info { package } => info(&root, &package),
        Command::List { package: None } => as_user(&root, &["list"], || sources::list_all(&root)),
        Command::List { package: Some(package) } => {
            as_user(&root, &["list", "--", &package], || sources::list_one(&root, &package))
        }
        Command::Default { package, source } => {
            as_user(&root, &["default", "--", &package, &source], || {
                sources::set_default(&root, &package, &source)
            })
        }
        Command::Run { program, args } => sources::run(&root, &program, &args),
        Command::Refresh => sources::refresh_user(&root),
        Command::Install { packages, options } => install(&root, &packages, &options),
        Command::Upgrade { all, others, options } => upgrade(&root, all, others, &options),
        Command::Remove { packages } => remove(&root, &packages),
        Command::Rollback { .. } if !root.is_live() => {
            bail!("rollback only works on the live root")
        }
        Command::Prune { .. } if !root.is_live() => bail!("prune only works on the live root"),
        Command::Prune { keep, dry_run } => btrfs::prune(&root, keep, dry_run),
        Command::Build { recipe, into: Some(directory), .. } => {
            build::build_into(&recipe, &directory)
        }
        Command::Build { recipe, install, no_check, sign_key, into: None } => {
            let options = build::Options { install, no_check, sign_key: sign_key.as_deref() };
            build::build(&root, &recipe, &options)
        }
        Command::Keygen => sign::keygen(),
        Command::Sign { file, key_env, key_file } => {
            sign::sign(&file, key_env.as_deref(), key_file.as_deref())
        }
        Command::Rollback { snapshot: None } => btrfs::list(),
        Command::Rollback { snapshot: Some(id) } => btrfs::rollback(&id),
    }
}

/// Programs from other sources belong to a user, so if that user called root with doas, do this
/// part as the user again.
fn as_user(root: &Root, args: &[&str], action: impl FnOnce() -> Result<()>) -> Result<()> {
    if root.is_live()
        && is_superuser()
        && let Some(invoker) = Invoker::find()?
    {
        return invoker.run(args);
    }
    action()
}

/// Whether our own packages in the running system have to change, which only root can do.
fn needs_root(root: &Root) -> bool {
    root.is_live() && !is_superuser()
}

/// After a change of our own packages: what the user has from other sources can start now, or
/// make place for ours. Problems with that are not problems with the packages.
fn refresh(root: &Root) {
    if !root.is_live() {
        return;
    }
    let result = match Invoker::find() {
        Ok(Some(invoker)) => invoker.run(&["refresh"]),
        Ok(None) => Ok(()),
        Err(error) => Err(error),
    };
    if let Err(error) = result {
        eprintln!("warning: cannot update the programs from other sources: {error:#}");
    }
}

fn sync(root: &Root, others: bool, ours: bool) -> Result<()> {
    if others {
        return as_user(root, &["sync", "--others"], || sources::sync(root));
    }
    // Root does only what needs root. The rest stays here, because doas forgets the environment,
    // for example the proxy.
    if needs_root(root) {
        become_root(&["sync", "--ours"])?;
        return sources::sync(root);
    }
    repo::sync(root)?;
    if ours {
        return Ok(());
    }
    match Invoker::find()? {
        Some(invoker) if root.is_live() => invoker.run(&["sync", "--others"]),
        _ => Ok(()),
    }
}

fn info(root: &Root, package: &str) -> Result<()> {
    let spec = Spec::parse(package)?;
    match spec.other() {
        Some(source) => {
            as_user(root, &["info", "--", package], || sources::info(root, source, &spec.id))
        }
        None => repo::info(root, &spec.id),
    }
}

/// Separate what is from other sources.
fn split(packages: &[String]) -> Result<(Vec<String>, Vec<Spec>, Vec<&str>)> {
    let (mut ours, mut others, mut args) = (Vec::new(), Vec::new(), Vec::new());
    for package in packages {
        let spec = Spec::parse(package)?;
        if spec.other().is_some() {
            others.push(spec);
            args.push(package.as_str());
        } else {
            ours.push(spec.id);
        }
    }
    Ok((ours, others, args))
}

fn install(root: &Root, packages: &[String], options: &InstallOptions) -> Result<()> {
    let (ours, others, args) = split(packages)?;
    ensure!(others.is_empty() || root.is_live(), "other sources only work in the running system");
    if let [name] = &ours[..]
        && others.is_empty()
        && root.is_live()
        && !sources::is_file(name)
        && !Repo::load(root)?.packages.contains_key(name)
    {
        return as_user(root, &["install", "--", name], || {
            ensure!(!is_superuser(), "package {name} is not in the repository");
            sources::choose(root, name)
        });
    }
    if !ours.is_empty() {
        if needs_root(root) {
            let names = ours.iter().map(String::as_str);
            let args = ["install"].into_iter().chain(options.args()).chain(["--"]).chain(names);
            become_root(&args.collect::<Vec<_>>())?;
        } else {
            transaction::install(root, &ours, options)?;
            refresh(root);
        }
    }
    if others.is_empty() {
        return Ok(());
    }
    let args = [&["install", "--"], &args[..]].concat();
    as_user(root, &args, || sources::install(root, &others))
}

fn upgrade(root: &Root, all: bool, others: bool, options: &InstallOptions) -> Result<()> {
    if others {
        return as_user(root, &["upgrade", "--others"], || sources::upgrade(root));
    }
    ensure!(!all || root.is_live(), "other sources only work in the running system");
    if needs_root(root) {
        become_root(&["upgrade"].into_iter().chain(options.args()).collect::<Vec<_>>())?;
        return if all { sources::upgrade(root) } else { Ok(()) };
    }
    transaction::upgrade(root, options)?;
    if !all {
        refresh(root);
        return Ok(());
    }
    match Invoker::find()? {
        Some(invoker) => invoker.run(&["upgrade", "--others"]),
        None => {
            println!("What is from other sources belongs to users: they upgrade it themselves");
            Ok(())
        }
    }
}

fn remove(root: &Root, packages: &[String]) -> Result<()> {
    let (ours, others, args) = split(packages)?;
    ensure!(others.is_empty() || root.is_live(), "other sources only work in the running system");
    if let [name] = &ours[..]
        && others.is_empty()
        && root.is_live()
        && !db::load_all(root)?.contains_key(name)
    {
        return as_user(root, &["remove", "--", name], || {
            ensure!(!is_superuser(), "{name} is not installed");
            sources::explain_removal(root, name)
        });
    }
    if !ours.is_empty() {
        if needs_root(root) {
            let names = ours.iter().map(String::as_str);
            become_root(&["remove", "--"].into_iter().chain(names).collect::<Vec<_>>())?;
        } else {
            transaction::remove(root, &ours)?;
            refresh(root);
        }
    }
    if others.is_empty() {
        return Ok(());
    }
    let args = [&["remove", "--"], &args[..]].concat();
    as_user(root, &args, || sources::remove(root, &others))
}
