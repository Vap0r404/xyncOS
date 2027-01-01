//! Packages from the AUR, where anybody can upload recipes. Nothing is built before the user has
//! seen the recipe and said yes.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use super::catalog::{Item, List};
use super::user::{User, ask, is_yes, printable};
use super::{Source, boxes, is_valid_id};

const WARNING: &str = "\
SECURITY WARNING: {} is not from Arch itself, but from the AUR.
Anybody can upload recipes there, and nobody checks them. The recipe and the program run as you,
so they can read, change and delete everything in your home directory.
Read the recipe below. Only go on if you understand it, or trust who made it.";
const MAX_FILE: u64 = 1 << 20;

/// A recipe that the user has approved.
struct Recipe {
    base: String,
    directory: PathBuf,
}

fn in_box(user: &User, command: &[&str]) -> Result<String> {
    boxes::output(user, Source::Arch, command)
}

fn load(user: &User) -> Result<HashMap<String, Item>> {
    let list = List::Aur.load(user)?.context("there is no list of the AUR yet, run `xps sync`")?;
    Ok(list.into_iter().map(|item| (item.id.clone(), item)).collect())
}

pub fn install(user: &User, id: &str) -> Result<()> {
    let list = load(user)?;
    ensure!(list.contains_key(id), "neither Arch nor the AUR has a package {id}");
    build(user, &list, id, &mut |question| ask(question))
}

/// Ask for everything first, and then build it, what others need before them.
fn build(
    user: &User,
    list: &HashMap<String, Item>,
    id: &str,
    ask: &mut dyn FnMut(&str) -> Result<String>,
) -> Result<()> {
    // Also needed to download recipes.
    let tools = ["sudo", "pacman", "-S", "--needed", "--noconfirm", "--", "base-devel", "git"];
    boxes::inside(user, Source::Arch, &tools)?;
    let (mut seen, mut recipes) = (BTreeSet::new(), Vec::new());
    visit(user, list, id, &mut seen, &mut recipes, ask)?;
    let count = recipes.len();
    for (n, recipe) in recipes.into_iter().enumerate() {
        println!("Building {}", recipe.base);
        let directory = recipe.directory.to_str().context("the path is not UTF-8")?;
        let script = "cd -- \"$1\" && shift && exec makepkg \"$@\"";
        let mut command = vec!["sh", "-c", script, "sh", directory, "-sif", "--noconfirm"];
        if n + 1 < count {
            command.push("--asdeps");
        }
        boxes::inside(user, Source::Arch, &command)
            .with_context(|| format!("cannot build {} from the AUR", recipe.base))?;
    }
    Ok(())
}

fn visit(
    user: &User,
    list: &HashMap<String, Item>,
    id: &str,
    seen: &mut BTreeSet<String>,
    recipes: &mut Vec<Recipe>,
    ask: &mut dyn FnMut(&str) -> Result<String>,
) -> Result<()> {
    let base = &list.get(id).with_context(|| format!("the AUR has no package {id}"))?.extra;
    ensure!(is_valid_id(Source::Arch, base), "invalid name in the list of the AUR: {base:?}");
    // Marking before descending also ends loops.
    if !seen.insert(base.clone()) {
        return Ok(());
    }
    let directory = user.cache().join("aur").join(base);
    if directory.symlink_metadata().is_ok() {
        fs::remove_dir_all(&directory)?;
    }
    fs::create_dir_all(directory.parent().context("no directory")?)?;
    let path = directory.to_str().context("the path is not UTF-8")?;
    let url = format!("https://aur.archlinux.org/{base}.git");
    in_box(user, &["git", "clone", "--quiet", "--depth", "1", "--", &url, path])?;
    approve(base, &directory, ask)?;

    let info = fs::read_to_string(directory.join(".SRCINFO"))
        .with_context(|| format!("the recipe of {base} is not complete"))?;
    for dependency in missing(user, &dependencies(&info, id))? {
        // Arch itself has it, maybe under another name.
        if in_box(user, &["pacman", "-Sp", "--print-format", "%n", "--", &dependency]).is_ok() {
            continue;
        }
        visit(user, list, &dependency, seen, recipes, ask)
            .with_context(|| format!("{base} needs {dependency}"))?;
    }
    recipes.push(Recipe { base: base.clone(), directory });
    Ok(())
}

/// Show all of a recipe, and go on only after a clear yes.
fn approve(
    base: &str,
    directory: &Path,
    ask: &mut dyn FnMut(&str) -> Result<String>,
) -> Result<()> {
    println!("\n{}\n", WARNING.replace("{}", base));
    println!("{}", show(directory)?);
    let answer = ask(&format!("Build and install {base} from the AUR? [y/N]"))?;
    ensure!(is_yes(&answer), "{base} was not built");
    Ok(())
}

/// The recipe and everything that comes with it.
fn show(directory: &Path) -> Result<String> {
    let mut files: Vec<PathBuf> =
        fs::read_dir(directory)?.map(|entry| Ok(entry?.path())).collect::<Result<Vec<_>>>()?;
    // The recipe comes first.
    files.sort_by_key(|path| (!path.ends_with("PKGBUILD"), path.clone()));
    ensure!(files.first().is_some_and(|path| path.ends_with("PKGBUILD")), "there is no PKGBUILD");
    let mut result = String::new();
    for path in files {
        let name = printable(&path.file_name().unwrap_or_default().to_string_lossy());
        if name == ".git" || name == ".SRCINFO" {
            continue;
        }
        let metadata = path.symlink_metadata()?;
        let is_recipe = name == "PKGBUILD";
        ensure!(!is_recipe || metadata.is_file(), "PKGBUILD is not a file");
        ensure!(!is_recipe || metadata.len() <= MAX_FILE, "PKGBUILD is too large to read");
        result += &format!("----- {name} -----\n");
        if !metadata.is_file() || metadata.len() > MAX_FILE {
            result += "(not shown: a directory, a link or a large file)\n";
            continue;
        }
        match String::from_utf8(fs::read(&path)?) {
            Ok(text) => result += printable(&text).trim_end(),
            Err(_) if is_recipe => bail!("PKGBUILD is not text"),
            Err(_) => result += "(not shown: not text)",
        }
        result.push('\n');
    }
    Ok(result + "----- end -----\n")
}

/// What a package needs, also to build it. Other packages of the same recipe are left out.
fn dependencies(info: &str, id: &str) -> Vec<String> {
    let (mut is_ours, mut result) = (true, Vec::new());
    for line in info.lines() {
        let Some((key, value)) = line.split_once('=') else { continue };
        let (key, value) = (key.trim(), value.trim());
        match key {
            "pkgname" => is_ours = value == id,
            "depends"
            | "makedepends"
            | "checkdepends"
            | "depends_x86_64"
            | "makedepends_x86_64"
            | "checkdepends_x86_64"
                if is_ours =>
            {
                let name = value.split(['<', '>', '=']).next().unwrap_or_default();
                // Also names of libraries, such as libfoo.so.
                if is_valid_id(Source::Arch, name) && !result.iter().any(|other| other == name) {
                    result.push(name.to_owned());
                }
            }
            _ => {}
        }
    }
    result
}

/// Which of them are not installed in the box.
fn missing(user: &User, names: &[String]) -> Result<Vec<String>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    // pacman says with 127 that something is missing, which is not an error here.
    let script = "pacman -T -- \"$@\" || [ $? = 127 ]";
    let mut command = vec!["sh", "-c", script, "sh"];
    command.extend(names.iter().map(String::as_str));
    Ok(in_box(user, &command)?.lines().map(str::to_owned).collect())
}

/// Offer new versions of what is installed from the AUR, each with its recipe.
pub fn upgrade(user: &User) -> Result<()> {
    let installed = in_box(user, &["sh", "-c", "pacman -Qm || :"])?;
    if installed.trim().is_empty() {
        return Ok(());
    }
    let list = load(user)?;
    let mut failed = Vec::new();
    for line in installed.lines() {
        let Some((id, old)) = line.split_once(' ') else { continue };
        let Some(item) = list.get(id) else { continue };
        if in_box(user, &["vercmp", &item.version, old])?.trim() != "1" {
            continue;
        }
        println!("{id} {old} can be upgraded to {}", item.version);
        if let Err(error) = build(user, &list, id, &mut |question| ask(question)) {
            eprintln!("warning: {id} was not upgraded: {error:#}");
            failed.push(id);
        }
    }
    ensure!(failed.is_empty(), "not upgraded from the AUR: {}", failed.join(", "));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipe(text: &str) -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("PKGBUILD"), text).unwrap();
        directory
    }

    #[test]
    fn only_a_clear_yes_approves_a_recipe() {
        let directory = recipe("pkgname=x\n");
        for (answer, ok) in [("y", true), ("YES", true), ("", false), ("n", false), ("x", false)] {
            let mut question = String::new();
            let result = approve("x", directory.path(), &mut |text| {
                question = text.to_owned();
                Ok(answer.to_owned())
            });
            assert_eq!(result.is_ok(), ok, "{answer:?}");
            assert_eq!(question, "Build and install x from the AUR? [y/N]");
        }
    }

    #[test]
    fn shows_everything_in_a_recipe() {
        let directory = recipe("good\n\u{1b}[1A\u{1b}[2Kevil\r\n");
        fs::write(directory.path().join("a.install"), "post_install() { :; }\n").unwrap();
        fs::write(directory.path().join("b.png"), [0xff, 0]).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", directory.path().join("c")).unwrap();
        let text = show(directory.path()).unwrap();
        assert!(text.starts_with("----- PKGBUILD -----\ngood\n\\u{1b}[1A\\u{1b}[2Kevil\\u{d}\n"));
        assert!(text.contains("----- a.install -----\npost_install() { :; }\n"));
        assert!(text.contains("----- b.png -----\n(not shown"));
        assert!(text.contains("----- c -----\n(not shown"));
        assert!(!text.contains("root:"));

        let other = tempfile::tempdir().unwrap();
        assert!(show(other.path()).is_err());
        std::os::unix::fs::symlink("/etc/passwd", other.path().join("PKGBUILD")).unwrap();
        assert!(show(other.path()).is_err());
    }

    #[test]
    fn reads_dependencies() {
        let info = "pkgbase = x\n\tmakedepends = go>=1.2\n\tdepends = glibc\n\tdepends = -Rns\n\
                    \tdepends_i686 = no\n\npkgname = x\n\tdepends = git\n\tdepends = glibc\n\n\
                    pkgname = x-doc\n\tdepends = doc\n";
        assert_eq!(dependencies(info, "x"), ["go", "glibc", "git"]);
    }
}
