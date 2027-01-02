//! Arch and Debian, each in a box of Distrobox with the name of the source. Programs in it run as
//! the user, and can change everything in the home directory.

use std::collections::HashSet;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};

use super::catalog::arch_fields;
use super::user::{User, write_file};
use super::{Found, Source, aur, is_valid_id, launcher};

fn image(source: Source) -> &'static str {
    // Both are made by the distributions, and the box is upgraded after that.
    match source {
        Source::Debian => "docker.io/library/debian:stable",
        _ => "docker.io/library/archlinux:latest",
    }
}

pub fn exists(user: &User, source: Source) -> bool {
    user.output("podman", ["container", "exists", source.key()]).is_ok()
}

/// Make the box if there is none.
fn prepare(user: &User, source: Source) -> Result<()> {
    let mut is_new = false;
    if !exists(user, source) {
        println!(
            "Making a box with {}. This is only needed once, and takes a few minutes.",
            source.label()
        );
        let (name, image) = (source.key(), image(source));
        user.run("distrobox", ["create", "--yes", "--no-entry", "--name", name, "--image", image])?;
        is_new = true;
    }
    // This also finishes a box whose first start was interrupted. Without a connection, its setup
    // leaves out sudo, and says that everything is fine.
    let tool = if source == Source::Arch { "/usr/bin/pacman" } else { "/usr/bin/apt-get" };
    let result = ["/usr/bin/sudo", tool]
        .into_iter()
        .try_for_each(|path| inside(user, source, &["test", "-x", path]));
    if let Err(error) = result {
        let (name, label) = (source.key(), source.label());
        if is_new {
            user.output("podman", ["rm", "--force", name])?;
            return Err(error.context("the new box did not work, so it was deleted. Try again"));
        }
        return Err(error.context(format!(
            "the box {name} does not work, or is not {label}. To delete it, with everything that \
             is installed in it: distrobox rm {name}"
        )));
    }
    if is_new {
        let names: Vec<String> =
            installed(user, source)?.into_iter().map(|found| found.id).collect();
        write_file(&first_packages(user, source), &(names.join("\n") + "\n"))?;
    }
    Ok(())
}

/// The list of what was in a new box, which the user did not ask for.
fn first_packages(user: &User, source: Source) -> PathBuf {
    user.data().join(format!("box-{}", source.key()))
}

/// Whether a package came with the box.
pub fn came_along(user: &User, source: Source) -> HashSet<String> {
    let text = fs::read_to_string(first_packages(user, source)).unwrap_or_default();
    text.lines().map(str::to_owned).collect()
}

fn arguments<'a>(source: Source, command: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["enter", "--no-workdir", "-n", source.key(), "--"];
    args.extend(command);
    args
}

/// Run a command in the box, without a shell in between.
pub fn inside(user: &User, source: Source, command: &[&str]) -> Result<()> {
    user.run("distrobox", arguments(source, command))
}

pub fn output(user: &User, source: Source, command: &[&str]) -> Result<String> {
    // Starting the box prints something too, which is not from the command.
    let state = ["container", "inspect", "--format", "{{.State.Running}}", source.key()];
    if user.output("podman", state)?.trim() != "true" {
        user.output("distrobox", arguments(source, &["true"]))?;
    }
    user.output("distrobox", arguments(source, command))
}

/// Be root in the box, which has no rights outside. sudo would forget the proxy.
pub const SUDO: [&str; 2] = [
    "sudo",
    "--preserve-env=ALL_PROXY,HTTPS_PROXY,HTTP_PROXY,NO_PROXY,all_proxy,https_proxy,http_proxy,no_proxy",
];

fn apt(user: &User, command: &[&str]) -> Result<()> {
    let args = [&SUDO[..], &["env", "DEBIAN_FRONTEND=noninteractive", "apt-get", "-y"], command];
    inside(user, Source::Debian, &args.concat())
}

pub fn pacman(user: &User, command: &[&str]) -> Result<()> {
    inside(user, Source::Arch, &[&SUDO[..], &["pacman", "--noconfirm"], command].concat())
}

pub fn install(user: &User, source: Source, id: &str) -> Result<()> {
    prepare(user, source)?;
    if source == Source::Debian {
        apt(user, &["update"])?;
        // apt takes a name that it does not know as a pattern, which can match hundreds of packages.
        let found = output(user, source, &["apt-cache", "show", "--", id]).unwrap_or_default();
        let line = format!("Package: {id}");
        ensure!(found.lines().any(|found| found == line), "Debian has no package {id}");
        return apt(user, &["install", "--", id]);
    }
    // Arch does not support to install something without upgrading the rest.
    pacman(user, &["-Syu"])?;
    if output(user, source, &["pacman", "-Si", "--", id]).is_ok() {
        return pacman(user, &["-S", "--needed", "--", id]);
    }
    aur::install(user, id)
}

pub fn remove(user: &User, source: Source, id: &str) -> Result<()> {
    if source == Source::Debian {
        return apt(user, &["remove", "--auto-remove", "--", id]);
    }
    pacman(user, &["-Rns", "--", id])
}

pub fn upgrade(user: &User, source: Source) -> Result<()> {
    prepare(user, source)?;
    if source == Source::Debian {
        apt(user, &["update"])?;
        return apt(user, &["full-upgrade"]);
    }
    pacman(user, &["-Syu"])?;
    aur::upgrade(user)
}

/// Read the list of packages without starting the box. Its files belong to other user IDs, so
/// that only works in the user namespace of Podman.
const LIST: &str = r#"
set -eu
directory=$(podman mount "$1")
trap 'podman unmount "$1" > /dev/null' EXIT
if [ "$1" = arch ]; then
  find "$directory/var/lib/pacman/local" -mindepth 2 -maxdepth 2 -name desc -type f \
    -exec sh -c 'for file; do cat "$file"; echo "%END%"; done' sh {} +
else
  cat "$directory/var/lib/dpkg/status"
  echo
  echo "Automatic:"
  cat "$directory/var/lib/apt/extended_states" 2> /dev/null || :
fi
"#;

/// What was installed in the box on purpose, not what only came along. None without a box.
pub fn installed(user: &User, source: Source) -> Result<Vec<Found>> {
    if !exists(user, source) {
        return Ok(Vec::new());
    }
    let text = user.output("podman", ["unshare", "sh", "-c", LIST, "sh", source.key()])?;
    Ok(if source == Source::Arch { parse_arch(&text) } else { parse_debian(&text) })
}

fn parse_arch(text: &str) -> Vec<Found> {
    text.split("%END%\n")
        .filter_map(|text| {
            let fields = arch_fields(text);
            let get = |name| fields.get(name).and_then(|lines| lines.first().copied());
            let id = get("NAME").filter(|id| is_valid_id(Source::Arch, id))?;
            (get("REASON") != Some("1")).then(|| Found::new(id, get("VERSION").unwrap_or_default()))
        })
        .collect()
}

fn parse_debian(text: &str) -> Vec<Found> {
    let (packages, states) = text.split_once("\nAutomatic:\n").unwrap_or((text, ""));
    let get = |text: &str, key: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix(": "))
            .map(|value| value.trim().to_owned())
    };
    let automatic: HashSet<String> = states
        .split("\n\n")
        .filter(|text| get(text, "Auto-Installed").as_deref() == Some("1"))
        .filter_map(|text| get(text, "Package"))
        .collect();
    packages
        .split("\n\n")
        .filter(|text| get(text, "Status").is_some_and(|status| status.ends_with(" installed")))
        .filter_map(|text| Some((get(text, "Package")?, get(text, "Version")?)))
        .filter(|(id, _)| is_valid_id(Source::Debian, id) && !automatic.contains(id))
        .map(|(id, version)| Found::new(&id, &version))
        .collect()
}

/// The files of a package: its commands, and its entries for the launcher.
pub fn files(user: &User, source: Source, id: &str) -> Result<(Vec<String>, Vec<String>)> {
    let list = match source {
        Source::Debian => output(user, source, &["dpkg", "-L", "--", id])?,
        _ => output(user, source, &["pacman", "-Qlq", "--", id])?,
    };
    Ok(sort_files(&list))
}

fn sort_files(list: &str) -> (Vec<String>, Vec<String>) {
    let (mut commands, mut entries) = (Vec::new(), Vec::new());
    for path in list.lines() {
        let Some((directory, name)) = path.rsplit_once('/') else { continue };
        if !super::shims::is_valid_command(name) {
            continue;
        }
        match directory {
            "/usr/bin" | "/bin" | "/usr/games" | "/usr/local/bin" => commands.push(path.to_owned()),
            "/usr/share/applications" if name.ends_with(".desktop") => {
                entries.push(path.to_owned())
            }
            _ => {}
        }
    }
    (commands, entries)
}

/// The package that a command in the box is from.
pub fn owner(user: &User, source: Source, command: &str) -> Option<String> {
    let path = format!("/usr/bin/{command}");
    let list = match source {
        Source::Debian => output(user, source, &["dpkg", "-S", "--", &path]),
        _ => output(user, source, &["pacman", "-Qoq", "--", &path]),
    };
    let list = list.ok()?;
    let id = list.lines().next()?.split(':').next()?.trim();
    is_valid_id(source, id).then(|| id.to_owned())
}

/// Show a program of the box in the launcher, or stop that.
pub fn export(user: &User, source: Source, entry: &str, delete: bool) -> Result<()> {
    let mut command = vec!["distrobox-export", "--app", entry, "--export-label", "none"];
    if delete {
        command.push("--delete");
    }
    output(user, source, &command)?;
    let name = entry.rsplit('/').next().unwrap_or_default();
    if !delete {
        launcher::adopt(user, source, &format!("{}-{name}", source.key()))?;
    }
    Ok(())
}

/// Become the program, so that it gets the terminal, the signals and the directory of the user.
pub fn start(user: &User, source: Source, command: &str, args: &[String]) -> Result<()> {
    ensure!(exists(user, source), "there is no box with {}", source.label());
    Err(user
        .command("distrobox")
        .args(["enter", "-n", source.key(), "--", command])
        .args(args)
        .exec())
    .context("cannot run distrobox")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_what_was_installed_on_purpose() {
        let text = "%NAME%\ngit\n\n%VERSION%\n2.9-1\n\n%REASON%\n0\n\n%END%\n\
                    %NAME%\nperl\n\n%VERSION%\n5-1\n\n%REASON%\n1\n\n%END%\n\
                    %NAME%\nbase\n\n%VERSION%\n3-2\n\n%END%\n";
        assert_eq!(parse_arch(text), [Found::new("git", "2.9-1"), Found::new("base", "3-2")]);

        let text = "Package: git\nStatus: install ok installed\nVersion: 1:2.47\n\n\
                    Package: gone\nStatus: deinstall ok config-files\nVersion: 1\n\n\
                    Package: libc6\nStatus: install ok installed\nVersion: 2.41\n\n\nAutomatic:\n\
                    Package: libc6\nArchitecture: amd64\nAuto-Installed: 1\n\n\
                    Package: git\nArchitecture: amd64\nAuto-Installed: 0\n\n";
        assert_eq!(parse_debian(text), [Found::new("git", "1:2.47")]);
        assert_eq!(parse_debian("\nAutomatic:\n"), []);
    }

    #[test]
    fn finds_commands_and_entries() {
        let list = "/usr/\n/usr/bin/\n/usr/bin/git\n/usr/bin/a b\n/usr/lib/git-core/git\n\
                    /usr/share/applications/git-gui.desktop\n/usr/share/applications/x y.desktop\n";
        let (commands, entries) = sort_files(list);
        assert_eq!(commands, ["/usr/bin/git"]);
        assert_eq!(entries, ["/usr/share/applications/git-gui.desktop"]);
    }
}
