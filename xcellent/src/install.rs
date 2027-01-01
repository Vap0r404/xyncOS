//! The installation itself. Everything that can fail without changes is checked first.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use sha_crypt::{Sha512Params, sha512_crypt_b64};

use crate::config::{Config, Desktop, User};
use crate::disks::{Disks, ESP_SIZE, ESP_TYPE, LINUX_TYPE, Target, partition};
use crate::efi;
use crate::guide;
use crate::random;
use crate::region;
use crate::system::{System, output};

const ROOT: &str = "/mnt";
const TRIAL: &str = "/run/xcellent";
/// Public keys that may sign the package repository.
const KEYS: &str = "/etc/xps/keys";
/// The key in the package of xps. All others are for the installation only.
const OWN_KEY: &str = "xyncos-rolling.pub";
const SHELL: &str = "/usr/bin/zsh";
const ESP_LABEL: &str = "XYNC-ESP";
/// Room for three kernel images, during an update, and the boot loader.
const MIN_ESP_FREE: u64 = 64 << 20;
/// Applies to the whole file system, so it has to be in the first mount.
const COMPRESSION: &str = "compress=zstd";
const SUBVOLUMES: [(&str, &str); 3] =
    [("@", ""), ("@home", "/home"), ("@snapshots", "/.snapshots")];
const SERVICES: [&str; 5] = ["dhcpcd", "iwd", "chronyd", "metalog", "nftables"];
/// The name of the opened encrypted partition, in /dev/mapper.
const MAPPING: &str = "xyncos";
/// xps adds what these depend on.
const PACKAGES: [&str; 27] = [
    "xync-filesystem",
    "xync-base",
    "xync-cli-tools",
    "glibc",
    "gcc-libs",
    "busybox",
    "chrony",
    "kbd",
    "metalog",
    "nftables",
    "dinit",
    "linux-mainline",
    "limine",
    "shim",
    "sbctl",
    "binutils",
    "xync-boot",
    "xps",
    "btrfs-progs",
    "util-linux",
    "ca-certificates",
    "dhcpcd",
    "iwd",
    "linux-firmware-network",
    "wireless-regdb",
    "opendoas",
    "zsh",
];

/// Flatpak, Podman, Distrobox and Nix. They come with every desktop.
const PROVIDERS: &str = "xync-providers";

/// Everything to install.
fn packages(desktop: Desktop, encrypted: bool) -> Vec<&'static str> {
    PACKAGES
        .into_iter()
        .chain(encrypted.then_some("cryptsetup"))
        .chain(desktop.package().into_iter().flat_map(|package| [package, PROVIDERS]))
        .collect()
}

fn step(text: &str) {
    println!("==> {text}");
}

fn target(path: &str) -> PathBuf {
    PathBuf::from(format!("{ROOT}{path}"))
}

pub fn install(system: &System, config: &Config, disks: &Disks) -> Result<()> {
    let selected = disks.target(config)?;
    let mounts = fs::read_to_string("/proc/mounts").context("cannot read /proc/mounts")?;
    let mounted = |line: &str| line.split(' ').nth(1).is_some_and(|path| path == ROOT);
    ensure!(!mounts.lines().any(mounted), "something is mounted at {ROOT}, unmount it first");

    step("Checking the package repository");
    check_repository(system, config.repository.as_deref(), config.desktop)?;

    ensure!(
        config.encryption_passphrase.is_none() || !Path::new(&mapping()).exists(),
        "an encrypted partition is still open, close it first: cryptsetup close {MAPPING}"
    );

    // From here on, the target is changed.
    let (esp, root) = match &selected {
        Target::Disk { disk } => partition_disk(system, disk)?,
        Target::Partitions { esp, root, root_disk, root_number } => {
            step(&format!("Preparing {root}"));
            system.run("wipefs", &["--all", root])?;
            // Otherwise Windows offers to format it.
            let number = root_number.to_string();
            system.run("sfdisk", &["--quiet", "--part-type", root_disk, &number, LINUX_TYPE])?;
            (esp.clone(), root.clone())
        }
    };
    // What is on the partition: the file system, or what encrypts it.
    let mut encrypted = Encrypted { system, uuid: None };
    let root = match &config.encryption_passphrase {
        Some(passphrase) => encrypted.create(&root, passphrase)?,
        None => root,
    };
    let uuid = random::uuid()?;
    step(&format!("Formatting {root}"));
    system
        .run("mkfs.btrfs", &["--quiet", "--force", "--label", "xyncOS", "--uuid", &uuid, &root])?;

    let mut mounted = Mounted { system, paths: Vec::new() };
    let uuids = (uuid.as_str(), encrypted.uuid.as_deref());
    let result = fill(system, config, &selected, &esp, &root, uuids, &mut mounted);
    let unmounted = mounted.unmount();
    let closed = encrypted.close();
    let code = result?;
    unmounted?;
    closed?;

    let secure_boot = efi::secure_boot_is_on();
    let desktop = config.desktop.command();
    print!("{}", guide::finished(code.as_deref(), secure_boot, config.user.superuser, desktop));
    if system.dry_run {
        println!("This was a dry run, so nothing was changed.");
    }
    Ok(())
}

/// Download the index and look for the packages, before the disk is changed.
pub fn check_repository(system: &System, repository: Option<&str>, desktop: Desktop) -> Result<()> {
    system.remove(Path::new(TRIAL))?;
    system.create_dir(&PathBuf::from(TRIAL).join("etc/xps"), 0o755, 0)?;
    use_repository(system, repository, Path::new(TRIAL))?;
    system.run("xps", &["--root", TRIAL, "sync"]).context(
        "cannot reach the package repository, and nothing was changed. Check the network cable \
         or the VM's network adapter, or connect to Wi-Fi with `iwctl`",
    )?;
    // The live system always has cryptsetup, so its package is always expected.
    for package in packages(desktop, true) {
        if !system.dry_run {
            output("xps", &["--root", TRIAL, "info", package])
                .context("the package repository is incomplete, and nothing was changed")?;
        }
    }
    system.remove(Path::new(TRIAL))
}

fn use_repository(system: &System, repository: Option<&str>, root: &Path) -> Result<()> {
    let Some(repository) = repository else { return Ok(()) };
    let text = format!("repository = \"{repository}\"\n");
    system.write(&root.join("etc/xps/xps.conf"), &text, 0o644)?;
    // Trust the same keys as the live system.
    let directory = root.join(KEYS.trim_start_matches('/'));
    system.create_dir(&directory, 0o755, 0)?;
    for name in extra_keys(system)? {
        let source = Path::new(KEYS).join(&name);
        let text = fs::read_to_string(&source)
            .with_context(|| format!("cannot read {}", source.display()))?;
        system.write(&directory.join(name), &text, 0o644)?;
    }
    Ok(())
}

/// Undo `use_repository` once the packages are installed.
fn forget_repository(system: &System, root: &Path) -> Result<()> {
    system.remove(&root.join("etc/xps/xps.conf"))?;
    for name in extra_keys(system)? {
        system.remove(&root.join(KEYS.trim_start_matches('/')).join(name))?;
    }
    Ok(())
}

/// The names of the keys that somebody added to the live system, for another repository.
fn extra_keys(system: &System) -> Result<Vec<OsString>> {
    if system.dry_run || !Path::new(KEYS).is_dir() {
        return Ok(Vec::new());
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(KEYS).with_context(|| format!("cannot read {KEYS}"))? {
        let name = entry?.file_name();
        if name != OWN_KEY && Path::new(&name).extension().is_some_and(|e| e == "pub") {
            names.push(name);
        }
    }
    Ok(names)
}

/// Create a partition table with an EFI system partition and a root partition.
fn partition_disk(system: &System, disk: &str) -> Result<(String, String)> {
    step(&format!("Erasing {disk}"));
    let (esp, root) = (partition(disk, 1), partition(disk, 2));
    system.run("wipefs", &["--all", "--force", disk])?;
    let table = format!(
        "label: gpt\n\
         size={}MiB, type={ESP_TYPE}, name=\"EFI system partition\"\n\
         type={LINUX_TYPE}, name=\"xyncOS\"\n",
        ESP_SIZE >> 20
    );
    // --wipe-partitions: old file systems can reappear where the new partitions start.
    let options = ["--quiet", "--wipe", "always", "--wipe-partitions", "always", disk];
    system.run_with_input("sfdisk", &options, &table)?;
    if !system.dry_run {
        for path in [&esp, &root] {
            wait_for(Path::new(path))?;
        }
    }
    step(&format!("Formatting {esp}"));
    system.run("mkfs.vfat", &["-n", ESP_LABEL, &esp])?;
    Ok((esp, root))
}

fn wait_for(path: &Path) -> Result<()> {
    for _ in 0..100 {
        if path.exists() {
            return Ok(());
        }
        sleep(Duration::from_millis(100));
    }
    anyhow::bail!("{} did not appear", path.display())
}

fn mapping() -> String {
    format!("/dev/mapper/{MAPPING}")
}

/// An encrypted partition to close again, also after an error.
struct Encrypted<'a> {
    system: &'a System,
    uuid: Option<String>,
}

impl Encrypted<'_> {
    /// Encrypt a partition, and return the device to use instead.
    fn create(&mut self, partition: &str, passphrase: &str) -> Result<String> {
        step(&format!("Encrypting {partition}"));
        let uuid = random::uuid()?;
        let format = ["luksFormat", "--batch-mode", "--type", "luks2", "--uuid", &uuid];
        let arguments = [&format[..], &["--key-file", "-", partition]].concat();
        self.system.run_with_secret("cryptsetup", &arguments, passphrase)?;
        let arguments = ["open", "--key-file", "-", partition, MAPPING];
        self.system.run_with_secret("cryptsetup", &arguments, passphrase)?;
        self.uuid = Some(uuid);
        Ok(mapping())
    }

    fn close(&mut self) -> Result<()> {
        match self.uuid.take() {
            Some(_) => self.system.run("cryptsetup", &["close", MAPPING]),
            None => Ok(()),
        }
    }
}

impl Drop for Encrypted<'_> {
    fn drop(&mut self) {
        _ = self.close();
    }
}

/// File systems to unmount again, also after an error.
struct Mounted<'a> {
    system: &'a System,
    paths: Vec<String>,
}

impl Mounted<'_> {
    fn mount(&mut self, kind: &str, options: &str, source: &str, path: &str) -> Result<()> {
        let path = format!("{ROOT}{path}");
        self.system.run("mount", &["-t", kind, "-o", options, source, &path])?;
        self.paths.push(path);
        Ok(())
    }

    fn unmount(&mut self) -> Result<()> {
        let mut result = Ok(());
        while let Some(path) = self.paths.pop() {
            result = result.and(self.system.run("umount", &[&path]));
        }
        result
    }
}

impl Drop for Mounted<'_> {
    fn drop(&mut self) {
        _ = self.unmount();
    }
}

/// Install into the formatted partitions. Returns the code to approve the key with.
fn fill(
    system: &System,
    config: &Config,
    selected: &Target,
    esp: &str,
    root: &str,
    uuids: (&str, Option<&str>),
    mounted: &mut Mounted,
) -> Result<Option<String>> {
    step("Creating the subvolumes");
    mounted.mount("btrfs", COMPRESSION, root, "")?;
    for (name, _) in SUBVOLUMES {
        system.run("btrfs", &["subvolume", "create", &format!("{ROOT}/{name}")])?;
    }
    mounted.unmount()?;
    for (name, path) in SUBVOLUMES {
        if !path.is_empty() {
            // Snapshots keep old setuid programs, so do not let users in.
            let mode = if name == "@snapshots" { 0o750 } else { 0o755 };
            system.create_dir(&target(path), mode, 0)?;
        }
        mounted.mount("btrfs", &format!("subvol={name},{COMPRESSION}"), root, path)?;
        if name == "@snapshots" {
            // Now the subvolume itself, instead of the directory it is mounted on.
            system.create_dir(&target(path), 0o750, 0)?;
        }
    }
    system.create_dir(&target("/boot"), 0o755, 0)?;
    mounted.mount("vfat", "umask=0077", esp, "/boot")?;
    check_esp_space(system, config)?;

    step("Installing the packages");
    system.create_dir(&target("/etc/xps"), 0o755, 0)?;
    use_repository(system, config.repository.as_deref(), Path::new(ROOT))?;
    system.run("xps", &["--root", ROOT, "sync"])?;
    let mut arguments = vec!["--root", ROOT, "install"];
    arguments.extend(packages(config.desktop, config.encryption_passphrase.is_some()));
    system.run("xps", &arguments)?;
    if config.repository.is_some() {
        forget_repository(system, Path::new(ROOT))?;
    }

    step("Configuring the system");
    // Read again: formatting gave the EFI system partition a new UUID.
    let device = if system.dry_run { None } else { Some(Disks::load()?.get(esp)?.clone()) };
    let esp_uuid = match &device {
        Some(device) => device.uuid.clone().context("the EFI system partition has no UUID")?,
        None => "ESP-UUID".to_owned(),
    };
    configure(system, config, uuids, &esp_uuid)?;
    system.run("chroot", &[ROOT, "/usr/bin/locale-gen"])?;
    // There is nothing to correct yet, and there will not be anything later.
    system.run("chroot", &[ROOT, "/usr/lib/xps/hooks/password-dates"])?;
    // For containers of the new user, also if Podman is only installed later.
    system.run("chroot", &[ROOT, "/usr/lib/xps/hooks/subordinate-ids"])?;
    if config.desktop != Desktop::None {
        // Not mounted here, because this is not the running system.
        system.run("chroot", &[ROOT, "/usr/bin/nix-setup", "--no-mount", &config.user.name])?;
    }

    step("Installing the boot files");
    // Kernels and keys that an earlier installation left there no longer work.
    system.remove(&target("/boot/EFI/xyncOS"))?;
    mounted.mount("proc", "nosuid,noexec,nodev", "proc", "/proc")?;
    mounted.mount("sysfs", "nosuid,noexec,nodev", "sysfs", "/sys")?;
    mounted.mount("devtmpfs", "nosuid", "devtmpfs", "/dev")?;
    for hook in ["rebuild-uki", "sign-efi"] {
        system.run("chroot", &[ROOT, &format!("/usr/lib/xps/hooks/{hook}")])?;
    }

    if let Some(device) = &device {
        let sectors = device.sector_size / 512;
        let entry = efi::Partition {
            number: device.partn.context("the EFI system partition has no number")?,
            start: device.start.context("the EFI system partition has no start")? / sectors,
            size: device.size / device.sector_size,
            uuid: device.partuuid.clone().context("the EFI system partition has no GUID")?,
        };
        if let Err(error) = efi::add_boot_entry(system, &entry) {
            // Firmware also starts EFI/BOOT/BOOTX64.EFI, but in dual-boot that can be
            // another system's.
            ensure!(matches!(selected, Target::Disk { .. }), error);
            eprintln!("warning: {error:#}");
        }
    } else {
        println!("+ add a boot entry to the firmware");
    }

    let volume = match selected {
        Target::Disk { .. } => format!("\"{ESP_LABEL}\""),
        Target::Partitions { .. } => "the volume that has \"EFI\" on it".to_owned(),
    };
    system.write(&target("/root/secure-boot.txt"), &guide::by_hand(&volume), 0o600)?;
    if !config.secure_boot {
        return Ok(None);
    }
    step("Asking for the approval of this computer's key");
    let code = config.secure_boot_code.clone().map_or_else(random::code, Ok)?;
    let certificate = target("/boot/EFI/xyncOS/xyncos-mok.cer");
    let certificate = if system.dry_run {
        Vec::new()
    } else {
        fs::read(&certificate).context("cannot read this computer's certificate")?
    };
    efi::request_approval(system, &certificate, &code)?;
    Ok(Some(code))
}

/// Other systems share the partition, so it can be almost full.
fn check_esp_space(system: &System, config: &Config) -> Result<()> {
    if system.dry_run || config.esp.is_none() {
        return Ok(());
    }
    let boot = format!("{ROOT}/boot");
    // -P keeps each file system on one line.
    let report = output("df", &["-P", "-k", &boot])?;
    let free: u64 = report
        .lines()
        .nth(1)
        .and_then(|line| line.split_whitespace().nth(3))
        .and_then(|number| number.parse().ok())
        .context("cannot understand the output of df")?;
    ensure!(
        free << 10 >= MIN_ESP_FREE,
        "the EFI system partition has only {} MiB free, xyncOS needs {} MiB",
        free >> 10,
        MIN_ESP_FREE >> 20
    );
    Ok(())
}

/// Add the user, and give root the same shell.
fn accounts(passwd: &str, user: &str) -> Result<String> {
    let root = "root:x:0:0:root:/root:";
    ensure!(passwd.contains(&format!("{root}/usr/bin/sh\n")), "/etc/passwd has no root account");
    let passwd = passwd.replacen(&format!("{root}/usr/bin/sh"), &format!("{root}{SHELL}"), 1);
    Ok(format!("{passwd}{user}:x:1000:1000:{user}:/home/{user}:{SHELL}\n"))
}

/// Set the password of root and add the user. The date of a password must not be 0, which means
/// that it has to be changed at the next login.
fn shadow(text: &str, root_hash: &str, user: &str, user_hash: &str, day: u64) -> Result<String> {
    let mut lines: Vec<_> = text.lines().map(str::to_owned).collect();
    let root = lines.iter_mut().find(|line| line.starts_with("root:!:"));
    *root.context("/etc/shadow has no locked root account")? =
        format!("root:{root_hash}:{day}::::::");
    lines.push(format!("{user}:{user_hash}:{day}::::::\n"));
    Ok(lines.join("\n"))
}

/// Days since 1970, but never 0, even if the clock is wrong.
fn today() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    (now.as_secs() / 86400).max(1)
}

fn configure(
    system: &System,
    config: &Config,
    (uuid, encrypted): (&str, Option<&str>),
    esp_uuid: &str,
) -> Result<()> {
    system.edit(&target("/etc/fstab"), |text| Ok(format!("{text}{}", fstab(uuid, esp_uuid))))?;
    system.create_dir(&target("/etc/kernel"), 0o755, 0)?;
    system.write(&target("/etc/kernel/cmdline"), &cmdline(config, uuid), 0o644)?;
    if let Some(uuid) = encrypted {
        system.write(&target("/etc/crypttab"), &crypttab(uuid), 0o644)?;
    }

    let zone = format!("../usr/share/zoneinfo/{}", config.timezone);
    system.symlink(&zone, &target("/etc/localtime"))?;
    let console = region::vconsole(&config.keymap, &config.locale);
    system.write(&target("/etc/vconsole.conf"), &console, 0o644)?;
    system.write(&target("/etc/locale.conf"), &format!("LANG={}\n", config.locale), 0o644)?;
    if config.locale != "C.UTF-8" {
        system.edit(&target("/etc/locale.gen"), |text| {
            Ok(format!("{text}{} UTF-8\n", config.locale))
        })?;
    }

    let host = &config.hostname;
    system.write(&target("/etc/hostname"), &format!("{host}\n"), 0o644)?;
    system.edit(&target("/etc/hosts"), |text| {
        Ok(text.replace("127.0.1.1\txyncos\n", &format!("127.0.1.1\t{host}\n")))
    })?;

    let user = &config.user.name;
    let root_hash = hash(&config.root_password)?;
    let user_hash = hash(&config.user.password)?;
    let today = today();
    system.edit(&target("/etc/passwd"), |text| accounts(text, user))?;
    system.edit(&target("/etc/group"), |text| add_to_groups(text, &config.user))?;
    system
        .edit(&target("/etc/shadow"), |text| shadow(text, &root_hash, user, &user_hash, today))?;
    let home = target(&format!("/home/{user}"));
    system.create_dir(&home, 0o700, 1000)?;
    if let Some(command) = config.desktop.command() {
        // The desktop starts without them too, but not with xyncOS's settings.
        system.copy_dir(&target("/etc/skel/.config"), &home.join(".config"), 1000)?;
        system.write(&target("/etc/motd"), &guide::motd(command), 0o644)?;
    }

    for service in services(config) {
        let link = target(&format!("/etc/dinit.d/boot.d/{service}"));
        system.symlink(&format!("../{service}"), &link)?;
    }
    Ok(())
}

/// The services to start at boot, besides the ones that every system starts.
fn services(config: &Config) -> Vec<&'static str> {
    let mut services = SERVICES.to_vec();
    if config.zram {
        services.push("zram-swap");
    }
    // Someone who wants the kernel's messages on the serial port also wants to log in there.
    let is_serial = |word: &str| word == "console=ttyS0" || word.starts_with("console=ttyS0,");
    if config.kernel_options.split_whitespace().any(is_serial) {
        services.push("getty-ttyS0");
    }
    services
}

fn hash(password: &str) -> Result<String> {
    let (rounds, salt) = (100_000, random::salt()?);
    let parameters = Sha512Params::new(rounds)
        .map_err(|error| anyhow::anyhow!("invalid hash parameters: {error:?}"))?;
    let hash = sha512_crypt_b64(password.as_bytes(), salt.as_bytes(), &parameters)
        .map_err(|error| anyhow::anyhow!("cannot hash the password: {error:?}"))?;
    Ok(format!("$6$rounds={rounds}${salt}${hash}"))
}

/// Give the user a group of their own, and the rights of these groups:
/// audio for sound, power for restarting, seat for the screen, keyboard and mouse, and wheel
/// for becoming root with doas.
fn add_to_groups(text: &str, user: &User) -> Result<String> {
    let mut text = text.to_owned();
    let name = &user.name;
    for group in ["audio", "power", "seat", "wheel"] {
        if group == "wheel" && !user.superuser {
            continue;
        }
        let line = text.lines().find(|line| line.starts_with(&format!("{group}:x:")));
        let line = line.with_context(|| format!("/etc/group has no group {group}"))?.to_owned();
        ensure!(line.ends_with(':'), "the group {group} already has members");
        text = text.replacen(&format!("\n{line}\n"), &format!("\n{line}{name}\n"), 1);
    }
    Ok(format!("{text}{name}:x:1000:\n"))
}

fn fstab(uuid: &str, esp_uuid: &str) -> String {
    let mut text = String::new();
    for (name, path) in SUBVOLUMES {
        let path = if path.is_empty() { "/" } else { path };
        text += &format!("UUID={uuid}  {path}  btrfs  subvol={name},{COMPRESSION}  0  0\n");
    }
    text + &format!("UUID={esp_uuid}  /boot  vfat  umask=0077  0  2\n")
}

/// Which partition to open with a passphrase. `rebuild-uki` copies it into the initramfs.
fn crypttab(uuid: &str) -> String {
    format!(
        "# Encrypted partitions that are opened before the system starts. Run\n\
         # `doas /usr/lib/xps/hooks/rebuild-uki` and `sign-efi` after a change.\n\
         # <name>  <device>  <key file>  <options>\n\
         {MAPPING}  UUID={uuid}  none  luks\n"
    )
}

fn cmdline(config: &Config, uuid: &str) -> String {
    let device = match config.encryption_passphrase {
        Some(_) => mapping(),
        None => format!("UUID={uuid}"),
    };
    // Without rootfstype, the initramfs tries other file systems first, which log errors.
    let mut text =
        format!("root={device} rootfstype=btrfs rootflags=subvol=@,{COMPRESSION} rw quiet");
    if config.secure_boot {
        // Otherwise root could change the running kernel, which Secure Boot protects.
        text += " lockdown=integrity";
    }
    if !config.kernel_options.trim().is_empty() {
        text += &format!(" {}", config.kernel_options.trim());
    }
    text + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::ERASE;

    #[test]
    fn boots_from_the_subvolume_by_name() {
        let config = Config::parse(ERASE).unwrap();
        assert_eq!(
            cmdline(&config, "U"),
            "root=UUID=U rootfstype=btrfs rootflags=subvol=@,compress=zstd rw quiet lockdown=integrity\n"
        );
        let secret = Some("a passphrase".into());
        let encrypted = Config { encryption_passphrase: secret, ..config.clone() };
        assert!(cmdline(&encrypted, "U").starts_with("root=/dev/mapper/xyncos rootfstype="));
        assert!(!cmdline(&encrypted, "U").contains("passphrase"));
        assert!(crypttab("V").ends_with("\nxyncos  UUID=V  none  luks\n"));
        let config = Config { secure_boot: false, kernel_options: " a=b ".into(), ..config };
        assert_eq!(
            cmdline(&config, "U"),
            "root=UUID=U rootfstype=btrfs rootflags=subvol=@,compress=zstd rw quiet a=b\n"
        );
        let fstab = fstab("U", "1234-ABCD");
        assert!(fstab.contains("UUID=U  /  btrfs  subvol=@,compress=zstd  0  0\n"));
        assert!(fstab.contains("UUID=U  /.snapshots  btrfs  subvol=@snapshots,"));
        assert!(fstab.ends_with("UUID=1234-ABCD  /boot  vfat  umask=0077  0  2\n"));
        // `xps rollback` refuses this.
        assert!(!fstab.contains("subvolid"));
    }

    #[test]
    fn gives_everyone_the_default_shell() {
        let files =
            concat!(env!("CARGO_MANIFEST_DIR"), "/../recipes/core/xync-filesystem/files/etc");
        let passwd = fs::read_to_string(format!("{files}/passwd")).unwrap();
        let changed = accounts(&passwd, "ada").unwrap();
        assert!(changed.starts_with("root:x:0:0:root:/root:/usr/bin/zsh\n"));
        assert!(changed.ends_with("\nada:x:1000:1000:ada:/home/ada:/usr/bin/zsh\n"));
        // Service users still cannot log in.
        assert_eq!(
            changed.matches("/usr/bin/false\n").count(),
            passwd.matches("/usr/bin/false\n").count()
        );
        assert!(accounts("root:x:0:0:root:/root:/bin/x\n", "ada").is_err());
        let shells = fs::read_to_string(format!("{files}/shells")).unwrap();
        assert!(shells.lines().any(|line| line == SHELL));
    }

    #[test]
    fn starts_a_login_on_the_serial_console() {
        let config = Config::parse(ERASE).unwrap();
        assert_eq!(services(&config).last(), Some(&"zram-swap"));
        let config = Config { zram: false, ..config };
        assert_eq!(services(&config), SERVICES);
        let serial = Config { kernel_options: "console=ttyS0,115200 a".into(), ..config };
        assert_eq!(services(&serial).last(), Some(&"getty-ttyS0"));
    }

    #[test]
    fn adds_the_package_of_the_desktop() {
        assert!(packages(Desktop::Hyprland, false).contains(&"xync-desktop-hyprland"));
        assert!(packages(Desktop::Hyprland, false).contains(&PROVIDERS));
        assert_eq!(packages(Desktop::None, false), PACKAGES);
        assert!(packages(Desktop::None, true).contains(&"cryptsetup"));
    }

    #[test]
    fn edits_the_shipped_account_files() {
        let group = include_str!("../../recipes/core/xync-filesystem/files/etc/group");
        let mut user = User { name: "ada".into(), password: "x".into(), superuser: true };
        let changed = add_to_groups(group, &user).unwrap();
        for line in ["audio:x:29:ada", "power:x:85:ada", "seat:x:84:ada", "wheel:x:10:ada"] {
            assert!(changed.contains(&format!("\n{line}\n")), "{line}");
        }
        assert!(changed.ends_with("\nada:x:1000:\n"));
        assert!(add_to_groups(&changed, &user).is_err());
        user.superuser = false;
        assert!(add_to_groups(group, &user).unwrap().contains("\nwheel:x:10:\n"));
        let text = include_str!("../../recipes/core/xync-filesystem/files/etc/shadow");
        let changed = shadow(text, "HASH", "ada", "OTHER", 20818).unwrap();
        assert!(changed.starts_with("root:HASH:20818::::::\nmessagebus:!:"));
        assert!(changed.ends_with("::::::\nada:OTHER:20818::::::\n"));
        assert!(changed.lines().all(|line| line.split(':').count() == 9 && !line.contains(":0:")));
        assert!(shadow(&changed, "HASH", "ada", "OTHER", 1).is_err());
        let hosts = include_str!("../../recipes/core/xync-filesystem/files/etc/hosts");
        assert!(hosts.contains("127.0.1.1\txyncos\n"));
    }

    #[test]
    fn hashes_passwords() {
        let hash = hash("secret").unwrap();
        assert!(hash.starts_with("$6$rounds=100000$") && !hash.contains([':', '\n']));
        assert!(sha_crypt::sha512_check("secret", &hash).is_ok());
    }
}
