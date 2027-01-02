//! Small scripts in ~/.local/bin, which is the first directory in the PATH of users. They start a
//! program from another source under its usual name. Scripts of the system do not see them.

use std::fs::{self, Permissions};
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};

use super::user::{User, write_file};
use super::{Source, is_valid_id};

const MARK: &str = "# xps: ";

#[derive(Clone, Debug, PartialEq)]
pub struct Shim {
    pub source: Source,
    pub id: String,
    /// The path of the program in a box.
    pub target: String,
    /// Whether the user asked for it. Others make place for a program of our own.
    pub chosen: bool,
}

/// Names that can be a file and a word in a script.
pub fn is_valid_command(name: &str) -> bool {
    name.len() < 200
        && name.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '[')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "._+-@[".contains(c))
}

fn directory(user: &User) -> PathBuf {
    user.home.join(".local/bin")
}

/// The script for a command, or None if there is none or if xps did not make it.
pub fn read(user: &User, name: &str) -> Option<Shim> {
    parse(&fs::read_to_string(directory(user).join(name)).ok()?)
}

pub fn read_all(user: &User) -> Vec<(String, Shim)> {
    let Ok(entries) = fs::read_dir(directory(user)) else { return Vec::new() };
    let mut shims: Vec<_> = entries
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            let shim = read(user, &name)?;
            Some((name, shim))
        })
        .collect();
    shims.sort_by(|a, b| a.0.cmp(&b.0));
    shims
}

fn parse(text: &str) -> Option<Shim> {
    let line = text.lines().take(4).find_map(|line| line.strip_prefix(MARK))?;
    let [source, id, target, chosen] = line.split(' ').collect::<Vec<_>>()[..] else { return None };
    let source = Source::parse(source)?;
    let chosen = chosen == "chosen";
    is_valid_id(source, id).then(|| Shim { source, id: id.into(), target: target.into(), chosen })
}

impl Shim {
    fn script(&self, name: &str) -> String {
        let Self { source, id, target, .. } = self;
        let kind = if self.chosen { "chosen" } else { "automatic" };
        let start = match source {
            Source::Arch | Source::Debian => format!(
                "PATH=/usr/bin exec /usr/bin/distrobox enter -n {} -- '{target}' \"$@\"",
                source.key()
            ),
            Source::Flathub => format!("exec /usr/bin/flatpak run --user '{id}' \"$@\""),
            Source::Nix => format!("exec \"$HOME/.nix-profile/bin/{name}\" \"$@\""),
            Source::Xyncos => unreachable!("programs of our own need no script"),
        };
        // Where the program is in a box.
        let inside = match source {
            Source::Arch | Source::Debian => target.clone(),
            _ => format!("/usr/bin/{name}"),
        };
        format!(
            "#!/bin/sh\n# Made by xps. To start another one: xps default {name} SOURCE\n\
             {MARK}{} {id} {target} {kind}\n\
             # doas keeps the PATH, but root only gets programs of xyncOS.\n\
             [ \"$(/usr/bin/id -u)\" != 0 ] || exec '/usr/bin/{name}' \"$@\"\n\
             # Boxes have the same home directory, and so this script too.\n\
             if [ -n \"${{CONTAINER_ID:-}}\" ]; then\n  \
             exec '{inside}' \"$@\"\n\
             fi\n{start}\n",
            source.key()
        )
    }

    /// Make the script, or replace another one that xps made.
    pub fn write(&self, user: &User, name: &str) -> Result<()> {
        ensure!(is_valid_command(name), "invalid name of a command: {name:?}");
        ensure!(
            self.target.strip_prefix('/').unwrap_or(&self.target).split('/').all(is_valid_command),
            "invalid path of a command: {:?}",
            self.target
        );
        let path = directory(user).join(name);
        ensure!(
            path.symlink_metadata().is_err() || read(user, name).is_some(),
            "{} is not from xps, so it was not replaced",
            path.display()
        );
        write_file(&path, &self.script(name))?;
        fs::set_permissions(&path, Permissions::from_mode(0o755))
            .with_context(|| format!("cannot change {}", path.display()))
    }
}

/// Delete the script for a command, if xps made it.
pub fn delete(user: &User, name: &str) -> Result<()> {
    if read(user, name).is_none() {
        return Ok(());
    }
    match fs::remove_file(directory(user).join(name)) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// Which source starts if the user types a command.
pub fn default_source(user: &User, name: &str) -> Option<Source> {
    if let Some(shim) = read(user, name) {
        return Some(shim.source);
    }
    if directory(user).join(name).exists() {
        return None;
    }
    if user.has(name) {
        return Some(Source::Xyncos);
    }
    user.home.join(".nix-profile/bin").join(name).exists().then_some(Source::Nix)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn user(home: &tempfile::TempDir) -> User {
        let bin = home.path().join("usr");
        fs::create_dir_all(&bin).unwrap();
        User { home: home.path().into(), bin, nix: "/nix".into() }
    }

    fn shim(source: Source, id: &str, target: &str) -> Shim {
        Shim { source, id: id.into(), target: target.into(), chosen: true }
    }

    #[test]
    fn makes_scripts_only_over_its_own() {
        let home = tempfile::tempdir().unwrap();
        let user = user(&home);
        for source in [Source::Arch, Source::Debian, Source::Flathub, Source::Nix] {
            let shim = shim(source, "git", "/usr/bin/git");
            shim.write(&user, "git").unwrap();
            assert_eq!(read(&user, "git").unwrap(), shim);
            let path = home.path().join(".local/bin/git");
            assert!(Command::new("sh").arg("-n").arg(&path).status().unwrap().success());
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o755);
        }
        assert_eq!(read_all(&user).len(), 1);

        fs::write(home.path().join(".local/bin/mine"), "#!/bin/sh\necho mine\n").unwrap();
        assert!(shim(Source::Nix, "mine", "mine").write(&user, "mine").is_err());
        delete(&user, "mine").unwrap();
        assert!(home.path().join(".local/bin/mine").exists());
        delete(&user, "git").unwrap();
        assert!(read_all(&user).is_empty());

        for name in ["../x", "a b", "a'b", "-x", ".x", "", "a\nb", "$(x)"] {
            assert!(shim(Source::Arch, "x", "/usr/bin/x").write(&user, name).is_err(), "{name}");
            let target = format!("/usr/bin/{name}");
            assert!(shim(Source::Arch, "x", &target).write(&user, "x").is_err(), "{name}");
        }
    }

    #[test]
    fn a_script_starts_the_one_of_the_box_inside_it() {
        let home = tempfile::tempdir().unwrap();
        let user = user(&home);
        shim(Source::Arch, "coreutils", "/usr/bin/echo").write(&user, "say").unwrap();
        let output = Command::new(home.path().join(".local/bin/say"))
            .args(["a  b", "$HOME"])
            .env("CONTAINER_ID", "arch")
            .output()
            .unwrap();
        assert_eq!(output.stdout, b"a  b $HOME\n");
    }

    #[test]
    fn ours_start_unless_the_user_chose_another() {
        let home = tempfile::tempdir().unwrap();
        let user = user(&home);
        assert_eq!(default_source(&user, "git"), None);
        let nix = home.path().join(".nix-profile/bin");
        fs::create_dir_all(&nix).unwrap();
        fs::write(nix.join("git"), "").unwrap();
        assert_eq!(default_source(&user, "git"), Some(Source::Nix));
        fs::write(user.bin.join("git"), "").unwrap();
        assert_eq!(default_source(&user, "git"), Some(Source::Xyncos));
        shim(Source::Debian, "git", "/usr/bin/git").write(&user, "git").unwrap();
        assert_eq!(default_source(&user, "git"), Some(Source::Debian));
    }
}
