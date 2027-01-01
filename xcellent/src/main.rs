//! xcellent: installs xyncOS on a disk, next to other systems if wanted.

mod config;
mod disks;
mod efi;
mod guide;
mod install;
mod random;
mod region;
mod system;
mod wizard;

use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::Parser;

use crate::config::{Config, Desktop};
use crate::disks::Disks;
use crate::system::System;

/// Installs xyncOS. Without --config, it asks for everything it needs.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Install without questions, as described in this file
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,

    /// Check the input and print the commands without running them
    #[arg(long)]
    dry_run: bool,

    /// For tests: read the disks from this output of `lsblk --json`
    #[arg(long, value_name = "FILE", requires = "dry_run")]
    disks: Option<PathBuf>,
}

fn run(cli: &Cli) -> Result<()> {
    let system = System::new(cli.dry_run);
    system.check()?;
    let disks = match &cli.disks {
        Some(path) => Disks::parse(
            &fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?,
        )?,
        None => Disks::load()?,
    };
    let config = match &cli.config {
        Some(path) => {
            let text = fs::read_to_string(path)
                .with_context(|| format!("cannot read {}", path.display()))?;
            Config::parse(&text).with_context(|| format!("invalid {}", path.display()))?
        }
        None => {
            // Before the questions, so that nobody has to answer them twice.
            println!("Checking the internet connection...");
            // The desktop is not chosen yet. Its package is checked before the disk is changed.
            install::check_repository(&system, None, Desktop::None)?;
            let use_keymap = |name: &str| system.run("loadkeys", &["-q", name]);
            let (mut input, mut output) = (io::stdin().lock(), io::stdout());
            let Some(config) = wizard::ask(&disks, use_keymap, &mut input, &mut output)? else {
                println!("Nothing was changed.");
                return Ok(());
            };
            config
        }
    };
    install::install(&system, &config, &disks)
}

fn main() -> ExitCode {
    match run(&Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}
