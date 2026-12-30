//! The computer's disks and partitions, and which of them are safe to use.

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

use crate::config::{Config, Mode};
use crate::system;

pub const ESP_TYPE: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";
pub const LINUX_TYPE: &str = "0fc63daf-8483-4772-8e79-3d69d8477de4";
/// The type of Windows' drives, and of every partition that is made in Windows.
const BASIC_DATA_TYPE: &str = "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7";
/// Partitions that Windows needs, even though they can look empty.
const RESERVED_TYPES: [&str; 5] = [
    ESP_TYPE,
    "e3c9e316-0b5c-4db8-817d-f92df00215ae", // Microsoft reserved
    "de94bba4-06d1-4d40-a16a-bfd50179d6ac", // Windows recovery
    "5808c8aa-7e8f-42e0-85d2-e1e90434cfb3", // logical disk manager metadata
    "af9b60a0-1431-4f62-bc68-3311714a69ad", // logical disk manager data
];
pub const ESP_SIZE: u64 = 512 << 20;
pub const MIN_ROOT_SIZE: u64 = 8 << 30;
const LIVE_LABEL: &str = "XYNCOS";
const COLUMNS: &str = "NAME,PATH,TYPE,SIZE,RO,FSTYPE,LABEL,UUID,PTTYPE,PARTTYPE,PARTUUID,PARTN,\
                       START,LOG-SEC,MOUNTPOINTS,MODEL";

/// A line of lsblk: a disk, a partition, or something that uses one.
#[derive(Clone, Debug, Deserialize)]
pub struct Device {
    pub path: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub size: u64,
    pub ro: bool,
    pub fstype: Option<String>,
    pub label: Option<String>,
    pub uuid: Option<String>,
    pub pttype: Option<String>,
    pub parttype: Option<String>,
    pub partuuid: Option<String>,
    pub partn: Option<u32>,
    /// In units of 512 bytes.
    pub start: Option<u64>,
    #[serde(rename = "log-sec")]
    pub sector_size: u64,
    #[serde(default)]
    pub mountpoints: Vec<Option<String>>,
    pub model: Option<String>,
    #[serde(default)]
    pub children: Vec<Device>,
}

impl Device {
    fn any(&self, test: &impl Fn(&Self) -> bool) -> bool {
        test(self) || self.children.iter().any(|child| child.any(test))
    }

    /// Refuse a device if anything uses it.
    fn check_unused(&self) -> Result<()> {
        let path = &self.path;
        ensure!(!self.ro, "{path} is read-only");
        ensure!(
            !self.any(&|device| device.mountpoints.iter().any(Option::is_some)),
            "{path} is in use, unmount it first"
        );
        ensure!(
            !self.any(&|device| !["disk", "part"].contains(&device.kind.as_str())),
            "{path} is part of a RAID, LVM or encrypted volume that is open"
        );
        Ok(())
    }

    /// Whether this is the disc or USB drive that the installer was started from.
    fn is_live_medium(&self) -> bool {
        self.any(&|device| {
            device.fstype.as_deref() == Some("iso9660")
                && device.label.as_deref() == Some(LIVE_LABEL)
        })
    }

    pub fn check_erasable(&self) -> Result<()> {
        ensure!(self.kind == "disk", "{} is not a whole disk", self.path);
        ensure!(!self.is_live_medium(), "{} is the xyncOS live medium", self.path);
        ensure!(
            // The start and the end of the disk hold the partition table.
            self.size >= ESP_SIZE + MIN_ROOT_SIZE + (2 << 20),
            "{} is too small, xyncOS needs {}",
            self.path,
            size(ESP_SIZE + MIN_ROOT_SIZE + (2 << 20))
        );
        self.check_unused()
    }

    pub fn check_esp(&self) -> Result<()> {
        ensure!(
            self.kind == "part" && self.parttype.as_deref() == Some(ESP_TYPE),
            "{} is not an EFI system partition",
            self.path
        );
        ensure!(self.fstype.as_deref() == Some("vfat"), "{} has no FAT file system", self.path);
        self.check_unused()
    }

    /// Check a partition that will be formatted for the root file system.
    pub fn check_root(&self, overwrite: bool) -> Result<()> {
        let path = &self.path;
        ensure!(self.kind == "part", "{path} is not a partition");
        ensure!(self.pttype.as_deref() == Some("gpt"), "{path} is not on a disk with a GPT");
        ensure!(
            !self.parttype.as_deref().is_some_and(|kind| RESERVED_TYPES.contains(&kind)),
            "{path} is a partition that another system needs"
        );
        ensure!(
            self.size >= MIN_ROOT_SIZE,
            "{path} is too small, xyncOS needs {}",
            size(MIN_ROOT_SIZE)
        );
        self.check_unused()?;
        if let Some(found) = &self.fstype {
            ensure!(
                self.parttype.as_deref() != Some(BASIC_DATA_TYPE),
                "{path} is a Windows partition with {found} on it. To use it, delete it and make \
                 a new, empty one"
            );
        }
        if let Some(found) = &self.fstype
            && !overwrite
        {
            bail!("{path} is not empty, it has {found} on it. Set `overwrite` to delete that");
        }
        Ok(())
    }

    /// One line for a list.
    pub fn describe(&self) -> String {
        let mut text = format!("{}  {}", self.path, size(self.size));
        for part in [&self.model, &self.fstype, &self.label].into_iter().flatten() {
            text.push_str("  ");
            // Labels come from the disk, so do not send control characters to the terminal.
            text.extend(part.trim().chars().filter(|c| !c.is_control()));
        }
        text
    }
}

pub fn size(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.1} GiB", bytes as f64 / f64::from(1 << 30))
    } else {
        format!("{} MiB", bytes >> 20)
    }
}

#[derive(Deserialize)]
pub struct Disks {
    #[serde(rename = "blockdevices")]
    pub disks: Vec<Device>,
}

/// Where to install to.
#[derive(Debug, PartialEq)]
pub enum Target {
    Disk { disk: String },
    Partitions { esp: String, root: String, root_disk: String, root_number: u32 },
}

impl Disks {
    pub fn load() -> Result<Self> {
        Self::parse(&system::output("lsblk", &["--json", "--bytes", "--output", COLUMNS])?)
    }

    pub fn parse(json: &str) -> Result<Self> {
        serde_json::from_str(json).context("cannot understand the output of lsblk")
    }

    /// Return a disk or partition by its path.
    pub fn get(&self, path: &str) -> Result<&Device> {
        self.disks
            .iter()
            .flat_map(|disk| std::iter::once(disk).chain(&disk.children))
            .find(|device| device.path == path)
            .with_context(|| format!("there is no disk or partition {path}"))
    }

    pub fn partitions(&self) -> impl Iterator<Item = &Device> {
        self.disks.iter().flat_map(|disk| &disk.children)
    }

    /// Check that the config's disk or partitions can be used without harm.
    pub fn target(&self, config: &Config) -> Result<Target> {
        let path = |path: &Option<String>| path.clone().context("the target is missing");
        if config.mode == Mode::EraseDisk {
            let disk = path(&config.disk)?;
            self.get(&disk)?.check_erasable()?;
            return Ok(Target::Disk { disk });
        }
        let (esp, root) = (path(&config.esp)?, path(&config.root)?);
        self.get(&esp)?.check_esp()?;
        let device = self.get(&root)?;
        device.check_root(config.overwrite)?;
        let disk = self
            .disks
            .iter()
            .find(|disk| disk.children.iter().any(|child| child.path == root))
            .context("the partition is on no disk")?;
        Ok(Target::Partitions {
            esp,
            root_disk: disk.path.clone(),
            root_number: device.partn.context("the partition has no number")?,
            root,
        })
    }
}

/// The path of partition `number` on a disk, named as the kernel does.
pub fn partition(disk: &str, number: u32) -> String {
    let separator = if disk.ends_with(|c: char| c.is_ascii_digit()) { "p" } else { "" };
    format!("{disk}{separator}{number}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::ERASE;

    const DISKS: &str = include_str!("../tests/disks.json");

    fn erase(disk: &str) -> Result<Target> {
        let config = Config::parse(&ERASE.replace("/dev/nvme0n1", disk))?;
        Disks::parse(DISKS)?.target(&config)
    }

    fn dual(esp: &str, root: &str, overwrite: bool) -> Result<Target> {
        let text = ERASE.replace("erase-disk", "dual-boot").replace(
            r#"disk = "/dev/nvme0n1""#,
            &format!("esp = \"{esp}\"\nroot = \"{root}\"\noverwrite = {overwrite}"),
        );
        Disks::parse(DISKS)?.target(&Config::parse(&text)?)
    }

    fn error(result: Result<Target>) -> String {
        format!("{:#}", result.unwrap_err())
    }

    #[test]
    fn erases_only_unused_whole_disks() {
        assert_eq!(erase("/dev/sda").unwrap(), Target::Disk { disk: "/dev/sda".into() });
        assert!(error(erase("/dev/nvme0n1p5")).contains("not a whole disk"));
        assert!(error(erase("/dev/sdb")).contains("live medium"));
        assert!(error(erase("/dev/sr0")).contains("not a whole disk"));
        assert!(error(erase("/dev/sdc")).contains("too small"));
        assert!(error(erase("/dev/sdd")).contains("in use"));
        assert!(error(erase("/dev/sde")).contains("LVM"));
        assert!(error(erase("/dev/sdz")).contains("no disk"));
    }

    #[test]
    fn dual_boot_protects_other_systems() {
        let (esp, free) = ("/dev/nvme0n1p1", "/dev/nvme0n1p5");
        assert_eq!(
            dual(esp, free, false).unwrap(),
            Target::Partitions {
                esp: esp.into(),
                root: free.into(),
                root_disk: "/dev/nvme0n1".into(),
                root_number: 5,
            }
        );
        // Windows itself, BitLocker or not, is safe even with `overwrite`.
        for overwrite in [false, true] {
            assert!(
                error(dual(esp, "/dev/nvme0n1p3", overwrite)).contains("is a Windows partition")
            );
        }
        for reserved in [esp, "/dev/nvme0n1p2", "/dev/nvme0n1p4"] {
            assert!(
                error(dual(esp, reserved, true)).contains("another system needs"),
                "{reserved}"
            );
        }
        assert!(error(dual(free, free, true)).contains("not an EFI system partition"));
        assert!(error(dual(esp, "/dev/nvme0n1", true)).contains("not a partition"));
        assert!(error(dual(esp, "/dev/sdd1", true)).contains("in use"));
    }

    #[test]
    fn names_partitions() {
        assert_eq!(partition("/dev/sda", 1), "/dev/sda1");
        assert_eq!(partition("/dev/nvme0n1", 2), "/dev/nvme0n1p2");
        assert_eq!(partition("/dev/mmcblk0", 2), "/dev/mmcblk0p2");
    }

    #[test]
    fn descriptions_have_no_control_characters() {
        let disks = Disks::parse(DISKS).unwrap();
        assert!(!disks.get("/dev/nvme0n1p3").unwrap().describe().contains('\u{1b}'));
    }
}
