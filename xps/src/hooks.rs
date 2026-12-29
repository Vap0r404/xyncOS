//! Post-install hooks.
//!
//! A hook named NAME is the executable /usr/lib/xps/hooks/NAME. It gets the root
//! to act on in XPS_ROOT.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, ensure};

use crate::package;

const HOOKS_DIR: &str = "/usr/lib/xps/hooks";

/// Run hooks in order and stop at the first failure, because later hooks build on
/// earlier ones. Hooks that are not installed are skipped with a warning.
pub fn run<'a>(names: impl IntoIterator<Item = &'a str>, xps_root: &Path) -> Result<()> {
    for name in names {
        ensure!(package::is_valid_name(name), "invalid hook name {name:?}");
        let path = Path::new(HOOKS_DIR).join(name);
        if !path.exists() {
            eprintln!("warning: hook {name} is not installed in {HOOKS_DIR}, skipping it");
            continue;
        }
        println!("Running hook {name}");
        let status = Command::new(&path)
            .env("XPS_ROOT", xps_root)
            .status()
            .with_context(|| format!("cannot run hook {name}"))?;
        ensure!(status.success(), "hook {name} failed: {status}");
    }
    Ok(())
}
