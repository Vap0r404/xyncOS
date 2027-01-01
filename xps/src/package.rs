//! Reading, verifying and unpacking .xps archives.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Permissions};
use std::io::{self, BufReader, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, chown, symlink};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tar::{Archive, Entry, EntryType};

use crate::root::{Root, is_superuser};

pub const ARCHITECTURE: &str = "x86_64_v3";
/// Files with one account in each line.
const ACCOUNT_FILES: [&str; 3] = ["etc/group", "etc/passwd", "etc/shadow"];
const MAX_METADATA_SIZE: u64 = 64 << 20;

/// METADATA.toml, as written by scripts/build-recipe.py.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Metadata {
    pub package: PackageInfo,
    pub hooks: BTreeMap<String, Vec<String>>,
    /// Path to SHA-256.
    pub files: BTreeMap<String, String>,
    /// Path to target.
    pub symlinks: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PackageInfo {
    pub name: String,
    pub version: String,
    pub release: u64,
    pub architecture: String,
    pub description: String,
    pub license: String,
    pub depends: Vec<String>,
}

impl PackageInfo {
    pub fn full_version(&self) -> String {
        format!("{}-{}", self.version, self.release)
    }

    pub fn filename(&self) -> String {
        format!("{}-{}-{ARCHITECTURE}.xps", self.name, self.full_version())
    }
}

impl Metadata {
    /// Every file and symlink in the package.
    pub fn paths(&self) -> impl Iterator<Item = &String> {
        self.files.keys().chain(self.symlinks.keys())
    }
}

/// A downloaded archive whose contents match its manifest.
pub struct Package {
    archive: PathBuf,
    pub metadata: Metadata,
    pub dirs: Vec<String>,
}

/// Accept names that are safe as a single path component. The same rule as in
/// scripts/build-recipe.py.
pub fn is_valid_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

pub fn file_sha256(path: &Path) -> Result<String> {
    let file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    sha256(BufReader::new(file))
}

fn sha256(mut reader: impl Read) -> Result<String> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 16];
    loop {
        match reader.read(&mut buffer)? {
            0 => break,
            count => hasher.update(&buffer[..count]),
        }
    }
    Ok(hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}

type Reader = zstd::Decoder<'static, BufReader<File>>;

fn open(path: &Path) -> Result<Archive<Reader>> {
    let file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    Ok(Archive::new(zstd::Decoder::new(file)?))
}

/// Return an archive path relative to FILES/, or None for FILES/ itself.
fn install_path(path: &Path) -> Result<Option<String>> {
    let relative = path
        .strip_prefix("FILES")
        .with_context(|| format!("unexpected archive member {}", path.display()))?;
    ensure!(
        relative.components().all(|component| matches!(component, Component::Normal(_))),
        "unsafe path in archive: {}",
        path.display()
    );
    let relative =
        relative.to_str().with_context(|| format!("path is not UTF-8: {}", path.display()))?;
    Ok((!relative.is_empty()).then(|| relative.to_owned()))
}

fn link_name(entry: &Entry<Reader>) -> Result<PathBuf> {
    Ok(entry.link_name()?.context("link without a target")?.into_owned())
}

fn hard_link_target(entry: &Entry<Reader>) -> Result<String> {
    install_path(&link_name(entry)?)?.context("hard link to FILES/")
}

impl Package {
    /// Read an archive and check that it holds exactly what its manifest lists.
    pub fn open(path: &Path) -> Result<Self> {
        Self::read(path).with_context(|| format!("invalid package {}", path.display()))
    }

    fn read(path: &Path) -> Result<Self> {
        let mut archive = open(path)?;
        let mut entries = archive.entries()?;

        let first = entries.next().context("the archive is empty")??;
        ensure!(
            first.path()? == Path::new("METADATA.toml"),
            "METADATA.toml is not the first member"
        );
        let mut text = String::new();
        first.take(MAX_METADATA_SIZE).read_to_string(&mut text)?;
        let metadata: Metadata = toml::from_str(&text).context("invalid METADATA.toml")?;
        ensure!(is_valid_name(&metadata.package.name), "invalid package name");
        ensure!(
            metadata.package.architecture == ARCHITECTURE,
            "built for {}, not {ARCHITECTURE}",
            metadata.package.architecture
        );

        let mut dirs = BTreeSet::new();
        let mut files = BTreeMap::new();
        let mut symlinks = BTreeMap::new();
        for entry in entries {
            let mut entry = entry?;
            let Some(path) = install_path(&entry.path()?)? else { continue };
            let is_new = match entry.header().entry_type() {
                EntryType::Directory => dirs.insert(path.clone()),
                EntryType::Regular => files.insert(path.clone(), sha256(&mut entry)?).is_none(),
                EntryType::Link => {
                    let hash = files
                        .get(&hard_link_target(&entry)?)
                        .with_context(|| format!("hard link {path} points to a missing file"))?
                        .clone();
                    files.insert(path.clone(), hash).is_none()
                }
                EntryType::Symlink => {
                    let target = link_name(&entry)?;
                    let target = target.to_str().context("symlink target is not UTF-8")?;
                    symlinks.insert(path.clone(), target.to_owned()).is_none()
                }
                kind => bail!("unsupported file type {kind:?}: {path}"),
            };
            ensure!(is_new, "duplicate path: {path}");
        }
        ensure!(
            files == metadata.files && symlinks == metadata.symlinks,
            "the contents do not match the manifest"
        );
        Ok(Self { archive: path.to_owned(), metadata, dirs: dirs.into_iter().collect() })
    }

    /// Unpack FILES/ into the root. Each file is replaced atomically. Files for
    /// which `keep` returns true are left alone, and the package's version is
    /// written next to them with the suffix `.xpsnew`.
    pub fn extract(&self, root: &Root, keep: impl Fn(&str) -> Result<bool>) -> Result<()> {
        for entry in open(&self.archive)?.entries()?.skip(1) {
            let mut entry = entry?;
            if let Some(path) = install_path(&entry.path()?)? {
                extract_entry(root, &mut entry, &path, &keep)
                    .with_context(|| format!("cannot install /{path}"))?;
            }
        }
        Ok(())
    }
}

/// Add the accounts that a changed account file does not have yet. Every installed system
/// changes these files, and services do not start without their user or group.
fn add_accounts(host: &Path, new: &str) -> Result<()> {
    let old = fs::read_to_string(host)?;
    let (text, conflicts) = merge_accounts(&old, new);
    for conflict in conflicts {
        eprintln!("warning: {}: {conflict}", host.display());
    }
    if text == old {
        return Ok(());
    }
    let metadata = host.metadata()?;
    let partial = host.with_file_name(".xps-partial");
    if partial.symlink_metadata().is_ok() {
        fs::remove_file(&partial)?;
    }
    // Not readable for others at any time, because it can be /etc/shadow.
    let mut file = File::options().write(true).create_new(true).mode(0o600).open(&partial)?;
    file.write_all(text.as_bytes())?;
    if is_superuser() {
        chown(&partial, Some(metadata.uid()), Some(metadata.gid()))?;
    }
    file.set_permissions(metadata.permissions())?;
    fs::rename(&partial, host)?;
    Ok(())
}

/// Add what version 0.1.0 saved in .xpsnew files, because it did not merge accounts.
pub fn add_saved_accounts(root: &Root) -> Result<()> {
    for path in ACCOUNT_FILES {
        let (host, saved) = (root.resolve(path)?, root.resolve(format!("{path}.xpsnew"))?);
        // Files in another encoding are left for the user.
        if let (Ok(_), Ok(new)) = (fs::read_to_string(&host), fs::read_to_string(&saved)) {
            add_accounts(&host, &new)?;
            fs::remove_file(&saved)?;
        }
    }
    Ok(())
}

/// Return the merged text, and the accounts that do not fit.
fn merge_accounts(old: &str, new: &str) -> (String, Vec<String>) {
    // The third field is the ID in passwd and group. In shadow it is a date.
    let field = |line: &str, index| line.split(':').nth(index).unwrap_or_default().to_owned();
    let is_shadow = new.lines().all(|line| line.split(':').count() == 9);
    let (mut text, mut conflicts) = (old.to_owned(), Vec::new());
    for line in new.lines() {
        let name = field(line, 0);
        if name.is_empty() || old.lines().any(|other| field(other, 0) == name) {
            continue;
        }
        let same_id = |other: &&str| !is_shadow && field(other, 2) == field(line, 2);
        if let Some(other) = old.lines().find(same_id) {
            let (id, other) = (field(line, 2), field(other, 0));
            conflicts.push(format!("cannot add {name}, because {other} has its ID {id}"));
            continue;
        }
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text += line;
        text.push('\n');
    }
    (text, conflicts)
}

fn extract_entry(
    root: &Root,
    entry: &mut Entry<Reader>,
    path: &str,
    keep: impl Fn(&str) -> Result<bool>,
) -> Result<()> {
    let header = entry.header();
    let mode = header.mode()? & 0o7777;
    let owner = is_superuser().then_some((header.uid()? as u32, header.gid()? as u32));
    let kind = header.entry_type();

    if kind == EntryType::Directory {
        let host = root.resolve_dir(path)?;
        if !host.is_dir() {
            root.create_dir(path, 0o755)?;
            if let Some((uid, gid)) = owner {
                chown(&host, Some(uid), Some(gid))?;
            }
            fs::set_permissions(&host, Permissions::from_mode(mode))?;
        }
        return Ok(());
    }

    let mut host = root.resolve(path)?;
    let keep = kind != EntryType::Symlink && keep(path)?;
    // Other encodings are saved like any other file: it is too late to stop here.
    let can_merge = || fs::read_to_string(&host).is_ok();
    if keep && kind == EntryType::Regular && ACCOUNT_FILES.contains(&path) && can_merge() {
        let mut new = String::new();
        entry.read_to_string(&mut new)?;
        return add_accounts(&host, &new);
    }
    if keep {
        host = host.with_added_extension("xpsnew");
        eprintln!(
            "warning: /{path} was changed locally, saving the new version as {}",
            host.display()
        );
    }
    let directory = host.parent().context("path has no parent")?;
    fs::create_dir_all(directory)?;
    let partial = directory.join(".xps-partial");
    if partial.symlink_metadata().is_ok() {
        fs::remove_file(&partial)?;
    }
    match kind {
        EntryType::Symlink => symlink(link_name(entry)?, &partial)?,
        EntryType::Link => fs::hard_link(root.resolve(hard_link_target(entry)?)?, &partial)?,
        _ => {
            let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(entry.header().mtime()?);
            let mut file = File::create_new(&partial)?;
            io::copy(entry, &mut file)?;
            // Changing the owner clears the setuid bit, so set the mode last.
            if let Some((uid, gid)) = owner {
                chown(&partial, Some(uid), Some(gid))?;
            }
            file.set_permissions(Permissions::from_mode(mode))?;
            file.set_modified(modified)?;
        }
    }
    fs::rename(&partial, &host)?;
    // Renaming one hard link over another to the same file leaves both names.
    if partial.symlink_metadata().is_ok() {
        fs::remove_file(&partial)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_accounts() {
        let old = "root:x:0:\nwheel:x:10:ada\nada:x:1000:";
        let new = "root:x:0:\nwheel:x:10:\nseat:x:84:\n";
        let merged = "root:x:0:\nwheel:x:10:ada\nada:x:1000:\nseat:x:84:\n";
        assert_eq!(merge_accounts(old, new).0, merged);
        assert_eq!(merge_accounts(merged, new).0, merged);
        let (text, conflicts) = merge_accounts("bob:x:84:\n", new);
        assert!(!text.contains("seat") && conflicts.len() == 1);
        // The dates in shadow can be the same, and passwords stay.
        let shadow = merge_accounts("root:hash:0::::::\n", "root:!:0::::::\nx:!:0::::::\n");
        assert_eq!(shadow.0, "root:hash:0::::::\nx:!:0::::::\n");
    }

    #[test]
    fn checks_names() {
        for name in ["dinit", "linux-mainline", "dinit-0.23.1-1-x86_64_v3.xps"] {
            assert!(is_valid_name(name), "{name}");
        }
        for name in ["", ".", "..", "../x", "a/b", "-x", ".hidden", "a b"] {
            assert!(!is_valid_name(name), "{name}");
        }
    }

    #[test]
    fn checks_archive_paths() {
        assert_eq!(install_path(Path::new("FILES/")).unwrap(), None);
        assert_eq!(install_path(Path::new("FILES/usr/bin/x")).unwrap().unwrap(), "usr/bin/x");
        for path in ["usr/bin/x", "/etc/passwd", "FILES/../etc/passwd", "FILES/a/../../b"] {
            assert!(install_path(Path::new(path)).is_err(), "{path}");
        }
    }
}
