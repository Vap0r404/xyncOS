//! What to install, from a file or from the wizard.

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::region;

/// The accounts and groups that every xyncOS has.
const PASSWD: &str = include_str!("../../recipes/core/xync-filesystem/files/etc/passwd");
const GROUP: &str = include_str!("../../recipes/core/xync-filesystem/files/etc/group");

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Use a whole disk, and delete everything on it.
    EraseDisk,
    /// Use one partition, and share the EFI system partition with other systems.
    DualBoot,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum Desktop {
    #[default]
    Hyprland,
    Niri,
    Swayfx,
    /// Only the command line.
    None,
}

impl Desktop {
    /// The package that brings the desktop and its settings.
    pub fn package(self) -> Option<&'static str> {
        match self {
            Self::Hyprland => Some("xync-desktop-hyprland"),
            Self::Niri => Some("xync-desktop-niri"),
            Self::Swayfx => Some("xync-desktop-swayfx"),
            Self::None => None,
        }
    }

    /// What starts the desktop after logging in.
    pub fn command(self) -> Option<&'static str> {
        match self {
            Self::Hyprland => Some("xync-session Hyprland"),
            Self::Niri => Some("xync-session niri"),
            // SwayFX keeps the name of the program that it is based on.
            Self::Swayfx => Some("xync-session sway"),
            Self::None => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Config {
    pub mode: Mode,
    /// For erase-disk: the disk to erase, such as /dev/nvme0n1.
    pub disk: Option<String>,
    /// For dual-boot: the existing EFI system partition. It is not formatted.
    pub esp: Option<String>,
    /// For dual-boot: the partition to format for xyncOS.
    pub root: Option<String>,
    /// For dual-boot: allow a root partition that has a file system on it.
    #[serde(default)]
    pub overwrite: bool,
    pub hostname: String,
    pub root_password: String,
    pub user: User,
    #[serde(default)]
    pub desktop: Desktop,
    /// A name from /usr/share/zoneinfo.
    #[serde(default = "default_timezone")]
    pub timezone: String,
    #[serde(default = "default_locale")]
    pub locale: String,
    /// The keyboard layout of the text console. Desktops get the one that fits.
    #[serde(default = "default_keymap")]
    pub keymap: String,
    /// Compressed swap in memory.
    #[serde(default = "default_true")]
    pub zram: bool,
    /// Encrypts the root partition, if there is one.
    pub encryption_passphrase: Option<String>,
    /// Queue this computer's key for approval at the next start.
    #[serde(default = "default_true")]
    pub secure_boot: bool,
    /// The code to approve the key with. Random if it is missing.
    pub secure_boot_code: Option<String>,
    /// More options for the kernel. With console=ttyS0, it also gets a login prompt.
    #[serde(default)]
    pub kernel_options: String,
    /// Where to get the packages, instead of the rolling release.
    pub repository: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct User {
    pub name: String,
    pub password: String,
    /// Whether the user can run commands as root with doas.
    #[serde(default = "default_true")]
    pub superuser: bool,
}

fn default_true() -> bool {
    true
}

pub fn default_timezone() -> String {
    "UTC".into()
}

pub fn default_locale() -> String {
    "en_US.UTF-8".into()
}

pub fn default_keymap() -> String {
    "us".into()
}

impl Config {
    pub fn parse(text: &str) -> Result<Self> {
        let config: Self = toml::from_str(text)?;
        config.check()?;
        Ok(config)
    }

    pub fn check(&self) -> Result<()> {
        let (disk, partitions) = (self.disk.is_some(), (self.esp.is_some(), self.root.is_some()));
        match self.mode {
            Mode::EraseDisk => ensure!(
                disk && partitions == (false, false) && !self.overwrite,
                "erase-disk needs `disk`, and not `esp`, `root` or `overwrite`"
            ),
            Mode::DualBoot => ensure!(
                !disk && partitions == (true, true),
                "dual-boot needs `esp` and `root`, and not `disk`"
            ),
        }
        check_hostname(&self.hostname)?;
        check_password(&self.root_password).context("root-password")?;
        check_user_name(&self.user.name)?;
        check_password(&self.user.password).context("user.password")?;
        region::check_timezone(&self.timezone)?;
        region::check_locale(&self.locale)?;
        region::check_keymap(&self.keymap)?;
        if let Some(passphrase) = &self.encryption_passphrase {
            check_passphrase(passphrase).context("encryption-passphrase")?;
        }
        if let Some(code) = &self.secure_boot_code {
            // The limits of MokManager.
            ensure!(
                (8..=256).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_alphanumeric()),
                "secure-boot-code needs 8 to 256 letters and digits"
            );
        }
        ensure!(
            self.kernel_options.bytes().all(|b| (b' '..=b'~').contains(&b)),
            "kernel-options has characters that are not allowed"
        );
        if let Some(repository) = &self.repository {
            ensure!(
                (repository.starts_with("https://") || repository.starts_with("file:///"))
                    && !repository.contains(['"', '\\', '\n']),
                "repository is not an https:// or file:/// URL"
            );
        }
        Ok(())
    }
}

pub fn check_hostname(name: &str) -> Result<()> {
    ensure!(
        (1..=63).contains(&name.len())
            && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !name.starts_with('-')
            && !name.ends_with('-'),
        "a computer name needs 1 to 63 lower case letters, digits and inner hyphens"
    );
    Ok(())
}

pub fn check_user_name(name: &str) -> Result<()> {
    ensure!(
        (1..=32).contains(&name.len())
            && name.starts_with(|c: char| c.is_ascii_lowercase())
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b)),
        "a user name needs up to 32 lower case letters, digits, _ and -, and starts with a letter"
    );
    let taken = |table: &str| table.lines().any(|line| line.split(':').next() == Some(name));
    ensure!(!taken(PASSWD) && !taken(GROUP), "the name {name} is used by the system");
    Ok(())
}

pub fn check_password(password: &str) -> Result<()> {
    ensure!(!password.is_empty(), "the password is empty");
    ensure!(!password.chars().any(char::is_control), "the password has control characters");
    ensure!(password.len() <= 120, "the password is longer than 120 bytes");
    Ok(())
}

/// Nothing slows down someone who tries passphrases on a copy of the disk.
pub fn check_passphrase(passphrase: &str) -> Result<()> {
    check_password(passphrase)?;
    ensure!(passphrase.chars().count() >= 8, "the passphrase has less than 8 characters");
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const ERASE: &str = r#"
        mode = "erase-disk"
        disk = "/dev/nvme0n1"
        hostname = "box"
        root-password = "secret one"
        [user]
        name = "ada"
        password = "secret two"
    "#;

    fn with(from: &str, to: &str) -> Result<Config> {
        assert!(ERASE.contains(from));
        Config::parse(&ERASE.replace(from, to))
    }

    #[test]
    fn reads_a_config() {
        let config = Config::parse(ERASE).unwrap();
        assert_eq!(config.mode, Mode::EraseDisk);
        assert!(config.secure_boot && !config.overwrite);
        assert_eq!(config.desktop, Desktop::Hyprland);
        // Files from before these fields existed still work.
        let region = (config.timezone.as_str(), config.locale.as_str(), config.keymap.as_str());
        assert_eq!(region, ("UTC", "en_US.UTF-8", "us"));
        assert!(config.zram && config.encryption_passphrase.is_none());
        assert!(with("hostname", "encryption-passphrase = \"short\"\nhostname").is_err());
        assert!(with("hostname", "timezone = \"../../etc\"\nhostname").is_err());
        for (name, desktop) in
            [("niri", Desktop::Niri), ("swayfx", Desktop::Swayfx), ("none", Desktop::None)]
        {
            let config = with("hostname", &format!("desktop = \"{name}\"\nhostname")).unwrap();
            assert_eq!(config.desktop, desktop);
        }
        assert!(with("hostname", "desktop = \"gnome\"\nhostname").is_err());
        assert!(with(r#"disk = "/dev/nvme0n1""#, "").is_err());
        assert!(with(r#""erase-disk""#, r#""dual-boot""#).is_err());
        let partitions = "esp = \"/dev/sda1\"\nroot = \"/dev/sda4\"";
        assert!(with(r#"disk = "/dev/nvme0n1""#, partitions).is_err());
        assert!(with("hostname", "overwrite = true\nhostname").is_err());
        assert!(with("hostname", "typo = 1\nhostname").is_err());
        let dual = ERASE
            .replace("erase-disk", "dual-boot")
            .replace(r#"disk = "/dev/nvme0n1""#, partitions);
        assert_eq!(Config::parse(&dual).unwrap().esp.unwrap(), "/dev/sda1");
    }

    #[test]
    fn the_example_is_valid() {
        const EXAMPLE: &str = include_str!("../install.example.toml");
        assert_eq!(Config::parse(EXAMPLE).unwrap().mode, Mode::EraseDisk);
        // The lines for dual-boot and the other options are commented out.
        let dual: Vec<&str> = EXAMPLE
            .lines()
            .filter(|line| !["mode", "disk"].iter().any(|field| line.starts_with(field)))
            .map(|line| line.strip_prefix("# ").filter(|line| line.contains(" = ")).unwrap_or(line))
            .collect();
        let dual = Config::parse(&dual.join("\n")).unwrap();
        assert!(dual.mode == Mode::DualBoot && dual.overwrite && dual.repository.is_some());
    }

    #[test]
    fn rejects_unsafe_values() {
        for name in ["", "Ada", "1a", "a:b", "a b", "../x", "root", "wheel", "dhcpcd", "-a"] {
            assert!(check_user_name(name).is_err(), "{name}");
        }
        for name in ["", "a.b", "a b", "-a", "a-", "Box", "a\nb"] {
            assert!(check_hostname(name).is_err(), "{name}");
        }
        assert!(check_password("a\nroot::0").is_err());
        assert!(check_password("").is_err());
        assert!(check_password("pässwörd :$").is_ok());
        assert!(with("hostname", "secure-boot-code = \"1234\"\nhostname").is_err());
        assert!(with("hostname", "repository = \"http://x\"\nhostname").is_err());
        assert!(with("hostname", "kernel-options = \"a\\nb\"\nhostname").is_err());
    }
}
