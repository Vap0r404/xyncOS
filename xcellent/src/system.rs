//! Every change goes through `System`, which only prints it in a dry run.

use std::fs::{self, OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, chown, symlink};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};

const TOOLS: [&str; 13] = [
    "btrfs",
    "chattr",
    "chroot",
    "cryptsetup",
    "loadkeys",
    "lsblk",
    "mkfs.btrfs",
    "mkfs.vfat",
    "mount",
    "sfdisk",
    "umount",
    "wipefs",
    "xps",
];

pub struct System {
    pub dry_run: bool,
}

impl System {
    pub fn new(dry_run: bool) -> Self {
        Self { dry_run }
    }

    /// Check that this computer can be installed from.
    pub fn check(&self) -> Result<()> {
        if self.dry_run {
            return Ok(());
        }
        let owner = fs::metadata("/proc/self").context("/proc is not mounted")?.uid();
        ensure!(owner == 0, "installing needs root privileges");
        ensure!(
            Path::new("/sys/firmware/efi/efivars").is_dir(),
            "this computer was not started in UEFI mode, which xyncOS needs. \
             Turn off \"Legacy\" or \"CSM\" in the firmware settings."
        );
        let path = std::env::var_os("PATH").unwrap_or_default();
        let missing: Vec<&str> = TOOLS
            .into_iter()
            .filter(|tool| !std::env::split_paths(&path).any(|dir| dir.join(tool).is_file()))
            .collect();
        ensure!(missing.is_empty(), "missing programs: {}", missing.join(", "));
        Ok(())
    }

    pub fn run(&self, program: &str, args: &[&str]) -> Result<()> {
        self.run_with_input(program, args, "")
    }

    pub fn run_with_input(&self, program: &str, args: &[&str], input: &str) -> Result<()> {
        self.run_and_show(program, args, input, input)
    }

    /// Like `run_with_input`, for passwords: a dry run does not show the input.
    pub fn run_with_secret(&self, program: &str, args: &[&str], secret: &str) -> Result<()> {
        self.run_and_show(program, args, secret, "(secret)")
    }

    fn run_and_show(&self, program: &str, args: &[&str], input: &str, shown: &str) -> Result<()> {
        let line = format!("{program} {}", args.join(" "));
        if self.dry_run {
            println!("+ {line}");
            for line in shown.lines() {
                println!("    {line}");
            }
            return Ok(());
        }
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .spawn()
            .with_context(|| format!("cannot run {program}"))?;
        // Closes the pipe. A program that does not read its input is not an error.
        _ = child.stdin.take().map(|mut pipe| pipe.write_all(input.as_bytes()));
        let status = child.wait()?;
        ensure!(status.success(), "`{line}` failed: {status}");
        Ok(())
    }

    pub fn create_dir(&self, path: &Path, mode: u32, owner: u32) -> Result<()> {
        if self.dry_run {
            println!("+ create directory {} ({mode:04o})", path.display());
            return Ok(());
        }
        let create = || -> std::io::Result<()> {
            fs::create_dir_all(path)?;
            chown(path, Some(owner), Some(owner))?;
            fs::set_permissions(path, Permissions::from_mode(mode))
        };
        create().with_context(|| format!("cannot create {}", path.display()))
    }

    /// Write a file. An existing one keeps its mode and owner.
    pub fn write(&self, path: &Path, text: &str, mode: u32) -> Result<()> {
        if self.dry_run {
            println!("+ write {}", path.display());
            return Ok(());
        }
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(path)
            .and_then(|mut file| file.write_all(text.as_bytes()))
            .with_context(|| format!("cannot write {}", path.display()))
    }

    /// Change a file of the installed system.
    pub fn edit(&self, path: &Path, change: impl FnOnce(&str) -> Result<String>) -> Result<()> {
        if self.dry_run {
            println!("+ edit {}", path.display());
            return Ok(());
        }
        let text =
            fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
        self.write(path, &change(&text)?, 0o644)
    }

    /// Copy a directory of settings, which then belongs to `owner`. Links are not followed.
    pub fn copy_dir(&self, source: &Path, target: &Path, owner: u32) -> Result<()> {
        if self.dry_run {
            println!("+ copy {} to {}", source.display(), target.display());
            return Ok(());
        }
        self.create_dir(target, 0o755, owner)?;
        let entries =
            fs::read_dir(source).with_context(|| format!("cannot read {}", source.display()))?;
        for entry in entries {
            let entry = entry?;
            let (from, to) = (entry.path(), target.join(entry.file_name()));
            let kind = entry.file_type()?;
            if kind.is_dir() {
                self.copy_dir(&from, &to, owner)?;
                continue;
            }
            ensure!(kind.is_file(), "{} is not a file or directory", from.display());
            fs::copy(&from, &to)
                .and_then(|_| chown(&to, Some(owner), Some(owner)))
                .with_context(|| format!("cannot copy {}", from.display()))?;
        }
        Ok(())
    }

    pub fn symlink(&self, target: &str, path: &Path) -> Result<()> {
        if self.dry_run {
            println!("+ link {} to {target}", path.display());
            return Ok(());
        }
        symlink(target, path).with_context(|| format!("cannot create {}", path.display()))
    }

    pub fn remove(&self, path: &Path) -> Result<()> {
        if self.dry_run {
            println!("+ remove {}", path.display());
            return Ok(());
        }
        let result = match path.symlink_metadata() {
            Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
            Ok(_) => fs::remove_file(path),
            Err(_) => return Ok(()),
        };
        result.with_context(|| format!("cannot remove {}", path.display()))
    }
}

/// Run a program that only reads, also in a dry run, and return its output.
pub fn output(program: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("cannot run {program}"))?;
    if !output.status.success() {
        bail!("{program} failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_settings() {
        let directory = tempfile::tempdir().unwrap();
        let (source, target) = (directory.path().join("skel"), directory.path().join("home"));
        fs::create_dir_all(source.join("app")).unwrap();
        fs::write(source.join("app/settings"), "x = 1").unwrap();
        // Giving files away needs root, so keep them.
        let owner = fs::metadata(&source).unwrap().uid();
        let system = System::new(false);
        system.copy_dir(&source, &target, owner).unwrap();
        assert_eq!(fs::read_to_string(target.join("app/settings")).unwrap(), "x = 1");
        // A link could give the user a file of root.
        symlink("/etc/shadow", source.join("link")).unwrap();
        assert!(system.copy_dir(&source, &target, owner).is_err());
        assert!(!target.join("link").exists());
    }
}
