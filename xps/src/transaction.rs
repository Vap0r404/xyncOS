//! Installing, upgrading and removing packages.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use crate::db::{self, Installed};
use crate::package::{self, Package};
use crate::repo::{Fetcher, Repo};
use crate::root::{Root, is_superuser};
use crate::{InstallOptions, btrfs, hooks};

/// Files here survive one upgrade, so that the previous kernel stays bootable.
const KERNEL_MODULES: &str = "usr/lib/modules/";

/// Install packages from the repository, or from files: names cannot have a slash or end like one.
pub fn install(root: &Root, names: &[String], options: &InstallOptions) -> Result<()> {
    check_privileges(root)?;
    let _lock = db::lock(root)?;
    let installed = db::load_all(root)?;
    let (files, names): (Vec<&String>, Vec<&String>) =
        names.iter().partition(|name| name.contains('/') || name.ends_with(".xps"));
    let mut repo = if names.is_empty() { Repo::load_optional(root)? } else { Repo::load(root)? };

    // A file is installed even if it is not newer.
    let mut local = BTreeSet::new();
    for file in files {
        let name = repo.add_file(root, Path::new(file))?;
        ensure!(local.insert(name), "there are two files for the same package");
    }
    let mut targets: Vec<&str> = local.iter().map(String::as_str).collect();
    for name in names.into_iter().filter(|name| !local.contains(*name)) {
        let entry = repo.get(name)?;
        match installed.get(name) {
            Some(record) if !entry.is_newer_than(&record.metadata.package) => {
                println!("{name} {} is up to date", record.metadata.package.full_version());
            }
            _ => targets.push(name.as_str()),
        }
    }
    apply(root, &repo, installed, &targets, options)
}

pub fn upgrade(root: &Root, options: &InstallOptions) -> Result<()> {
    check_privileges(root)?;
    let _lock = db::lock(root)?;
    let repo = Repo::load(root)?;
    let installed = db::load_all(root)?;
    let targets: Vec<String> = installed
        .iter()
        .filter(|(name, record)| {
            let entry = repo.packages.get(*name);
            entry.is_some_and(|entry| entry.is_newer_than(&record.metadata.package))
        })
        .map(|(name, _)| name.clone())
        .collect();
    let targets: Vec<&str> = targets.iter().map(String::as_str).collect();
    apply(root, &repo, installed, &targets, options)
}

fn check_privileges(root: &Root) -> Result<()> {
    ensure!(!root.is_live() || is_superuser(), "changing the live root needs root privileges");
    Ok(())
}

/// Order the targets and their missing dependencies, dependencies first. Also
/// return the dependencies that the repository does not have.
fn resolve<'a>(
    repo: &'a Repo,
    installed: &BTreeMap<String, Installed>,
    targets: &[&'a str],
) -> Result<(Vec<&'a str>, BTreeSet<&'a str>)> {
    fn visit<'a>(
        repo: &'a Repo,
        installed: &BTreeMap<String, Installed>,
        name: &'a str,
        seen: &mut HashSet<&'a str>,
        order: &mut Vec<&'a str>,
        missing: &mut BTreeSet<&'a str>,
    ) -> Result<()> {
        // Marking before descending also ends dependency cycles.
        if !seen.insert(name) {
            return Ok(());
        }
        for dependency in &repo.get(name)?.depends {
            if installed.contains_key(dependency) {
                continue;
            }
            if repo.packages.contains_key(dependency) {
                visit(repo, installed, dependency, seen, order, missing)?;
            } else {
                missing.insert(dependency);
            }
        }
        order.push(name);
        Ok(())
    }

    let (mut seen, mut order, mut missing) = (HashSet::new(), Vec::new(), BTreeSet::new());
    for name in targets {
        visit(repo, installed, name, &mut seen, &mut order, &mut missing)?;
    }
    Ok((order, missing))
}

/// Install or upgrade the targets. Everything that can be checked is checked
/// before the snapshot is made and the first file is changed.
fn apply(
    root: &Root,
    repo: &Repo,
    mut installed: BTreeMap<String, Installed>,
    targets: &[&str],
    options: &InstallOptions,
) -> Result<()> {
    if targets.is_empty() {
        println!("Nothing to do");
        return Ok(());
    }
    let (order, missing) = resolve(repo, &installed, targets)?;
    if !missing.is_empty() {
        let missing = missing.into_iter().collect::<Vec<_>>().join(", ");
        ensure!(
            !root.is_live() || options.ignore_missing_deps,
            "dependencies not in the repository: {missing}\n\
             Use --ignore-missing-deps if they are provided some other way."
        );
        eprintln!(
            "warning: dependencies not in the repository, install them separately: {missing}"
        );
    }

    let fetcher = Fetcher::new(root)?;
    let mut packages = Vec::new();
    for name in order {
        let entry = repo.get(name)?;
        let archive = fetcher.package(root, entry)?;
        let package = Package::open(&archive)?;
        let info = &package.metadata.package;
        ensure!(
            (info.name.as_str(), &info.version, info.release)
                == (name, &entry.version, entry.release),
            "{} holds {} {}, which does not match the index",
            entry.filename,
            info.name,
            info.full_version()
        );
        packages.push((package, archive));
    }
    let owners = check_conflicts(root, &installed, &packages, options.overwrite)?;
    let old =
        packages.iter().filter_map(|(package, _)| installed.get(&package.metadata.package.name));
    let mut lost = resolve_all(root, old.flat_map(Installed::paths))?;
    lost.retain(|path| !owners.contains_key(path));
    check_login_shells(root, &lost)?;

    btrfs::snapshot(root)?;
    package::add_saved_accounts(root)?;

    for (package, _) in &packages {
        let info = &package.metadata.package;
        let old = installed.remove(&info.name);
        match &old {
            Some(old) => println!(
                "Upgrading {} {} to {}",
                info.name,
                old.metadata.package.full_version(),
                info.full_version()
            ),
            None => println!("Installing {} {}", info.name, info.full_version()),
        }
        let new_files = &package.metadata.files;
        package.extract(root, |path| {
            let recorded = old.as_ref().and_then(|old| old.metadata.files.get(path));
            Ok(match current_config_hash(root, path)? {
                Some(current) => {
                    Some(&current) != recorded && Some(&current) != new_files.get(path)
                }
                None => false,
            })
        })?;

        let mut record = Installed {
            dirs: package.dirs.clone(),
            retained: BTreeMap::new(),
            metadata: package.metadata.clone(),
        };
        if let Some(old) = old {
            remove_obsolete(root, &old, &mut record, &installed, &owners)?;
        }
        db::save(root, &record)?;
        installed.insert(info.name.clone(), record);
    }

    for (_, archive) in &packages {
        fs::remove_file(archive)?;
    }
    run_hooks(root, &packages)?;
    btrfs::auto_prune(root);
    Ok(())
}

fn run_hooks(root: &Root, packages: &[(Package, PathBuf)]) -> Result<()> {
    let mut names = Vec::new();
    for (package, _) in packages {
        for name in package.metadata.hooks.get("post_install").into_iter().flatten() {
            if !names.contains(&name.as_str()) {
                names.push(name);
            }
        }
    }
    if names.is_empty() {
        return Ok(());
    }
    if !root.is_live() {
        println!("Not the live root, skipping hooks: {}", names.join(", "));
        return Ok(());
    }
    hooks::run(names, Path::new("/")).context("the packages are installed, but a hook did not run")
}

/// Return the hash of an existing regular file under /etc, or None.
fn current_config_hash(root: &Root, path: &str) -> Result<Option<String>> {
    if !path.starts_with("etc/") {
        return Ok(None);
    }
    let host = root.resolve(path)?;
    if !host.symlink_metadata().is_ok_and(|metadata| metadata.is_file()) {
        return Ok(None);
    }
    package::file_sha256(&host).map(Some)
}

/// Check that the packages can be unpacked without touching files of other
/// packages or, without `overwrite`, files that no package owns. Returns the
/// owner of each path once the packages are installed.
fn check_conflicts(
    root: &Root,
    installed: &BTreeMap<String, Installed>,
    packages: &[(Package, PathBuf)],
    overwrite: bool,
) -> Result<HashMap<PathBuf, String>> {
    // Compare resolved paths, so that /usr/sbin/x and /usr/bin/x count as one
    // file where /usr/sbin is a link to /usr/bin.
    let mut tracked = HashSet::new();
    let mut owners = HashMap::new();
    let replaced: HashSet<&str> =
        packages.iter().map(|(package, _)| package.metadata.package.name.as_str()).collect();
    for (name, record) in installed {
        for path in record.paths() {
            let host = root.resolve(path)?;
            if !replaced.contains(name.as_str()) {
                owners.insert(host.clone(), name.clone());
            }
            tracked.insert(host);
        }
    }

    let mut conflicts = Vec::new();
    for (package, _) in packages {
        let name = &package.metadata.package.name;
        for path in &package.dirs {
            let host = root.resolve_dir(path)?;
            if host.symlink_metadata().is_ok_and(|metadata| !metadata.is_dir()) {
                conflicts.push(format!("{name}: /{path} exists and is not a directory"));
            }
        }
        for path in package.metadata.paths() {
            let host = root.resolve(path)?;
            if let Some(owner) = owners.insert(host.clone(), name.clone()) {
                conflicts.push(format!("{name}: /{path} belongs to {owner}"));
                continue;
            }
            let Ok(metadata) = host.symlink_metadata() else { continue };
            if metadata.is_dir() {
                conflicts.push(format!("{name}: /{path} is a directory"));
            } else if !tracked.contains(&host) && !overwrite && !can_replace(package, path, &host)?
            {
                conflicts.push(format!("{name}: /{path} exists and belongs to no package"));
            }
        }
    }
    if !conflicts.is_empty() {
        bail!("conflicting files, nothing was changed:\n  {}", conflicts.join("\n  "));
    }
    Ok(owners)
}

/// Whether an untracked file may be replaced without asking: it is identical,
/// as after an interrupted install, or it is configuration, which is kept.
fn can_replace(package: &Package, path: &str, host: &Path) -> Result<bool> {
    if let Some(target) = package.metadata.symlinks.get(path) {
        return Ok(fs::read_link(host).is_ok_and(|current| current == Path::new(target)));
    }
    if !host.symlink_metadata()?.is_file() {
        return Ok(false);
    }
    Ok(path.starts_with("etc/")
        || Some(&package::file_sha256(host)?) == package.metadata.files.get(path))
}

/// Remove what the old version had and the new one does not. Kernel modules of
/// the old version are kept in `new.retained` until the next upgrade.
fn remove_obsolete(
    root: &Root,
    old: &Installed,
    new: &mut Installed,
    others: &BTreeMap<String, Installed>,
    owners: &HashMap<PathBuf, String>,
) -> Result<()> {
    for path in old.paths() {
        if owners.contains_key(&root.resolve(path)?) {
            continue;
        }
        match old.metadata.files.get(path) {
            Some(hash) if path.starts_with(KERNEL_MODULES) => {
                new.retained.insert(path.clone(), hash.clone());
            }
            hash => remove_file(root, path, hash)?,
        }
    }
    let obsolete: Vec<&String> = old.dirs.iter().filter(|dir| !new.dirs.contains(dir)).collect();
    remove_dirs(root, obsolete.iter().copied(), others)?;
    // Keep track of directories that still hold retained files.
    let remaining = obsolete.into_iter().filter(|dir| {
        let prefix = format!("{dir}/");
        new.retained.keys().any(|path| path.starts_with(&prefix))
    });
    new.dirs.extend(remaining.cloned().collect::<Vec<_>>());
    Ok(())
}

pub fn remove(root: &Root, names: &[String]) -> Result<()> {
    check_privileges(root)?;
    let _lock = db::lock(root)?;
    let mut installed = db::load_all(root)?;
    let mut removed = BTreeMap::new();
    for name in names {
        match installed.remove_entry(name) {
            Some((name, record)) => _ = removed.insert(name, record),
            None if removed.contains_key(name) => {}
            None => bail!("{name} is not installed"),
        }
    }
    for (name, record) in &installed {
        let depends = &record.metadata.package.depends;
        if let Some(dependency) = depends.iter().find(|name| removed.contains_key(*name)) {
            bail!("{name} depends on {dependency}");
        }
    }

    check_login_shells(root, &resolve_all(root, removed.values().flat_map(Installed::paths))?)?;

    btrfs::snapshot(root)?;

    for (name, record) in &removed {
        println!("Removing {name} {}", record.metadata.package.full_version());
        for path in record.paths() {
            remove_file(root, path, record.metadata.files.get(path))?;
        }
        // Packages that are removed later in this loop get their own turn.
        remove_dirs(root, &record.dirs, &installed)?;
        db::delete(root, name)?;
    }
    btrfs::auto_prune(root);
    Ok(())
}

fn resolve_all<'a>(
    root: &Root,
    paths: impl Iterator<Item = &'a String>,
) -> Result<HashSet<PathBuf>> {
    paths.map(|path| root.resolve(path)).collect()
}

/// Fail if one of the files to delete is somebody's login shell, because they could not log
/// in anymore.
fn check_login_shells(root: &Root, deleted: &HashSet<PathBuf>) -> Result<()> {
    let path = root.resolve("etc/passwd")?;
    // The names of accounts can be in another encoding.
    let Ok(accounts) = fs::read(&path) else { return Ok(()) };
    for account in String::from_utf8_lossy(&accounts).lines() {
        let fields: Vec<&str> = account.split(':').collect();
        let [name, .., shell] = fields[..] else { continue };
        // These two keep accounts of services from logging in.
        if fields.len() != 7
            || !shell.starts_with('/')
            || shell.ends_with("/false")
            || shell.ends_with("/nologin")
        {
            continue;
        }
        // The shell can be a link to a program in another package.
        let program = root.resolve_dir(shell).unwrap_or_default();
        ensure!(
            !deleted.contains(&root.resolve(shell)?) && !deleted.contains(&program),
            "{shell} is the login shell of {name}, who could not log in without it. \
             Choose another one first, for example with: usermod -s /usr/bin/bash {name}"
        );
    }
    Ok(())
}

/// Delete a tracked file, unless it is configuration that was changed locally or
/// a directory has taken its place.
fn remove_file(root: &Root, path: &str, recorded: Option<&String>) -> Result<()> {
    let host = root.resolve(path)?;
    if recorded.is_some() {
        let current = current_config_hash(root, path)?;
        if current.is_some() && current.as_ref() != recorded {
            eprintln!("warning: keeping /{path}, which was changed locally");
            return Ok(());
        }
    }
    match fs::remove_file(&host) {
        Err(error) if error.kind() == ErrorKind::IsADirectory => {
            eprintln!("warning: keeping /{path}, which is now a directory");
        }
        Err(error) if error.kind() != ErrorKind::NotFound => {
            bail!("cannot remove {}: {error}", host.display());
        }
        _ => {}
    }
    Ok(())
}

/// Delete directories that are empty and not part of another package.
fn remove_dirs<'a>(
    root: &Root,
    dirs: impl IntoIterator<Item = &'a String>,
    others: &BTreeMap<String, Installed>,
) -> Result<()> {
    let shared: HashSet<&String> = others.values().flat_map(|record| &record.dirs).collect();
    let mut dirs: Vec<&String> = dirs.into_iter().filter(|dir| !shared.contains(dir)).collect();
    // Children sort after their parents.
    dirs.sort_by(|a, b| b.cmp(a));
    for dir in dirs {
        let host = root.resolve(dir)?;
        if host.symlink_metadata().is_ok_and(|metadata| metadata.is_dir())
            && fs::read_dir(&host)?.next().is_none()
        {
            fs::remove_dir(&host)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(packages: &[(&str, &[&str])]) -> Repo {
        let mut text = String::from("[packages]\n");
        for (name, depends) in packages {
            text += &format!(
                "[packages.{name}]\nversion = \"1\"\nrelease = 1\ndescription = \"\"\nlicense = \"\"\n\
                 depends = {depends:?}\nfilename = \"{name}.xps\"\nsize = 1\nsha256 = \"\"\n"
            );
        }
        toml::from_str(&text).unwrap()
    }

    #[test]
    fn resolves_dependencies_first() {
        let repo = repo(&[
            ("app", &["lib", "tool"]),
            ("lib", &["libc"]),
            ("tool", &["libc", "absent"]),
            ("libc", &[]),
            ("a", &["b"]),
            ("b", &["a"]),
        ]);
        let none = BTreeMap::new();
        let (order, missing) = resolve(&repo, &none, &["app"]).unwrap();
        assert_eq!(order, ["libc", "lib", "tool", "app"]);
        assert_eq!(missing, BTreeSet::from(["absent"]));
        assert_eq!(resolve(&repo, &none, &["a"]).unwrap().0, ["b", "a"]);
        assert!(resolve(&repo, &none, &["absent"]).is_err());
    }
}
