//! Asks for everything that the installation needs.

use std::io::{BufRead, IsTerminal, Write};
use std::process::Command;

use anyhow::{Result, ensure};

use crate::config::{self, Config, Desktop, Mode, User};
use crate::disks::{Device, Disks};
use crate::efi;
use crate::region;

struct Wizard<'a> {
    input: &'a mut dyn BufRead,
    output: &'a mut dyn Write,
}

impl Wizard<'_> {
    fn say(&mut self, text: &str) -> Result<()> {
        writeln!(self.output, "{text}")?;
        Ok(())
    }

    fn ask(&mut self, question: &str) -> Result<String> {
        write!(self.output, "{question} ")?;
        self.output.flush()?;
        let mut line = String::new();
        ensure!(self.input.read_line(&mut line)? > 0, "the input ended");
        Ok(line.trim_end_matches(['\r', '\n']).to_owned())
    }

    /// Ask until the answer passes the check. An empty answer means the default.
    fn ask_valid(
        &mut self,
        question: &str,
        default: &str,
        check: impl Fn(&str) -> Result<()>,
    ) -> Result<String> {
        loop {
            let answer = self.ask(question)?;
            let answer = if answer.is_empty() { default.to_owned() } else { answer };
            match check(&answer) {
                Ok(()) => return Ok(answer),
                Err(error) => self.say(&format!("Sorry, {error:#}."))?,
            }
        }
    }

    fn yes(&mut self, question: &str) -> Result<bool> {
        loop {
            match self.ask(&format!("{question} [y/n]"))?.to_lowercase().as_str() {
                "y" | "yes" => return Ok(true),
                "n" | "no" => return Ok(false),
                _ => self.say("Please type y or n.")?,
            }
        }
    }

    fn password(&mut self, question: &str) -> Result<String> {
        self.new_secret(question, config::check_password)
    }

    fn new_secret(&mut self, question: &str, check: fn(&str) -> Result<()>) -> Result<String> {
        loop {
            let first = self.secret(question)?;
            if let Err(error) = check(&first) {
                self.say(&format!("Sorry, {error:#}."))?;
            } else if self.secret("Type it again:")? != first {
                self.say("Those were not the same.")?;
            } else {
                return Ok(first);
            }
        }
    }

    fn secret(&mut self, question: &str) -> Result<String> {
        let echo = Echo::off();
        let answer = self.ask(question);
        drop(echo);
        self.say("")?;
        answer
    }

    /// Return the index of the chosen line.
    fn choose(&mut self, question: &str, lines: &[String]) -> Result<usize> {
        for (index, line) in lines.iter().enumerate() {
            self.say(&format!("  {}) {line}", index + 1))?;
        }
        loop {
            let answer = self.ask(&format!("{question} [1-{}]:", lines.len()))?;
            match answer.trim().parse::<usize>() {
                Ok(number) if (1..=lines.len()).contains(&number) => return Ok(number - 1),
                _ => self.say("Please type one of the numbers.")?,
            }
        }
    }

    fn choose_device(&mut self, question: &str, devices: &[&Device]) -> Result<String> {
        let lines: Vec<String> = devices.iter().map(|device| device.describe()).collect();
        Ok(devices[self.choose(question, &lines)?].path.clone())
    }
}

/// Turns the terminal's echo off while it lives, so that passwords stay hidden.
struct Echo;

impl Echo {
    fn off() -> Option<Self> {
        let set = |mode| Command::new("stty").arg(mode).status().is_ok_and(|s| s.success());
        // Not then_some, which would create and drop the value in either case.
        (std::io::stdin().is_terminal() && set("-echo")).then(|| Self)
    }
}

impl Drop for Echo {
    fn drop(&mut self) {
        _ = Command::new("stty").arg("echo").status();
    }
}

/// Returns None if the user does not want to continue. `use_keymap` changes the layout of the
/// keyboard, before anyone types a password with it.
pub fn ask(
    disks: &Disks,
    use_keymap: impl Fn(&str) -> Result<()>,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
) -> Result<Option<Config>> {
    let mut wizard = Wizard { input, output };
    let whole: Vec<&Device> =
        disks.disks.iter().filter(|disk| disk.check_erasable().is_ok()).collect();
    let esps: Vec<&Device> = disks.partitions().filter(|p| p.check_esp().is_ok()).collect();
    let roots: Vec<&Device> = disks.partitions().filter(|p| p.check_root(true).is_ok()).collect();
    let dual = !esps.is_empty() && !roots.is_empty();
    ensure!(
        !whole.is_empty() || dual,
        "there is no disk that xyncOS can use. It needs an empty disk or partition"
    );

    wizard.say(
        "Welcome to xcellent, the xyncOS installer.\n\n\
         Nothing is changed until you confirm at the end. Press Ctrl+C to stop.\n\
         xyncOS is downloaded while it is installed.\n\n\
         Press Enter to take what is in [brackets].",
    )?;
    let keymap = wizard.ask_valid(
        "\nKeyboard layout, like us, pl, de-latin1 or uk [us]:",
        &config::default_keymap(),
        |name| region::check_keymap(name).and_then(|()| use_keymap(name)),
    )?;
    let locale = wizard.ask_valid(
        "Language, like pl_PL.UTF-8 [en_US.UTF-8]:",
        &config::default_locale(),
        region::check_locale,
    )?;
    let timezone = wizard.ask_valid(
        "Time zone, like Europe/Warsaw [UTC]:",
        &config::default_timezone(),
        region::check_timezone,
    )?;

    wizard.say("\nWhere should xyncOS go?")?;
    let mut modes = Vec::new();
    if !whole.is_empty() {
        modes.push((Mode::EraseDisk, "Use a whole disk, and delete everything on it"));
    }
    if dual {
        modes.push((Mode::DualBoot, "Use one partition, and keep the other systems, like Windows"));
    }
    let lines: Vec<String> = modes.iter().map(|(_, text)| (*text).to_owned()).collect();
    let mode = modes[wizard.choose("Choice", &lines)?].0;

    let (mut disk, mut esp, mut root) = (None, None, None);
    if mode == Mode::EraseDisk {
        wizard.say("\nWhich disk?")?;
        disk = Some(wizard.choose_device("Disk", &whole)?);
    } else {
        wizard.say("\nWhich partition should xyncOS replace? Everything on it is deleted.")?;
        root = Some(wizard.choose_device("Partition", &roots)?);
        wizard.say(
            "\nWhich EFI system partition has the boot files? It is not formatted, and the\n\
             files of other systems stay.",
        )?;
        esp = Some(wizard.choose_device("EFI system partition", &esps)?);
    }

    wizard.say(
        "\nEncryption keeps your files secret if the computer is lost or stolen. Every start\n\
         then asks for a passphrase. If you forget it, nobody can get the files back.",
    )?;
    let encryption_passphrase = if wizard.yes("Do you want to encrypt xyncOS?")? {
        Some(wizard.new_secret("Passphrase, 8 characters or more:", config::check_passphrase)?)
    } else {
        None
    };

    let hostname =
        wizard.ask_valid("\nName of this computer [xyncos]:", "xyncos", config::check_hostname)?;
    let name = wizard.ask_valid("Your user name:", "", config::check_user_name)?;
    let password = wizard.password(&format!("Password for {name}:"))?;
    wizard.say(
        "\nA superuser can run commands as root with `doas`, for example to install\n\
         software. Otherwise, only root can. Every user can restart the computer.",
    )?;
    let superuser = wizard.yes(&format!("Should {name} be a superuser?"))?;
    let root_password = wizard.password("Password for root, the administrator:")?;

    wizard.say("\nWhich desktop do you want? You can also install one later.")?;
    let desktops = [
        (Desktop::Hyprland, "Hyprland: tiles windows, with animations (recommended)"),
        (Desktop::Niri, "Niri: windows in a row that scrolls sideways"),
        (Desktop::Swayfx, "SwayFX: tiles windows like i3, with blur and shadows"),
        (Desktop::None, "None: only the command line"),
    ];
    let lines: Vec<String> = desktops.iter().map(|(_, text)| (*text).to_owned()).collect();
    let desktop = desktops[wizard.choose("Desktop", &lines)?].0;

    wizard.say(
        "\nzram compresses memory that programs do not use at the moment, so that more fits.",
    )?;
    let zram = wizard.yes("Do you want to use zram? Yes is right for almost everyone.")?;

    wizard.say(&format!(
        "\nSecure Boot lets this computer only start systems that you or the\n\
         manufacturer trust. Some games on Windows need it. It takes one extra step\n\
         at the next start, which is explained at the end. Without it, Secure Boot\n\
         has to be off, and you can still set it up later. At the moment, it is {}.",
        if efi::secure_boot_is_on() { "on" } else { "off" }
    ))?;
    let secure_boot = wizard.yes("Do you want to use Secure Boot?")?;

    let config = Config {
        mode,
        disk,
        esp,
        root,
        // The question below names what is on it.
        overwrite: mode == Mode::DualBoot,
        hostname,
        root_password,
        user: User { name, password, superuser },
        desktop,
        timezone,
        locale,
        keymap,
        zram,
        encryption_passphrase,
        secure_boot,
        secure_boot_code: None,
        kernel_options: String::new(),
        repository: None,
    };
    config.check()?;

    let path = config.disk.as_deref().or(config.root.as_deref()).unwrap_or_default();
    let device = disks.get(path)?;
    wizard.say(&format!("\nEVERYTHING ON THIS WILL BE DELETED:\n  {}", device.describe()))?;
    for child in &device.children {
        wizard.say(&format!("  {}", child.describe()))?;
    }
    let answer = wizard.ask("Type ERASE to install xyncOS there, or anything else to stop:")?;
    Ok((answer == "ERASE").then_some(config))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISKS: &str = include_str!("../tests/disks.json");

    fn answer(answers: &str) -> (Result<Option<Config>>, String) {
        let mut output = Vec::new();
        let disks = Disks::parse(DISKS).unwrap();
        let config = ask(&disks, |_| Ok(()), &mut answers.as_bytes(), &mut output);
        (config, String::from_utf8(output).unwrap())
    }

    #[test]
    fn offers_only_usable_disks() {
        // The answers x and 9 are wrong and asked again.
        let (config, output) = answer(
            "\n\n\nx\n1\n9\n2\nn\n\nroot\nada\npw\nother\npw\npw\ny\nrootpw\nrootpw\n1\ny\ny\nERASE\n",
        );
        let config = config.unwrap().unwrap();
        assert_eq!((config.mode, config.disk.as_deref()), (Mode::EraseDisk, Some("/dev/sda")));
        assert_eq!((config.hostname.as_str(), config.user.name.as_str()), ("xyncos", "ada"));
        assert_eq!(
            (config.user.password.as_str(), config.root_password.as_str()),
            ("pw", "rootpw")
        );
        assert!(config.secure_boot && config.user.superuser);
        assert_eq!(config.desktop, Desktop::Hyprland);
        let region = (config.timezone.as_str(), config.locale.as_str(), config.keymap.as_str());
        assert_eq!(region, ("UTC", "en_US.UTF-8", "us"));
        assert!(config.zram && config.encryption_passphrase.is_none());
        for unusable in ["/dev/sdb", "/dev/sdc", "/dev/sdd", "/dev/sde", "/dev/sr0"] {
            assert!(!output.contains(unusable), "{unusable}");
        }
    }

    #[test]
    fn sets_up_dual_boot() {
        let (config, output) = answer(
            "pl\nC.UTF-8\n../x\nEurope/Warsaw\n2\n1\n1\ny\nshort\nlong words\nlong words\nbox\nada\npw\npw\nn\n\
             pw\npw\n4\nn\nn\nERASE\n",
        );
        let config = config.unwrap().unwrap();
        assert_eq!(config.mode, Mode::DualBoot);
        assert_eq!(config.esp.as_deref(), Some("/dev/nvme0n1p1"));
        assert_eq!(config.root.as_deref(), Some("/dev/nvme0n1p5"));
        assert!(!config.secure_boot && !config.user.superuser);
        assert_eq!(config.desktop, Desktop::None);
        let region = (config.timezone.as_str(), config.locale.as_str(), config.keymap.as_str());
        assert_eq!(region, ("Europe/Warsaw", "C.UTF-8", "pl"));
        assert!(!config.zram && config.encryption_passphrase.as_deref() == Some("long words"));
        assert!(
            !output.contains("/dev/nvme0n1p2")
                && !output.contains("/dev/nvme0n1p3")
                && !output.contains("/dev/nvme0n1p4")
        );
    }

    #[test]
    fn stops_without_confirmation() {
        let answers = "\n\n\n1\n2\nn\n\nada\npw\npw\ny\npw\npw\n2\ny\ny\n";
        assert!(answer(&format!("{answers}erase\n")).0.unwrap().is_none());
        assert!(answer(answers).0.is_err());
    }
}
