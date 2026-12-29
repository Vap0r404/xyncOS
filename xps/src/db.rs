//! Records of installed packages, in <root>/var/lib/xps/local/<package>.toml.

use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::package::Metadata;
use crate::root::{self, Root};

const LOCAL: &str = "var/lib/xps/local";

#[derive(Serialize, Deserialize)]
pub struct Installed {
    /// Directories in the package.
    pub dirs: Vec<String>,
    /// Kernel files kept from the previous version, so that it stays bootable.
    #[serde(default)]
    pub retained: BTreeMap<String, String>,
    #[serde(flatten)]
    pub metadata: Metadata,
}

impl Installed {
    /// Every file and symlink that belongs to the package.
    pub fn paths(&self) -> impl Iterator<Item = &String> {
        self.metadata.paths().chain(self.retained.keys())
    }
}

/// Take the database lock, which is held until the result is dropped.
pub fn lock(root: &Root) -> Result<File> {
    let path = root.create_dir("var/lib/xps", 0o755)?.join("lock");
    let file = File::create(&path).with_context(|| format!("cannot open {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => bail!("another xps process is running"),
        Err(TryLockError::Error(error)) => Err(error).context("cannot lock the database"),
    }
}

pub fn load_all(root: &Root) -> Result<BTreeMap<String, Installed>> {
    let mut packages = BTreeMap::new();
    let directory = root.resolve_dir(LOCAL)?;
    if !directory.exists() {
        return Ok(packages);
    }
    for entry in fs::read_dir(&directory)? {
        let path = entry?.path();
        if path.extension().is_some_and(|extension| extension == "toml") {
            let record: Installed = toml::from_str(&fs::read_to_string(&path)?)
                .with_context(|| format!("corrupt database entry {}", path.display()))?;
            packages.insert(record.metadata.package.name.clone(), record);
        }
    }
    Ok(packages)
}

pub fn save(root: &Root, record: &Installed) -> Result<()> {
    root.create_dir(LOCAL, 0o755)?;
    let path = record_path(root, &record.metadata.package.name)?;
    root::write_atomic(&path, &toml::to_string(record)?)
}

pub fn delete(root: &Root, name: &str) -> Result<()> {
    Ok(fs::remove_file(record_path(root, name)?)?)
}

fn record_path(root: &Root, name: &str) -> Result<PathBuf> {
    root.resolve(format!("{LOCAL}/{name}.toml"))
}
