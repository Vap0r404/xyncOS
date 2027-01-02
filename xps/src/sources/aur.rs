//! Packages from the AUR, where anybody can upload recipes. Nothing is built before the user has
//! seen the recipe and said yes.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use super::catalog::{Item, List};
use super::user::{User, ask, is_yes, printable};
use super::{Ask, Source, boxes, is_valid_id};

const WARNING: &str = "\
SECURITY WARNING: {} is not from Arch itself, but from the AUR.
Anybody can upload recipes there, and nobody checks them. The recipe and the program run as you,
so they can read, change and delete everything in your home directory.
Read the recipe below. Only go on if you understand it, or trust who made it.";
const MAX_FILE: u64 = 1 << 20;
/// Leave the packages next to the recipe, whatever the settings of the user say.
const ENVIRONMENT: &str = "PKGDEST=";

/// A recipe that the user has approved.
struct Recipe {
    base: String,
    directory: PathBuf,
    /// What to install of it, because a recipe can make more than one package.
    wanted: Vec<String>,
}

impl Recipe {
    fn info(&self) -> Result<String> {
        fs::read_to_string(self.directory.join(".SRCINFO"))
            .with_context(|| format!("the recipe of {} is not complete", self.base))
    }

    fn want(&mut self, id: &str) {
        if !self.wanted.iter().any(|other| other == id) {
            self.wanted.push(id.to_owned());
        }
    }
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
    let is_built = build(user, &list, &[id], &mut |question| ask(question))?;
    ensure!(is_built, "{id} was not installed");
    Ok(())
}

/// Ask for everything first, and then build it, what others need before them. Returns whether the
/// user agreed.
pub fn build(
    user: &User,
    list: &HashMap<String, Item>,
    ids: &[&str],
    ask: &mut Ask,
) -> Result<bool> {
    // Also needed to download recipes.
    boxes::pacman(user, &["-S", "--needed", "--", "base-devel", "git"])?;
    let mut plan = Plan::default();
    if !visit(user, list, ids, &mut plan, ask)? {
        return Ok(false);
    }
    for recipe in &plan.recipes {
        make(user, recipe, ids)
            .with_context(|| format!("cannot build {} from the AUR", recipe.base))?;
    }
    Ok(true)
}

/// Full fingerprints only, because anybody can make another key with the same short one.
fn signing_keys(info: &str) -> Vec<String> {
    info.lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(key, _)| key.trim() == "validpgpkeys")
        .map(|(_, value)| value.trim().to_uppercase())
        .filter(|key| matches!(key.len(), 40 | 64) && key.chars().all(|c| c.is_ascii_hexdigit()))
        .collect()
}

/// makepkg refuses signed sources without the key, which it does not get itself. The recipe that
/// the user has approved names it, and makepkg accepts no other one.
fn get_key(user: &User, directory: &Path, key: &str) {
    let gpg = |args: &[&str]| in_box(user, &[&["gpg", "--batch", "--quiet"], args].concat());
    let is_there = || gpg(&["--list-keys", "--", key]).is_ok();
    if is_there() {
        return;
    }
    println!("Getting the key {key}, with which the sources are signed");
    let file = directory.join("keys/pgp").join(format!("{key}.asc"));
    if let Some(path) = file.to_str()
        && file.symlink_metadata().is_ok_and(|metadata| metadata.is_file())
    {
        let _ = gpg(&["--import", "--", path]);
    }
    if !is_there() {
        let _ = gpg(&["--recv-keys", "--", key]);
    }
    if !is_there() {
        eprintln!("warning: cannot get that key, so the build may refuse the sources");
    }
}

/// Build a recipe and install what is wanted of it. What the user did not ask for is marked as a
/// dependency.
fn make(user: &User, recipe: &Recipe, asked: &[&str]) -> Result<()> {
    println!("Building {}", recipe.base);
    for key in signing_keys(&recipe.info()?) {
        get_key(user, &recipe.directory, &key);
    }
    let directory = recipe.directory.to_str().context("the path is not UTF-8")?;
    let makepkg = |args: &[&'static str]| {
        let script = "cd -- \"$1\" && shift && exec makepkg \"$@\"";
        let command = ["env", ENVIRONMENT, "sh", "-c", script, "sh"].map(str::to_owned);
        command
            .into_iter()
            .chain([directory.to_owned()])
            .chain(args.iter().map(|a| (*a).to_owned()))
            .collect::<Vec<_>>()
    };
    let command = makepkg(&["--syncdeps", "--force", "--noconfirm"]);
    boxes::inside(user, Source::Arch, &command.iter().map(String::as_str).collect::<Vec<_>>())?;
    // Only now, because the version can change during the build.
    let command = makepkg(&["--packagelist"]);
    let files = in_box(user, &command.iter().map(String::as_str).collect::<Vec<_>>())?;
    let files: Vec<&str> = files
        .lines()
        .filter(|path| {
            package_name(path).is_some_and(|name| recipe.wanted.iter().any(|other| other == name))
        })
        .collect();
    ensure!(
        files.len() == recipe.wanted.len(),
        "the recipe did not make {}",
        recipe.wanted.join(", ")
    );
    boxes::pacman(user, &[&["-U", "--"], &files[..]].concat())?;
    let automatic: Vec<&str> =
        recipe.wanted.iter().map(String::as_str).filter(|id| !asked.contains(id)).collect();
    if !automatic.is_empty() {
        boxes::pacman(user, &[&["-D", "--asdeps", "--"], &automatic[..]].concat())?;
    }
    // The sources can be large. The list of packages in the box is what counts.
    fs::remove_dir_all(&recipe.directory)?;
    Ok(())
}

/// The name in the path of a package, which is NAME-VERSION-RELEASE-ARCHITECTURE.pkg.tar.zst.
fn package_name(path: &str) -> Option<&str> {
    let file = path.rsplit('/').next()?;
    file.rsplitn(4, '-').nth(3).filter(|name| is_valid_id(Source::Arch, name))
}

/// Everything that has to be built, what others need before them.
#[derive(Default)]
struct Plan {
    recipes: Vec<Recipe>,
    /// The recipes that the user has seen.
    seen: BTreeSet<String>,
}

/// Add packages that one recipe makes, and everything that they need.
fn visit(
    user: &User,
    list: &HashMap<String, Item>,
    ids: &[&str],
    plan: &mut Plan,
    ask: &mut Ask,
) -> Result<bool> {
    let base_of = |id: &str| list.get(id).map(|item| item.extra.as_str());
    let id = ids.first().context("no package")?;
    let base = base_of(id).with_context(|| format!("the AUR has no package {id}"))?;
    ensure!(is_valid_id(Source::Arch, base), "invalid name in the list of the AUR: {base:?}");
    let directory = user.cache().join("aur").join(base);
    let (mut recipe, later) = if plan.seen.insert(base.to_owned()) {
        download(user, base, &directory)?;
        if !approve(base, &directory, ask)? {
            return Ok(false);
        }
        (Recipe { base: base.to_owned(), directory, wanted: Vec::new() }, Vec::new())
    } else {
        // Two packages that need each other have no order, and makepkg will say what is missing.
        let Some(position) = plan.recipes.iter().position(|recipe| recipe.base == base) else {
            return Ok(true);
        };
        let later = plan.recipes.split_off(position + 1);
        (plan.recipes.pop().context("no recipe")?, later)
    };

    let info = recipe.info()?;
    let mut next = recipe.wanted.len();
    for id in ids {
        recipe.want(id);
    }
    while let Some(id) = recipe.wanted.get(next).cloned() {
        next += 1;
        for dependency in missing(user, &dependencies(&info, &id))? {
            // One recipe can make several packages that need each other.
            if base_of(&dependency) == Some(base) {
                recipe.want(&dependency);
                continue;
            }
            // Arch itself has it, maybe under another name.
            if in_box(user, &["pacman", "-Sp", "--print-format", "%n", "--", &dependency]).is_ok() {
                continue;
            }
            let is_approved = visit(user, list, &[&dependency], plan, ask)
                .with_context(|| format!("{base} needs {dependency}"))?;
            if !is_approved {
                return Ok(false);
            }
        }
    }
    plan.recipes.push(recipe);
    plan.recipes.extend(later);
    Ok(true)
}

fn download(user: &User, base: &str, directory: &Path) -> Result<()> {
    if directory.symlink_metadata().is_ok() {
        fs::remove_dir_all(directory)?;
    }
    fs::create_dir_all(directory.parent().context("no directory")?)?;
    let path = directory.to_str().context("the path is not UTF-8")?;
    let url = format!("https://aur.archlinux.org/{base}.git");
    in_box(user, &["git", "clone", "--quiet", "--depth", "1", "--", &url, path])?;
    Ok(())
}

/// Show all of a recipe, and go on only after a clear yes.
fn approve(base: &str, directory: &Path, ask: &mut Ask) -> Result<bool> {
    println!("\n{}\n", WARNING.replace("{}", base));
    println!("{}", show(directory)?);
    let answer = ask(&format!("Build and install {base} from the AUR? [y/N]"))?;
    let is_approved = is_yes(&answer);
    if !is_approved {
        println!("{base} was not built");
    }
    Ok(is_approved)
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
    // Packages of the same recipe often need the same version of each other.
    let mut outdated = BTreeMap::<&str, Vec<&str>>::new();
    for line in installed.lines() {
        let Some((id, old)) = line.split_once(' ') else { continue };
        let Some(item) = list.get(id) else { continue };
        if in_box(user, &["vercmp", &item.version, old])?.trim() == "1" {
            println!("{id} {old} can be upgraded to {}", item.version);
            outdated.entry(&item.extra).or_default().push(id);
        }
    }
    let mut failed = Vec::new();
    for ids in outdated.values() {
        // Not to want a recipe is no error.
        if let Err(error) = build(user, &list, ids, &mut |question| ask(question)) {
            eprintln!("warning: {} was not upgraded: {error:#}", ids.join(", "));
            failed.extend_from_slice(ids);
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
            assert_eq!(result.unwrap(), ok, "{answer:?}");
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
    fn finds_full_fingerprints() {
        let key = "D21461E3DFE2060D7E3A5D7146D62DD9F1DE636E";
        let info = format!(
            "\tvalidpgpkeys = {key}\n\tvalidpgpkeys = 46D62DD9F1DE636E\n\
                            \tvalidpgpkeys = --import\n\tdepends = bash\n"
        );
        assert_eq!(signing_keys(&info), [key]);
    }

    #[test]
    fn finds_names_in_paths() {
        let name = |path| package_name(path);
        assert_eq!(name("/a-b/yay-bin-13.1.1-1-x86_64.pkg.tar.zst"), Some("yay-bin"));
        assert_eq!(name("/a/x-debug-1:2-1-any.pkg.tar"), Some("x-debug"));
        assert_eq!(name("/a/x-1-any.pkg.tar"), None);
    }

    #[test]
    fn reads_dependencies() {
        let info = "pkgbase = x\n\tmakedepends = go>=1.2\n\tdepends = glibc\n\tdepends = -Rns\n\
                    \tdepends_i686 = no\n\npkgname = x\n\tdepends = git\n\tdepends = glibc\n\n\
                    pkgname = x-doc\n\tdepends = doc\n";
        assert_eq!(dependencies(info, "x"), ["go", "glibc", "git"]);
    }
}
