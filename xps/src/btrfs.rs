//! Btrfs snapshots of the live root, and rolling back to them.

use std::collections::HashSet;
use std::fs;
use std::num::NonZeroUsize;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};

use crate::repo::Config;
use crate::root::{self, Root, is_superuser};
use crate::{db, hooks};

const SNAPSHOTS: &str = "/.snapshots";
const PREFIX: &str = "pre-xps-";
const TOP_LEVEL: &str = "/run/xps-rollback";
/// Marks the subvolume that a rollback replaced.
const OLD_SUFFIX: &str = ".xps-old-";
/// The inode number of every subvolume's top directory.
const SUBVOLUME_INODE: u64 = 256;

struct RootMount {
    /// Path of the mounted subvolume within the filesystem.
    subvolume: String,
    source: String,
}

/// Snapshot the live root before a transaction. Does nothing for other roots and
/// other filesystems.
pub fn snapshot(root: &Root) -> Result<()> {
    if !root.is_live() {
        println!("Not the live root, skipping the snapshot");
        return Ok(());
    }
    if root_mount()?.is_none() {
        println!("The root filesystem is not Btrfs, skipping the snapshot");
        return Ok(());
    }
    let device = |path: &str| fs::metadata(path).map(|metadata| metadata.dev()).ok();
    for path in ["/usr", "/etc", "/var/lib/xps"] {
        if device(path) != device("/") {
            eprintln!(
                "warning: {path} is a separate filesystem or subvolume, snapshots do not cover it"
            );
        }
    }
    prepare_snapshots_dir()?;
    let id = snapshots()?.last().map_or(1, |(id, _)| id + 1);
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let name = format!("{PREFIX}{id}-{}", timestamp(now));
    btrfs(&["subvolume", "snapshot", "-r", "/", &format!("{SNAPSHOTS}/{name}")])?;
    println!("Created snapshot {SNAPSHOTS}/{name}");
    Ok(())
}

/// Make sure that /.snapshots is a subvolume. Only then can a rollback move it,
/// with all snapshots, to the restored root.
fn prepare_snapshots_dir() -> Result<()> {
    let path = Path::new(SNAPSHOTS);
    if let Ok(metadata) = path.symlink_metadata() {
        if metadata.is_dir() && metadata.ino() == SUBVOLUME_INODE {
            return Ok(());
        }
        // This fails unless it is an empty directory.
        fs::remove_dir(path).with_context(|| {
            format!("{SNAPSHOTS} is not a Btrfs subvolume and cannot be replaced")
        })?;
    }
    btrfs(&["subvolume", "create", SNAPSHOTS])?;
    // Snapshots keep old setuid programs, so do not let users in.
    fs::set_permissions(path, fs::Permissions::from_mode(0o750))?;
    Ok(())
}

/// Snapshots as (id, name), oldest first.
fn snapshots() -> Result<Vec<(u64, String)>> {
    let mut found = Vec::new();
    if !Path::new(SNAPSHOTS).exists() {
        return Ok(found);
    }
    for entry in fs::read_dir(SNAPSHOTS).with_context(|| format!("cannot read {SNAPSHOTS}"))? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if let Some(id) = snapshot_id(&name) {
            found.push((id, name));
        }
    }
    found.sort();
    Ok(found)
}

fn snapshot_id(name: &str) -> Option<u64> {
    name.strip_prefix(PREFIX)?.split_once('-')?.0.parse().ok()
}

pub fn list() -> Result<()> {
    let snapshots = snapshots()?;
    if snapshots.is_empty() {
        println!("No snapshots");
    }
    for (id, name) in snapshots {
        println!("{id:>4}  {name}");
    }
    Ok(())
}

/// Delete all but the newest snapshots. `keep` replaces the number in the configuration.
pub fn prune(root: &Root, keep: Option<NonZeroUsize>, dry_run: bool) -> Result<()> {
    ensure!(is_superuser(), "prune needs root privileges");
    let _lock = db::lock(root)?;
    ensure!(root_mount()?.is_some(), "prune needs a Btrfs root filesystem");
    let keep = keep.map_or_else(|| Ok(Config::load(root)?.keep_snapshots), anyhow::Ok)?;
    if delete_oldest(keep, dry_run)? == 0 {
        println!("Nothing to prune");
    }
    Ok(())
}

/// Prune after a transaction, if the configuration says so. The caller holds the lock. A
/// failure is only a warning, because the transaction itself is complete.
pub fn auto_prune(root: &Root) {
    let result = (|| {
        if !root.is_live() || root_mount()?.is_none() {
            return Ok(0);
        }
        let config = Config::load(root)?;
        if config.auto_prune { delete_oldest(config.keep_snapshots, false) } else { Ok(0) }
    })();
    if let Err(error) = result {
        eprintln!("warning: cannot delete old snapshots: {error:#}");
    }
}

fn delete_oldest(keep: NonZeroUsize, dry_run: bool) -> Result<usize> {
    let snapshots = snapshots()?;
    let mountinfo = fs::read_to_string("/proc/self/mountinfo")?;
    let mounted = mounted_subvolumes(&mountinfo);
    // The snapshot that the running root was restored from.
    let origin = subvolume_field("/", "Parent UUID:")?;
    let mut deleted = 0;
    for name in oldest(&snapshots, keep) {
        let path = format!("{SNAPSHOTS}/{name}");
        if mounted.contains(name) {
            println!("Keeping {name}, which is in use");
        } else if origin.is_some() && subvolume_field(&path, "UUID:")? == origin {
            println!("Keeping {name}, which this system was restored from");
        } else if dry_run {
            println!("Would delete {name}");
            deleted += 1;
        } else {
            btrfs(&["subvolume", "delete", &path])?;
            println!("Deleted snapshot {name}");
            deleted += 1;
        }
    }
    Ok(deleted)
}

/// All but the newest snapshots of a list that is sorted by age.
fn oldest(snapshots: &[(u64, String)], keep: NonZeroUsize) -> impl Iterator<Item = &str> {
    let surplus = snapshots.len().saturating_sub(keep.get());
    snapshots[..surplus].iter().map(|(_, name)| name.as_str())
}

/// The names of all Btrfs subvolumes that are mounted anywhere, without their directories.
fn mounted_subvolumes(mountinfo: &str) -> HashSet<&str> {
    mountinfo
        .lines()
        .filter(|line| line.contains(" - btrfs "))
        .filter_map(|line| line.split(' ').nth(3)?.rsplit('/').next())
        .collect()
}

/// A line of `btrfs subvolume show`. A subvolume that is not a snapshot has the parent "-".
fn subvolume_field(path: &str, field: &str) -> Result<Option<String>> {
    let output = btrfs(&["subvolume", "show", path])?;
    let value = output.lines().find_map(|line| line.trim().strip_prefix(field));
    let value = value.with_context(|| format!("btrfs subvolume show {path} has no {field}"))?;
    Ok(Some(value.trim().to_owned()).filter(|value| value != "-"))
}

/// Replace the root subvolume with a writable copy of a snapshot. The running
/// system keeps using the old subvolume, which is renamed, until it reboots.
pub fn rollback(wanted: &str) -> Result<()> {
    ensure!(is_superuser(), "rollback needs root privileges");
    let _lock = db::lock(&Root::open(Path::new("/"))?)?;
    let mount = root_mount()?.context("rollback needs a Btrfs root filesystem")?;
    let (_, name) = snapshots()?
        .into_iter()
        .find(|(id, name)| wanted == name || wanted == id.to_string())
        .with_context(|| format!("no snapshot {wanted}, run `xps rollback` to list them"))?;
    let snapshot = format!("{SNAPSHOTS}/{name}");
    ensure!(
        mount.subvolume != "/",
        "the root filesystem is the top-level subvolume, which cannot be swapped"
    );
    check_boot_by_name(&snapshot)?;
    check_nested_subvolumes(&mount)?;

    let top = TopLevel::mount(&mount.source)?;
    let current = top.path(&mount.subvolume);
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let new = top.path(&format!("{}.xps-new", mount.subvolume));
    let old = top.path(&format!("{}{OLD_SUFFIX}{}", mount.subvolume, timestamp(now)));
    if new.exists() {
        // Left over from an interrupted rollback.
        btrfs(&["subvolume", "delete", text(&new)?])?;
    }

    println!("Restoring {name}");
    btrfs(&["subvolume", "snapshot", &snapshot, text(&new)?])?;
    // Rebuild the boot files for the restored kernel before switching to it, so
    // that a failure leaves the current root in place.
    if let Err(error) = hooks::run(["rebuild-uki", "sign-efi"], &new) {
        btrfs(&["subvolume", "delete", text(&new)?])?;
        return Err(error.context(
            "cannot update the boot entry, so the root was not switched; \
             check the EFI system partition before rebooting",
        ));
    }

    let was_default = default_subvolume()? == btrfs(&["inspect-internal", "rootid", "/"])?.trim();
    fs::rename(&current, &old).context("cannot rename the current root subvolume")?;
    if let Err(error) = fs::rename(&new, &current) {
        fs::rename(&old, &current).context("cannot restore the name of the root subvolume")?;
        return Err(error).context("cannot switch to the restored root subvolume");
    }
    if was_default {
        btrfs(&["subvolume", "set-default", text(&current)?])?;
    }
    move_snapshots(&old, &current)?;

    println!("Restored {name}. Reboot to use it.");
    println!(
        "The replaced root is kept as subvolume {}",
        old.file_name().unwrap_or_default().display()
    );
    Ok(())
}

/// Move /.snapshots to the restored root if it lives inside the old one. A
/// snapshot does not include nested subvolumes, only empty directories.
fn move_snapshots(old: &Path, new: &Path) -> Result<()> {
    let from = old.join(".snapshots");
    let to = new.join(".snapshots");
    if !from.symlink_metadata().is_ok_and(|metadata| metadata.ino() == SUBVOLUME_INODE) {
        return Ok(());
    }
    if to.exists() {
        fs::remove_dir(&to).with_context(|| format!("cannot replace {}", to.display()))?;
    }
    fs::rename(&from, &to).with_context(|| format!("cannot move {}", from.display()))
}

/// A swap keeps the subvolume's name but not its id, so refuse if anything
/// mounts the root by id: the next boot would use the old root.
fn check_boot_by_name(snapshot: &str) -> Result<()> {
    let cmdline = fs::read_to_string("/proc/cmdline")?;
    let by_id = |options: &str| options.contains("subvolid=");
    ensure!(
        !cmdline.split_whitespace().any(|word| word.starts_with("rootflags=") && by_id(word)),
        "the kernel command line selects the root by subvolid, use subvol= instead"
    );
    let fstab = root::read_optional(&Path::new(snapshot).join("etc/fstab"))?.unwrap_or_default();
    let mounts_root_by_id = fstab.lines().any(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        !line.trim_start().starts_with('#')
            && fields.get(1) == Some(&"/")
            && fields.get(3).is_some_and(|o| by_id(o))
    });
    ensure!(
        !mounts_root_by_id,
        "/etc/fstab in the snapshot selects the root by subvolid, use subvol= instead"
    );
    Ok(())
}

/// Other subvolumes nested in the root would be left behind in the old root.
fn check_nested_subvolumes(mount: &RootMount) -> Result<()> {
    let own = format!("{}{SNAPSHOTS}", mount.subvolume.trim_start_matches('/'));
    let output = btrfs(&["subvolume", "list", "-o", "/"])?;
    let nested: Vec<&str> = output
        .lines()
        .filter_map(|line| line.split_once(" path ").map(|(_, path)| path))
        .filter(|path| *path != own)
        .collect();
    ensure!(
        nested.is_empty(),
        "subvolumes nested in the root would be lost by the swap, move them out first: {}",
        nested.join(", ")
    );
    Ok(())
}

fn default_subvolume() -> Result<String> {
    // "ID 256 gen 10 top level 5 path @" or "ID 5 (FS_TREE)"
    let output = btrfs(&["subvolume", "get-default", "/"])?;
    let id = output.split_whitespace().nth(1).context("unexpected btrfs get-default output")?;
    Ok(id.to_owned())
}

/// The filesystem's top-level subvolume, mounted while this value lives.
struct TopLevel;

impl TopLevel {
    fn mount(source: &str) -> Result<Self> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(TOP_LEVEL)?;
        run("mount", &["-t", "btrfs", "-o", "subvolid=5", source, TOP_LEVEL])?;
        Ok(Self)
    }

    fn path(&self, subvolume: &str) -> PathBuf {
        Path::new(TOP_LEVEL).join(subvolume.trim_start_matches('/'))
    }
}

impl Drop for TopLevel {
    fn drop(&mut self) {
        match run("umount", &[TOP_LEVEL]) {
            Ok(_) => _ = fs::remove_dir(TOP_LEVEL),
            Err(error) => eprintln!("warning: {error:#}"),
        }
    }
}

/// Return the mount at / if it is Btrfs. Fails after a rollback, because changes
/// to the replaced root would be lost at the next boot.
fn root_mount() -> Result<Option<RootMount>> {
    let mount = parse_root_mount(&fs::read_to_string("/proc/self/mountinfo")?);
    if let Some(mount) = &mount
        && mount.subvolume.contains(OLD_SUFFIX)
    {
        bail!("this root was replaced by a rollback, reboot first");
    }
    Ok(mount)
}

fn parse_root_mount(mountinfo: &str) -> Option<RootMount> {
    // The last mount at / hides the earlier ones.
    let line = mountinfo.lines().rfind(|line| line.split(' ').nth(4) == Some("/"))?;
    let (mount, filesystem) = line.split_once(" - ")?;
    let mut filesystem = filesystem.split(' ');
    if filesystem.next()? != "btrfs" {
        return None;
    }
    Some(RootMount {
        subvolume: mount.split(' ').nth(3)?.to_owned(),
        source: filesystem.next()?.to_owned(),
    })
}

fn btrfs(args: &[&str]) -> Result<String> {
    run("btrfs", args)
}

fn run(program: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("cannot run {program}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("{program} {} failed: {}", args.join(" "), stderr.trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn text(path: &Path) -> Result<&str> {
    path.to_str().context("path is not UTF-8")
}

/// Format seconds since 1970 as a UTC time like 20261229T170405Z.
fn timestamp(seconds: u64) -> String {
    let (days, time) = (seconds / 86400, seconds % 86400);
    // Count years from March, so that the leap day is the last day of a year.
    let days = days + 719_468;
    let era = days / 146_097;
    let day_of_era = days % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    let (hour, minute, second) = (time / 3600, time / 60 % 60, time % 60);
    format!("{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_timestamps() {
        assert_eq!(timestamp(0), "19700101T000000Z");
        assert_eq!(timestamp(951_782_399), "20000228T235959Z");
        assert_eq!(timestamp(951_782_400), "20000229T000000Z");
        assert_eq!(timestamp(1_798_563_845), "20261229T170405Z");
    }

    #[test]
    fn parses_snapshot_names() {
        assert_eq!(snapshot_id("pre-xps-12-20261229T170405Z"), Some(12));
        assert_eq!(snapshot_id("pre-xps-x-1"), None);
        assert_eq!(snapshot_id("home"), None);
    }

    #[test]
    fn prunes_the_oldest_snapshots() {
        let mut snapshots: Vec<(u64, String)> = ["9-c", "10-a", "2-b", "1-d"]
            .map(|name| format!("{PREFIX}{name}"))
            .map(|name| (snapshot_id(&name).unwrap(), name))
            .into();
        snapshots.sort();
        let names = |keep| {
            oldest(&snapshots, NonZeroUsize::new(keep).unwrap())
                .map(|name| name.strip_prefix(PREFIX).unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(1), ["1-d", "2-b", "9-c"]);
        assert_eq!(names(3), ["1-d"]);
        assert!(names(4).is_empty() && names(100).is_empty());
    }

    #[test]
    fn finds_mounted_subvolumes() {
        let mounts = "30 1 0:25 /@ / rw shared:1 - btrfs /dev/vda2 rw,subvol=/@\n\
                      31 30 0:25 /@snapshots/pre-xps-3-x /mnt ro - btrfs /dev/vda2 ro\n\
                      32 30 0:26 /pre-xps-4-x /x rw - ext4 /dev/vdb rw\n";
        assert_eq!(mounted_subvolumes(mounts), HashSet::from(["@", "pre-xps-3-x"]));
    }

    #[test]
    fn finds_the_root_mount() {
        let btrfs = "20 1 0:18 / /proc rw - proc proc rw\n\
                     30 1 0:25 /@ / rw,relatime shared:1 - btrfs /dev/vda2 rw,subvolid=256,subvol=/@\n";
        let mount = parse_root_mount(btrfs).unwrap();
        assert_eq!((mount.subvolume.as_str(), mount.source.as_str()), ("/@", "/dev/vda2"));
        assert!(parse_root_mount("30 1 8:1 / / rw - ext4 /dev/vda rw\n").is_none());
        let hidden = format!("{btrfs}40 30 0:30 / / rw - overlay overlay rw\n");
        assert!(parse_root_mount(&hidden).is_none());
    }
}
