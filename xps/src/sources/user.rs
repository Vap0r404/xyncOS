//! The user who gets programs from other sources. None of their tools ever runs as root.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};
use rustix::process::{Gid, Uid};
use rustix::thread;

use crate::root::is_superuser;

/// What root passes on to the user: how to reach the network, and how to show things.
const KEPT_VARIABLES: [&str; 13] = [
    "ALL_PROXY",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "all_proxy",
    "https_proxy",
    "http_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "COLORTERM",
    "LANG",
    "LC_ALL",
    "TERM",
];

/// A line of /etc/passwd.
#[derive(Debug, PartialEq)]
struct Account {
    name: String,
    uid: u32,
    gid: u32,
    home: PathBuf,
}

fn find_account(accounts: &str, matches: impl Fn(&str, u32) -> bool) -> Option<Account> {
    accounts.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        let [name, _, uid, gid, _, home, _] = fields[..] else { return None };
        let (uid, gid) = (uid.parse().ok()?, gid.parse().ok()?);
        let account = Account { name: name.to_owned(), uid, gid, home: PathBuf::from(home) };
        (matches(name, uid) && account.home.is_absolute()).then_some(account)
    })
}

/// All groups of a user.
fn groups_of(groups: &str, account: &Account) -> Vec<Gid> {
    let mut result = vec![Gid::from_raw(account.gid)];
    for line in groups.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        let [_, _, gid, members] = fields[..] else { continue };
        if let Ok(gid) = gid.parse()
            && gid != account.gid
            && members.split(',').any(|member| member == account.name)
        {
            result.push(Gid::from_raw(gid));
        }
    }
    result
}

fn accounts() -> Result<String> {
    let accounts = fs::read("/etc/passwd").context("cannot read /etc/passwd")?;
    Ok(String::from_utf8_lossy(&accounts).into_owned())
}

/// The user that this program runs as, who is not root.
pub struct User {
    pub home: PathBuf,
    /// Where the tools are: always the ones of the system, also if the user prefers others.
    pub bin: PathBuf,
    pub nix: PathBuf,
}

impl User {
    pub fn current() -> Result<Self> {
        ensure!(!is_superuser(), "programs from other sources belong to a user, not to root");
        let uid = rustix::process::getuid().as_raw();
        let home = match std::env::var_os("HOME").map(PathBuf::from) {
            Some(home) if home.is_absolute() => home,
            _ => find_account(&accounts()?, |_, id| id == uid).context("you have no home")?.home,
        };
        Ok(Self { home, bin: "/usr/bin".into(), nix: "/nix".into() })
    }

    pub fn has(&self, tool: &str) -> bool {
        self.bin.join(tool).exists()
    }

    /// A tool of the system, which finds only other tools of the system.
    pub fn command(&self, tool: &str) -> Command {
        let mut command = Command::new(self.bin.join(tool));
        command.env("PATH", format!("{}:/usr/bin", self.bin.display())).env("HOME", &self.home);
        command
    }

    /// Run a tool that shows what it does.
    pub fn run<S: AsRef<OsStr>>(
        &self,
        tool: &str,
        args: impl IntoIterator<Item = S>,
    ) -> Result<()> {
        let status = self
            .command(tool)
            .args(args)
            .stdin(Stdio::null())
            .status()
            .with_context(|| format!("cannot run {tool}"))?;
        ensure!(status.success(), "{tool} failed: {status}");
        Ok(())
    }

    /// Run a tool and return what it prints.
    pub fn output<S: AsRef<OsStr>>(
        &self,
        tool: &str,
        args: impl IntoIterator<Item = S>,
    ) -> Result<String> {
        let output = self
            .command(tool)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("cannot run {tool}"))?;
        if !output.status.success() {
            let message = String::from_utf8_lossy(&output.stderr);
            bail!("{tool} failed: {}\n{}", output.status, printable(message.trim()));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    pub fn data(&self) -> PathBuf {
        self.home.join(".local/share/xps")
    }

    pub fn cache(&self) -> PathBuf {
        self.home.join(".cache/xps")
    }
}

/// If a user called root with doas, who that was.
pub struct Invoker(Account);

impl Invoker {
    /// None without doas, and if root itself used it.
    pub fn find() -> Result<Option<Self>> {
        let Some(name) =
            ["DOAS_USER", "SUDO_USER"].iter().find_map(|name| std::env::var(name).ok())
        else {
            return Ok(None);
        };
        let account = find_account(&accounts()?, |account, _| account == name)
            .with_context(|| format!("there is no user {name:?}"))?;
        Ok((account.uid != 0 && account.gid != 0).then_some(Self(account)))
    }

    /// Start this program again as the user, with nothing of root's environment.
    pub fn run(&self, args: &[&str]) -> Result<()> {
        let account = &self.0;
        let groups = fs::read("/etc/group").context("cannot read /etc/group")?;
        let groups = groups_of(&String::from_utf8_lossy(&groups), account);
        let (uid, gid) = (Uid::from_raw(account.uid), Gid::from_raw(account.gid));
        let mut command = Command::new(program()?);
        command
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin")
            .env("HOME", &account.home)
            .env("USER", &account.name)
            .env("LOGNAME", &account.name)
            .env("SHELL", "/bin/sh")
            .current_dir("/");
        for name in KEPT_VARIABLES {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        // Everybody can make directories there, so this has to be the one of the user.
        let runtime = format!("/run/user/{}", account.uid);
        if fs::symlink_metadata(&runtime).is_ok_and(|metadata| {
            metadata.is_dir() && metadata.uid() == account.uid && metadata.mode() & 0o077 == 0
        }) {
            command.env("XDG_RUNTIME_DIR", runtime);
        }
        // SAFETY: after the fork, this only makes system calls. The order matters: without the
        // user ID of root, the others cannot be changed anymore.
        unsafe {
            command.pre_exec(move || {
                thread::set_thread_groups(&groups)?;
                thread::set_thread_res_gid(gid, gid, gid)?;
                thread::set_thread_res_uid(uid, uid, uid)?;
                Ok(())
            });
        }
        let status = command.status().context("cannot start xps again")?;
        ensure!(status.success(), "the part for the user {} did not work", account.name);
        Ok(())
    }
}

/// The path of this program. If xps has just upgraded itself, that is the new version.
fn program() -> Result<PathBuf> {
    let path = std::env::current_exe().context("cannot find xps")?;
    Ok(match path.to_str().and_then(|path| path.strip_suffix(" (deleted)")) {
        Some(new) if !path.exists() => new.into(),
        _ => path,
    })
}

/// Start this program again as root, with the same arguments. doas asks for the password.
pub fn become_root() -> Result<()> {
    let status = Command::new("/usr/bin/doas")
        .arg(program()?)
        .args(std::env::args_os().skip(1))
        .status()
        .context("this needs root, and doas cannot run")?;
    if !status.success() {
        // What went wrong is on the screen already.
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

/// Text from the internet, without characters that could change what else is on the screen or
/// hide a part of the text.
pub fn printable(text: &str) -> String {
    text.chars().fold(String::with_capacity(text.len()), |mut result, c| {
        let hidden = matches!(
            c,
            '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}'
                | '\u{e0000}'..='\u{e0fff}'
        );
        if hidden || (c.is_control() && c != '\n' && c != '\t') {
            result.extend(c.escape_unicode());
        } else {
            result.push(c);
        }
        result
    })
}

/// Ask a question, and return the line that the user types. At the end of the input, it is empty.
pub fn ask(question: &str) -> Result<String> {
    print!("{question} ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if !io::stdin().is_terminal() {
        println!();
    }
    Ok(answer.trim().to_owned())
}

/// Only a clear yes counts.
pub fn is_yes(answer: &str) -> bool {
    matches!(answer.to_lowercase().as_str(), "y" | "yes")
}

/// Write a file of the user, and the directories above it.
pub fn write_file(path: &Path, text: &str) -> Result<()> {
    let directory = path.parent().context("no directory")?;
    fs::create_dir_all(directory)
        .with_context(|| format!("cannot create {}", directory.display()))?;
    crate::root::write_atomic(path, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_accounts() {
        let accounts = "root:x:0:0::/root:/bin/sh\nbroken\nada:x:1000:100:Ada:/home/ada:/bin/zsh\n\
                        odd:x:1001:100::home:/bin/sh\n";
        let ada = find_account(accounts, |name, _| name == "ada").unwrap();
        assert_eq!((ada.uid, ada.gid, ada.home), (1000, 100, PathBuf::from("/home/ada")));
        assert_eq!(find_account(accounts, |_, uid| uid == 0).unwrap().name, "root");
        assert_eq!(find_account(accounts, |name, _| name == "odd"), None);
        assert_eq!(find_account(accounts, |name, _| name == "nobody"), None);

        let groups = "wheel:x:10:root,ada\nada:x:100:\naudio:x:63:adam\nbroken\nseat:x:64:ada\n";
        let groups: Vec<u32> =
            groups_of(groups, &find_account(accounts, |_, id| id == 1000).unwrap())
                .into_iter()
                .map(Gid::as_raw)
                .collect();
        assert_eq!(groups, [100, 10, 64]);
    }

    #[test]
    fn nothing_is_hidden_on_the_screen() {
        assert_eq!(printable("a\tb\nżółw 🐢"), "a\tb\nżółw 🐢");
        assert_eq!(printable("x\u{1b}[2Ky\r"), "x\\u{1b}[2Ky\\u{d}");
        assert_eq!(printable("\u{202e}\u{200b}\u{9b}"), "\\u{202e}\\u{200b}\\u{9b}");
    }

    #[test]
    fn only_yes_is_yes() {
        assert!(is_yes("y") && is_yes("Yes") && is_yes("YES"));
        assert!(!is_yes("") && !is_yes("n") && !is_yes("yeah") && !is_yes("1"));
    }
}
