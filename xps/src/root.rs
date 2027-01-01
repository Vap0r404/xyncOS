//! Path handling inside the target root.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};

const MAX_SYMLINKS: usize = 40;

pub struct Root {
    path: PathBuf,
}

impl Root {
    pub fn open(path: &Path) -> Result<Self> {
        let path =
            path.canonicalize().with_context(|| format!("cannot open root {}", path.display()))?;
        Ok(Self { path })
    }

    /// Whether this is the running system rather than a directory tree.
    pub fn is_live(&self) -> bool {
        self.path == Path::new("/")
    }

    /// Map a path inside the root to a host path. Symlinks in parent directories
    /// are followed as if chrooted, so an absolute link or `..` in the target
    /// tree can never lead to the host's files. The last component is not
    /// followed.
    pub fn resolve(&self, path: impl AsRef<Path>) -> Result<PathBuf> {
        let path = path.as_ref();
        let mut pending: VecDeque<OsString> = components(path);
        let mut resolved = Vec::<OsString>::new();
        let mut links = 0;
        while let Some(name) = pending.pop_front() {
            if name == ".." {
                resolved.pop();
                continue;
            }
            resolved.push(name);
            if pending.is_empty() {
                break;
            }
            let host = self.host(&resolved);
            if let Ok(target) = fs::read_link(&host) {
                links += 1;
                if links > MAX_SYMLINKS {
                    bail!("too many symlinks in {}", path.display());
                }
                resolved.pop();
                if target.is_absolute() {
                    resolved.clear();
                }
                for name in components(&target).into_iter().rev() {
                    pending.push_front(name);
                }
            }
        }
        Ok(self.host(&resolved))
    }

    /// Like `resolve`, but follows a symlink in the last component too.
    pub fn resolve_dir(&self, path: impl AsRef<Path>) -> Result<PathBuf> {
        let mut inner = self.resolve(path.as_ref().join("_"))?;
        inner.pop();
        Ok(inner)
    }

    /// Resolve a directory and create it and its parents if missing.
    pub fn create_dir(&self, path: impl AsRef<Path>, mode: u32) -> Result<PathBuf> {
        let host = self.resolve_dir(&path)?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(mode)
            .create(&host)
            .with_context(|| format!("cannot create directory {}", host.display()))?;
        Ok(host)
    }

    fn host(&self, names: &[OsString]) -> PathBuf {
        let mut host = self.path.clone();
        host.extend(names);
        host
    }
}

fn components(path: &Path) -> VecDeque<OsString> {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_owned()),
            Component::ParentDir => Some("..".into()),
            _ => None,
        })
        .collect()
}

/// Read a file, or return None if it does not exist.
pub fn read_optional(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
    }
}

/// Replace a file's contents so that a crash leaves the old or the new version.
pub fn write_atomic(path: &Path, text: &str) -> Result<()> {
    let partial = path.with_added_extension("part");
    let write = || -> std::io::Result<()> {
        // Never follow a link that somebody else put there.
        if partial.symlink_metadata().is_ok() {
            fs::remove_file(&partial)?;
        }
        let mut file = fs::File::create_new(&partial)?;
        std::io::Write::write_all(&mut file, text.as_bytes())?;
        file.sync_all()?;
        fs::rename(&partial, path)
    };
    write().with_context(|| format!("cannot write {}", path.display()))
}

pub fn is_superuser() -> bool {
    // /proc/self belongs to the effective user.
    fs::metadata("/proc/self").is_ok_and(|metadata| metadata.uid() == 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn symlinks_stay_inside_the_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Root::open(tmp.path()).unwrap();
        let base = tmp.path().canonicalize().unwrap();
        fs::create_dir_all(base.join("usr/bin")).unwrap();
        symlink("/etc", base.join("absolute")).unwrap();
        symlink("../../../../etc", base.join("usr/relative")).unwrap();
        symlink("bin", base.join("usr/sbin")).unwrap();
        symlink("loop", base.join("loop")).unwrap();

        assert_eq!(root.resolve("absolute/passwd").unwrap(), base.join("etc/passwd"));
        assert_eq!(root.resolve("usr/relative/passwd").unwrap(), base.join("etc/passwd"));
        assert_eq!(root.resolve("usr/sbin/init").unwrap(), base.join("usr/bin/init"));
        assert_eq!(root.resolve("usr/sbin").unwrap(), base.join("usr/sbin"));
        assert_eq!(root.resolve_dir("usr/sbin").unwrap(), base.join("usr/bin"));
        assert_eq!(root.resolve("../../x").unwrap(), base.join("x"));
        assert!(root.resolve("loop/x").is_err());
    }
}
