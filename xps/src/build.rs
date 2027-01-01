//! Building packages from recipes, on the system itself.
//!
//! It accepts the same recipes as scripts/build-recipe.py, and makes the same packages. What a
//! build needs comes from the running system.
//!
//! The steps of a recipe never run as root. If root starts a build, all of it, also the download,
//! runs as the user `xps-build`, in its own PID namespace, which ends all its processes.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::fs::{self, File, Permissions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, chown, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::{sleep, spawn};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail, ensure};
use flate2::{Compression, write::GzEncoder};
use rustix::fs::{Mode, OFlags};
use serde::Deserialize;
use tempfile::NamedTempFile;

use crate::package::{self, ARCHITECTURE, Metadata, Package, PackageInfo};
use crate::repo::{self, Repo};
use crate::root::{Root, is_superuser};
use crate::{InstallOptions, db, sign, transaction};

/// An account in xync-filesystem that owns nothing else.
const BUILD_USER: &str = "xps-build";
const PATH: &str = "/usr/bin:/usr/sbin:/bin:/sbin";
/// What a build may see of the environment: only how to reach the network.
const KEPT_VARIABLES: [&str; 12] = [
    "ALL_PROXY",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "all_proxy",
    "https_proxy",
    "http_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "GIT_SSL_CAINFO",
    "CARGO_HTTP_CAINFO",
    "TERM",
];
/// 1980-01-01, the first date that a zip file can have.
const OLDEST_DATE: u64 = 315_532_800;
/// The server of GNU is not always reachable. The other one redirects to a mirror nearby.
const GNU_SERVER: &str = "https://ftp.gnu.org/gnu/";
const GNU_MIRRORS: &str = "https://ftpmirror.gnu.org/gnu/";
const MANUALS: &str = "usr/share/man";

pub struct Options<'a> {
    pub install: bool,
    pub no_check: bool,
    pub sign_key: Option<&'a Path>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Recipe {
    package: Source,
    build: Build,
    #[serde(default)]
    hooks: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    name: String,
    version: String,
    release: u64,
    description: String,
    license: String,
    #[serde(default)]
    depends: Vec<String>,
    source: Option<String>,
    sha256: Option<String>,
    commit: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Build {
    steps: Vec<String>,
    #[serde(default)]
    depends: Vec<String>,
    #[serde(default)]
    cflags: String,
    #[serde(default)]
    cxxflags: String,
    #[serde(default)]
    ldflags: String,
}

impl Recipe {
    fn load(path: &Path) -> Result<Self> {
        let text =
            fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("invalid recipe {}", path.display()))
    }

    /// The same rules as in scripts/build-recipe.py.
    fn parse(text: &str) -> Result<Self> {
        let recipe: Self = toml::from_str(text)?;
        let package = &recipe.package;
        // These end up in file names.
        ensure!(package::is_valid_name(&package.name), "invalid package.name {:?}", package.name);
        ensure!(
            package::is_valid_name(&package.version),
            "invalid package.version {:?}",
            package.version
        );
        ensure!(package.release >= 1, "package.release must be at least 1");
        ensure!(!recipe.build.steps.is_empty(), "build.steps is empty");
        let is_hex = |text: &str, length| {
            text.len() == length && text.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        };
        match (&package.source, &package.sha256) {
            (Some(source), Some(sha256)) => {
                ensure!(source.starts_with("https://"), "package.source must be an https:// URL");
                ensure!(is_hex(sha256, 64), "package.sha256 is not a SHA-256: {sha256:?}");
                ensure!(
                    !matches!(file_name(source), "" | "." | ".."),
                    "package.source has no file name"
                );
            }
            (None, None) => {}
            _ => bail!("package.source and package.sha256 need each other"),
        }
        let is_git = package.source.as_ref().is_some_and(|source| source.ends_with(".git"));
        ensure!(
            is_git == package.commit.is_some(),
            "package.commit and a package.source ending in .git need each other"
        );
        if let Some(commit) = &package.commit {
            ensure!(is_hex(commit, 40), "package.commit is not a full commit ID: {commit:?}");
        }
        Ok(recipe)
    }

    fn info(&self) -> PackageInfo {
        let package = &self.package;
        PackageInfo {
            name: package.name.clone(),
            version: package.version.clone(),
            release: package.release,
            architecture: ARCHITECTURE.to_owned(),
            description: package.description.clone(),
            license: package.license.clone(),
            depends: package.depends.clone(),
        }
    }
}

fn file_name(url: &str) -> &str {
    url.rsplit('/').next().unwrap_or_default()
}

/// Build a package into the current directory, and maybe sign and install it.
pub fn build(root: &Root, path: &Path, options: &Options) -> Result<()> {
    let path = path
        .canonicalize()
        .with_context(|| format!("cannot find the recipe {}", path.display()))?;
    let recipe = Recipe::load(&path)?;
    let info = recipe.info();
    let output = std::env::current_dir()?.join(info.filename());
    // Find out before the build, which can take long.
    if let Some(key) = options.sign_key {
        sign::check_key(key)?;
    }
    if !options.no_check {
        check_dependencies(root, &recipe)?;
    }

    let directory = tempfile::Builder::new()
        .prefix(&format!("xps-build-{}-", info.name))
        .tempdir()
        .context("cannot create a build directory")?;
    if let Err(error) = run_build(&path, directory.path()) {
        return Err(error.context(format!("the files are kept in {}", directory.keep().display())));
    }
    deliver(&directory.path().join(info.filename()), &output, &info)?;
    if let Err(error) = directory.close() {
        eprintln!("warning: cannot delete the build directory: {error}");
    }
    println!("Built {}", output.display());

    if let Some(key) = options.sign_key {
        sign::sign(&output, None, Some(key))?;
    }
    if !options.install {
        return Ok(());
    }
    let output = output.to_str().context("the path of the package is not UTF-8")?;
    if root.is_live() && !is_superuser() {
        let status = Command::new("doas")
            .arg(std::env::current_exe()?)
            .args(["install", output])
            .status()
            .context("cannot run doas")?;
        ensure!(status.success(), "the package is built, but not installed");
        return Ok(());
    }
    transaction::install(root, &[output.to_owned()], &InstallOptions::default())
}

/// Fail with a list of what the build needs and the system does not have.
fn check_dependencies(root: &Root, recipe: &Recipe) -> Result<()> {
    let installed = db::load_all(root)?;
    // Headers are always in the package of the library itself.
    let is_installed = |name: &str| {
        installed.contains_key(name)
            || name.strip_suffix("-devel").is_some_and(|name| installed.contains_key(name))
    };
    let missing: Vec<&str> = recipe
        .build
        .depends
        .iter()
        .map(String::as_str)
        .filter(|name| !is_installed(name))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let repo = Repo::load_optional(root)?;
    let (mut lines, mut available) = (String::new(), String::new());
    for name in missing {
        let package = [name, name.strip_suffix("-devel").unwrap_or(name)]
            .into_iter()
            .find(|name| repo.packages.contains_key(*name));
        match package {
            Some(package) => {
                lines += &format!("\n  {name}");
                available += &format!(" {package}");
            }
            None => lines += &format!("\n  {name} (not in the repository)"),
        }
    }
    let mut help = String::new();
    if !available.is_empty() {
        help = format!("\nInstall them with: doas xps install{available}");
    }
    bail!(
        "the build of {} needs packages that are not installed:{lines}{help}\n\
         Use --no-check if they are provided some other way.",
        recipe.package.name
    );
}

/// Run a command with nothing of the environment except for what a build may see.
fn clean_command(program: impl AsRef<OsStr>, home: &Path) -> Command {
    let mut command = Command::new(program);
    command.env_clear().stdin(Stdio::null());
    for name in KEPT_VARIABLES {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command.env("PATH", PATH).env("HOME", home).env("TMPDIR", home);
    command.env("LC_ALL", "C.UTF-8").env("TZ", "UTC");
    command
}

fn run(command: &mut Command) -> Result<()> {
    let name = command.get_program().to_string_lossy().into_owned();
    let status = command.status().with_context(|| format!("cannot run {name}"))?;
    ensure!(status.success(), "{name} failed: {status}");
    Ok(())
}

/// Run this program again for the part that is not trusted. It leaves the package in the
/// directory. For root, this is another user.
fn run_build(recipe: &Path, directory: &Path) -> Result<()> {
    let program = std::env::current_exe()?;
    let is_root = is_superuser();
    let mut command = if is_root {
        let accounts = fs::read("/etc/passwd").context("cannot read /etc/passwd")?;
        let (uid, gid) =
            find_user(&String::from_utf8_lossy(&accounts), BUILD_USER).with_context(|| {
                format!(
                    "there is no user {BUILD_USER}, which builds packages for root. \
                     Upgrade xync-filesystem, or build as a normal user"
                )
            })?;
        chown(directory, Some(uid), Some(gid))?;
        let mut command = clean_command("unshare", directory);
        command.args(["--pid", "--fork", "--mount-proc", "--ipc"]);
        // This also removes all other groups.
        command.arg(format!("--setgid={gid}")).arg(format!("--setuid={uid}"));
        command.arg("--").arg(program);
        command
    } else {
        clean_command(program, directory)
    };
    command.arg("build").arg("--into").arg(directory).arg(recipe).current_dir(directory);
    if let Some(date) = std::env::var_os("SOURCE_DATE_EPOCH") {
        command.env("SOURCE_DATE_EPOCH", date);
    }
    if !is_root {
        return run(&mut command).context("the build failed");
    }

    // With the terminal itself, the build could read what root types.
    let (mut output, writer) = io::pipe()?;
    command.stdin(Stdio::piped()).stdout(writer.try_clone()?).stderr(writer);
    let mut child = command.spawn().context("cannot run unshare")?;
    // The build ends when this is closed, so also when this program is stopped.
    let _running = child.stdin.take();
    drop(command);
    io::copy(&mut output, &mut io::stdout())?;
    let status = child.wait()?;
    ensure!(
        status.success(),
        "the build as the user {BUILD_USER} failed. If it cannot read the recipe, \
         build as a normal user instead, without doas"
    );
    Ok(())
}

/// The part of a build that is not trusted: everything up to the finished package.
pub fn build_into(path: &Path, directory: &Path) -> Result<()> {
    ensure!(!is_superuser(), "the steps of a recipe never run as root");
    // Then it is the first process of its own PID namespace, and all others end with it.
    if std::process::id() == 1 {
        rustix::process::setsid()?;
        spawn(|| {
            let _ = io::copy(&mut io::stdin(), &mut io::sink());
            std::process::exit(1);
        });
    }
    // Nothing in a build can get more rights, for example through doas.
    rustix::thread::set_no_new_privs(true)?;
    build_here(&Recipe::load(path)?, path, directory)
}

/// Return the IDs of a user, who must not be root.
fn find_user(accounts: &str, name: &str) -> Option<(u32, u32)> {
    accounts.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        let [account, _, uid, gid, ..] = fields[..] else { return None };
        let (uid, gid) = (uid.parse().ok()?, gid.parse().ok()?);
        (account == name && uid != 0 && gid != 0).then_some((uid, gid))
    })
}

/// Copy the package out of the build directory, if it is what the recipe says.
fn deliver(archive: &Path, output: &Path, info: &PackageInfo) -> Result<()> {
    // Root gets it from another user, who could have left a link or a pipe.
    let flags = OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let mut built = File::options()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(archive)
        .context("the build left no package")?;
    ensure!(built.metadata()?.is_file(), "the build left no package");
    let directory = output.parent().context("no current directory")?;
    let mut partial = NamedTempFile::new_in(directory)
        .with_context(|| format!("cannot write to {}", directory.display()))?;
    io::copy(&mut built, &mut partial)?;
    partial.as_file().set_permissions(Permissions::from_mode(0o644))?;
    let built = Package::open(partial.path())?.metadata.package;
    ensure!(
        (&built.name, &built.version, built.release) == (&info.name, &info.version, info.release),
        "the build made {} {}, not {} {}",
        built.name,
        built.full_version(),
        info.name,
        info.full_version()
    );
    // A signature from an earlier build would not fit.
    match fs::remove_file(output.with_added_extension("sig")) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    partial.persist(output).with_context(|| format!("cannot write {}", output.display()))?;
    Ok(())
}

/// Build as the current user, and leave the package in the directory.
fn build_here(recipe: &Recipe, path: &Path, directory: &Path) -> Result<()> {
    // Installed files get their permissions from this.
    rustix::process::umask(Mode::from_raw_mode(0o022));
    let home = directory.join("home");
    let files = directory.join("staging/FILES");
    fs::create_dir(&home)?;
    fs::create_dir_all(&files)?;

    let tree = directory.join("source");
    let (source, date) = match &recipe.package.source {
        Some(url) => {
            println!("Fetching {url}");
            let source = extract(&fetch(&recipe.package, url, directory, &home)?, &tree, &home)?;
            // The date comes from the archive, so it is always the same.
            let date = u64::try_from(source.metadata()?.mtime()).unwrap_or(0).max(OLDEST_DATE);
            (source, date)
        }
        None => {
            fs::create_dir(&tree)?;
            let date = match std::env::var("SOURCE_DATE_EPOCH") {
                Ok(date) => date.parse().context("invalid SOURCE_DATE_EPOCH")?,
                Err(_) => SystemTime::UNIX_EPOCH.elapsed()?.as_secs(),
            };
            (tree, date)
        }
    };

    println!("Building {} {}", recipe.package.name, recipe.info().full_version());
    let script = format!("set -euo pipefail\n{}\n", recipe.build.steps.join("\n"));
    let mut command = clean_command("bash", &home);
    command
        .args(["-x", "-c", &script])
        .current_dir(source)
        .env("SOURCE_DATE_EPOCH", date.to_string())
        .env("CFLAGS", &recipe.build.cflags)
        .env("CXXFLAGS", &recipe.build.cxxflags)
        .env("LDFLAGS", &recipe.build.ldflags)
        .env("PKGDIR", &files)
        .env("RECIPE_DIR", path.parent().context("the recipe has no directory")?)
        .env("VERSION", &recipe.package.version);
    run(&mut command).context("a step of the recipe failed")?;

    println!("Packing");
    compress_manuals(&files)?;
    let metadata = manifest(recipe, &files)?;
    fs::write(directory.join("staging/METADATA.toml"), toml::to_string(&metadata)?)?;
    let archive = directory.join(recipe.info().filename());
    // Sorted and without the user and the time, so that equal files make equal packages.
    let mut command = clean_command("tar", &home);
    command
        .args(["--sort=name", "--format=posix"])
        .arg("--pax-option=exthdr.name=%d/PaxHeaders/%f,delete=atime,delete=ctime")
        .arg(format!("--mtime=@{date}"))
        .args(["--owner=0", "--group=0", "--numeric-owner"])
        .arg("--use-compress-program=zstd -19 -T0")
        .arg("-cf")
        .arg(&archive)
        .arg("-C")
        .arg(directory.join("staging"))
        .args(["METADATA.toml", "FILES"]);
    run(&mut command)
}

/// Download the source and check it.
fn fetch(package: &Source, url: &str, directory: &Path, home: &Path) -> Result<PathBuf> {
    let name = match package.commit {
        Some(_) => format!("{}-{}.tar", package.name, package.version),
        None => file_name(url).to_owned(),
    };
    // In its own directory, because it can have any name.
    let downloads = directory.join("download");
    fs::create_dir(&downloads)?;
    let archive = downloads.join(name);
    for (attempt, delay) in [Some(5), Some(20), Some(60), None].into_iter().enumerate() {
        let mirror = url.strip_prefix(GNU_SERVER).filter(|_| attempt % 2 == 1);
        let result = match (&package.commit, mirror) {
            (Some(commit), _) => fetch_commit(package, url, commit, &archive, home),
            (None, Some(path)) => repo::download(&format!("{GNU_MIRRORS}{path}"), &archive),
            (None, None) => repo::download(url, &archive),
        };
        let Err(error) = result else { break };
        let Some(delay) = delay else { return Err(error) };
        if mirror.is_none() && repo::is_missing(&error) {
            return Err(error);
        }
        eprintln!("warning: {error:#}, trying again in {delay} s");
        sleep(Duration::from_secs(delay));
    }
    let (expected, actual) = (package.sha256.as_deref(), package::file_sha256(&archive)?);
    ensure!(
        expected == Some(&actual),
        "checksum mismatch for {url}\n  expected {}\n  actual   {actual}",
        expected.unwrap_or_default()
    );
    Ok(archive)
}

/// Make an archive of a commit. Its checksum is the one of the tar that `git archive` makes.
fn fetch_commit(
    package: &Source,
    url: &str,
    commit: &str,
    archive: &Path,
    home: &Path,
) -> Result<()> {
    let repository = home.join("repository.git");
    if repository.exists() {
        fs::remove_dir_all(&repository)?;
    }
    let git = || {
        let mut command = clean_command("git", home);
        // Settings could change the files. And never ask for a password.
        command
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0");
        command
    };
    run(git().args(["init", "--quiet", "--bare"]).arg(&repository))?;
    run(git().arg("-C").arg(&repository).args(["fetch", "--quiet", "--depth=1", url, commit]))?;
    run(git()
        .arg("-C")
        .arg(&repository)
        .args(["archive", "--format=tar"])
        .arg(format!("--prefix={}-{}/", package.name, package.version))
        .arg(format!("--output={}", archive.display()))
        .arg(commit))
}

/// Unpack the source, and return its top directory.
fn extract(archive: &Path, tree: &Path, home: &Path) -> Result<PathBuf> {
    fs::create_dir(tree)?;
    let extension = archive.extension().and_then(OsStr::to_str).unwrap_or_default();
    if matches!(extension, "txt" | "ttf") {
        // A single file, which has no date of its own.
        fs::rename(archive, tree.join(archive.file_name().context("no file name")?))?;
        File::open(tree)?.set_modified(SystemTime::UNIX_EPOCH)?;
        return Ok(tree.to_owned());
    }
    // GNU tar does not read these.
    let tar = if matches!(extension, "rpm" | "zip") { "bsdtar" } else { "tar" };
    let mut command = clean_command(tar, home);
    run(command.arg("-xf").arg(archive).arg("-C").arg(tree).arg("--no-same-owner"))?;
    let entries = fs::read_dir(tree)?.collect::<io::Result<Vec<_>>>()?;
    match &entries[..] {
        [entry] if entry.file_type()?.is_dir() => Ok(entry.path()),
        _ => Ok(tree.to_owned()),
    }
}

/// Everything below a directory except for directories, sorted, as paths relative to it.
fn walk(directory: &Path) -> Result<Vec<String>> {
    fn visit(directory: &Path, prefix: &str, found: &mut Vec<String>) -> Result<()> {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().with_context(|| format!("not UTF-8: {prefix}{name:?}"))?;
            if entry.file_type()?.is_dir() {
                visit(&entry.path(), &format!("{prefix}{name}/"), found)?;
            } else {
                found.push(format!("{prefix}{name}"));
            }
        }
        Ok(())
    }
    let mut found = Vec::new();
    visit(directory, "", &mut found)?;
    found.sort();
    Ok(found)
}

/// Compress the manual pages with gzip, and keep the links between them.
fn compress_manuals(files: &Path) -> Result<()> {
    let manuals = files.join(MANUALS);
    match manuals.symlink_metadata() {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => bail!("{MANUALS} is not a directory"),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    // By inode, because some pages are hard links to each other.
    let mut compressed: HashMap<u64, PathBuf> = HashMap::new();
    for page in walk(&manuals)?.into_iter().filter(|page| !page.ends_with(".gz")) {
        let old = manuals.join(&page);
        let new = manuals.join(format!("{page}.gz"));
        let metadata = old.symlink_metadata()?;
        if metadata.is_symlink() {
            let target = fs::read_link(&old)?;
            let is_compressed = target.extension().is_some_and(|extension| extension == "gz");
            symlink(if is_compressed { target } else { target.with_added_extension("gz") }, &new)?;
        } else if let Some(first) = compressed.get(&metadata.ino()) {
            fs::hard_link(first, &new)?;
        } else {
            // It writes no date, so that equal pages are equal.
            let mut encoder = GzEncoder::new(File::create_new(&new)?, Compression::best());
            io::copy(&mut File::open(&old)?, &mut encoder)?;
            encoder.finish()?.set_permissions(Permissions::from_mode(0o644))?;
            if metadata.nlink() > 1 {
                compressed.insert(metadata.ino(), new);
            }
        }
        fs::remove_file(&old)?;
    }
    Ok(())
}

/// Make the metadata, with the checksum of everything that the steps installed.
fn manifest(recipe: &Recipe, directory: &Path) -> Result<Metadata> {
    let (mut files, mut symlinks) = (BTreeMap::new(), BTreeMap::new());
    for name in walk(directory)? {
        let path = directory.join(&name);
        let kind = path.symlink_metadata()?.file_type();
        if kind.is_symlink() {
            let target = fs::read_link(&path)?;
            let target = target.to_str().with_context(|| format!("link is not UTF-8: {name}"))?;
            symlinks.insert(name, target.to_owned());
        } else if kind.is_file() {
            let hash = package::file_sha256(&path)?;
            files.insert(name, hash);
        } else {
            bail!("unsupported file type in the package: {name}");
        }
    }
    ensure!(!files.is_empty(), "the steps installed no files into $PKGDIR");
    Ok(Metadata { package: recipe.info(), hooks: recipe.hooks.clone(), files, symlinks })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECIPE: &str = "[package]\nname = \"a\"\nversion = \"1\"\nrelease = 1\n\
                          description = \"\"\nlicense = \"MIT\"\n";
    const BUILD: &str = "[build]\nsteps = [\"true\"]\n";

    fn parse(package: &str, rest: &str) -> Result<Recipe> {
        Recipe::parse(&format!("{RECIPE}{package}\n{BUILD}{rest}"))
    }

    #[test]
    fn checks_recipes() {
        let (sha256, commit) = ("a1".repeat(32), "b2".repeat(20));
        let source = |url: &str| format!("source = \"{url}\"\nsha256 = \"{sha256}\"");
        let git = source("https://example.com/a.git");
        assert!(parse("", "").is_ok());
        assert!(parse(&source("https://example.com/a.tar"), "").is_ok());
        assert!(parse(&format!("{git}\ncommit = \"{commit}\""), "cflags = \"-O2\"").is_ok());

        for package in [
            "unknown = 1",
            "source = \"https://example.com/a.tar\"",
            &format!("sha256 = \"{sha256}\""),
            &source("http://example.com/a.tar"),
            &source("file:///etc/passwd"),
            &source("https://example.com/"),
            &source("https://example.com/.."),
            "source = \"https://example.com/a.tar\"\nsha256 = \"pending\"",
            // A repository needs a commit, and only a repository has one.
            &git,
            &format!("{git}\ncommit = \"main\""),
            &format!("{}\ncommit = \"{commit}\"", source("https://example.com/a.tar")),
        ] {
            assert!(parse(package, "").is_err(), "{package}");
        }
        assert!(parse("", "unknown = 1").is_err());
        assert!(parse("", "[other]").is_err());
        for (old, new) in [
            ("\"a\"", "\"../a\""),
            ("\"1\"", "\"1/2\""),
            ("release = 1", "release = 0"),
            ("[\"true\"]", "[]"),
        ] {
            let text = format!("{RECIPE}{BUILD}").replacen(old, new, 1);
            assert!(Recipe::parse(&text).is_err(), "{text}");
        }
    }

    #[test]
    fn finds_only_unprivileged_users() {
        let accounts = "root:x:0:0:root:/root:/bin/sh\nxps-build:x:90:91:b:/:/bin/false\n\
                        zero:x:0:91::/:\ngroup:x:90:0::/:\nbroken:x\n";
        assert_eq!(find_user(accounts, "xps-build"), Some((90, 91)));
        for name in ["root", "zero", "group", "broken", "nobody", ""] {
            assert_eq!(find_user(accounts, name), None, "{name}");
        }
    }

    #[test]
    fn compresses_manuals_and_keeps_their_links() {
        let tmp = tempfile::tempdir().unwrap();
        let manuals = tmp.path().join(MANUALS);
        fs::create_dir_all(manuals.join("man1")).unwrap();
        let page = |name: &str| manuals.join("man1").join(name);
        fs::write(page("a.1"), "text").unwrap();
        fs::hard_link(page("a.1"), page("b.1")).unwrap();
        symlink("a.1", page("c.1")).unwrap();
        fs::write(page("d.1.gz"), "done").unwrap();
        compress_manuals(tmp.path()).unwrap();

        assert_eq!(
            walk(&manuals).unwrap(),
            ["man1/a.1.gz", "man1/b.1.gz", "man1/c.1.gz", "man1/d.1.gz"]
        );
        assert_eq!(
            page("a.1.gz").metadata().unwrap().ino(),
            page("b.1.gz").metadata().unwrap().ino()
        );
        assert_eq!(fs::read_link(page("c.1.gz")).unwrap(), Path::new("a.1.gz"));
        assert_eq!(fs::read(page("d.1.gz")).unwrap(), b"done");
        let mut text = String::new();
        let file = File::open(page("a.1.gz")).unwrap();
        io::Read::read_to_string(&mut flate2::read::GzDecoder::new(file), &mut text).unwrap();
        assert_eq!(text, "text");
    }
}
