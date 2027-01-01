//! Runs the program with --dry-run, which needs no root privileges and changes nothing.

use std::fs;
use std::process::{Command, Output};

const CONFIG: &str = r#"
hostname = "box"
root-password = "root secret"
secure-boot-code = "24681357"
[user]
name = "ada"
password = "user secret"
"#;

fn dry_run(target: &str) -> Output {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("install.toml");
    fs::write(&config, format!("{target}\n{CONFIG}")).unwrap();
    Command::new(env!("CARGO_BIN_EXE_xcellent"))
        .args(["--dry-run", "--disks", "tests/disks.json", "--config"])
        .arg(config)
        .output()
        .unwrap()
}

fn plan(target: &str) -> String {
    let output = dry_run(target);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn erase_disk() {
    let plan = plan("mode = \"erase-disk\"\ndisk = \"/dev/sda\"");
    let position = |text: &str| plan.find(text).unwrap_or_else(|| panic!("no {text:?} in {plan}"));
    // The repository is checked before the disk is changed.
    assert!(position("+ xps --root /run/xcellent sync") < position("+ wipefs"));
    assert!(position("size=512MiB, type=c12a7328") < position("+ mkfs.vfat -n XYNC-ESP /dev/sda1"));
    assert!(position("subvol=@snapshots,compress=zstd /dev/sda2") < position("+ xps --root /mnt"));
    assert!(position("hooks/rebuild-uki") < position("hooks/sign-efi"));
    position("type this code:   24681357");
    assert!(!plan.contains("secret"), "a password is shown");
    assert!(position("xync-desktop-hyprland") < position("/etc/skel/.config to /mnt/home/ada/"));
    position("+ write /mnt/etc/motd");
    // Both need the account.
    let account = position("/mnt/etc/passwd");
    assert!(account < position("+ chroot /mnt /usr/lib/xps/hooks/subordinate-ids"));
    assert!(account < position("+ chroot /mnt /usr/bin/nix-setup --no-mount ada"));
    position("xync-providers");
}

#[test]
fn encrypts_the_root_partition() {
    let target = "mode = \"erase-disk\"\ndisk = \"/dev/sda\"";
    let plan = plan(&format!(
        "{target}\nencryption-passphrase = \"the secret words\"\ntimezone = \"Europe/Warsaw\"\n\
         locale = \"pl_PL.UTF-8\"\nkeymap = \"pl\""
    ));
    let position = |text: &str| plan.find(text).unwrap_or_else(|| panic!("no {text:?} in {plan}"));
    assert!(position("+ cryptsetup luksFormat") < position("+ cryptsetup open"));
    assert!(position("+ cryptsetup open") < position("+ mkfs.btrfs"));
    assert!(position("/dev/mapper/xyncos\n") < position("+ mount"));
    assert!(position("+ write /mnt/etc/crypttab") < position("hooks/rebuild-uki"));
    assert!(position("+ umount /mnt\n") < position("+ cryptsetup close xyncos"));
    position("+ link /mnt/etc/localtime to ../usr/share/zoneinfo/Europe/Warsaw");
    position("+ chroot /mnt /usr/bin/locale-gen");
    assert!(!plan.contains("secret words"), "the passphrase is shown");
}

#[test]
fn installs_without_a_desktop() {
    let plan = plan("mode = \"erase-disk\"\ndisk = \"/dev/sda\"\ndesktop = \"none\"");
    for text in ["xync-desktop", "skel", "motd", "xync-session", "xync-providers", "nix-setup"] {
        assert!(!plan.contains(text), "{text}");
    }
    assert!(plan.contains("hooks/subordinate-ids"));
}

#[test]
fn dual_boot_changes_one_partition() {
    let partitions = "esp = \"/dev/nvme0n1p1\"\nroot = \"/dev/nvme0n1p5\"";
    let plan = plan(&format!("mode = \"dual-boot\"\n{partitions}"));
    let changes: Vec<&str> = plan
        .lines()
        .filter(|line| ["+ wipefs", "+ mkfs", "+ sfdisk"].iter().any(|c| line.starts_with(c)))
        .collect();
    assert_eq!(changes.len(), 3, "{changes:?}");
    assert_eq!(changes[0], "+ wipefs --all /dev/nvme0n1p5");
    assert_eq!(
        changes[1],
        "+ sfdisk --quiet --part-type /dev/nvme0n1 5 0fc63daf-8483-4772-8e79-3d69d8477de4"
    );
    assert!(changes[2].starts_with("+ mkfs.btrfs") && changes[2].ends_with(" /dev/nvme0n1p5"));
}

#[test]
fn checks_the_connection_before_the_questions() {
    let output = Command::new(env!("CARGO_BIN_EXE_xcellent"))
        .args(["--dry-run", "--disks", "tests/disks.json"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.find("+ xps --root /run/xcellent sync").unwrap() < text.find("Welcome").unwrap());
}

#[test]
fn refuses_an_unsafe_target() {
    let output = dry_run("mode = \"erase-disk\"\ndisk = \"/dev/sdd\"");
    assert!(!output.status.success() && output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("in use"));
}
