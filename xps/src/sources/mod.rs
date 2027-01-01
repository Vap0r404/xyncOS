//! Programs from other sources than our own repository: Flathub, Arch, Debian and Nix.
//!
//! xps does not convert their packages. It drives Flatpak, Distrobox and Nix, always as the user
//! who wants the program and never as root. Programs of our own start by default.

mod aur;
mod boxes;
mod catalog;
mod launcher;
mod shims;
mod user;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::db::{self, Installed};
use crate::repo::{Config, Repo};
use crate::root::{self, Root, is_superuser};
use catalog::{Item, List};
use shims::Shim;
pub use user::{Invoker, become_root};
use user::{User, ask, is_yes};

/// Programs that have another name in each source.
const NAMES: &str = include_str!("names.toml");
/// How many results of each source a search shows.
const SEARCH_LIMIT: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Xyncos,
    Flathub,
    Arch,
    Debian,
    Nix,
}

impl Source {
    pub const ALL: [Self; 5] = [Self::Xyncos, Self::Flathub, Self::Arch, Self::Debian, Self::Nix];
    pub const OTHERS: [Self; 4] = [Self::Flathub, Self::Arch, Self::Debian, Self::Nix];

    /// The prefix. For Arch and Debian, this is also the name of the box.
    pub fn key(self) -> &'static str {
        match self {
            Self::Xyncos => "xyncos",
            Self::Flathub => "flathub",
            Self::Arch => "arch",
            Self::Debian => "debian",
            Self::Nix => "nix",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Xyncos => "xyncOS",
            Self::Flathub => "Flathub",
            Self::Arch => "Arch",
            Self::Debian => "Debian",
            Self::Nix => "Nix",
        }
    }

    pub fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|source| source.key().eq_ignore_ascii_case(key))
    }

    /// The package that has the tool for this source.
    fn package(self) -> &'static str {
        match self {
            Self::Xyncos => "xps",
            Self::Flathub => "flatpak",
            Self::Arch | Self::Debian => "distrobox",
            Self::Nix => "nix",
        }
    }
}

/// Names that the tools of a source cannot take for an option, a path or something else.
pub fn is_valid_id(source: Source, id: &str) -> bool {
    let extra = match source {
        Source::Xyncos | Source::Flathub => "._-",
        Source::Arch => "._+-@",
        Source::Debian => ".+-",
        Source::Nix => "._+-'",
    };
    id.len() < 200
        && id.starts_with(|c: char| {
            c.is_ascii_alphanumeric() || (c == '_' && source != Source::Debian)
        })
        && id.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
}

/// What the user typed: a name, maybe with the source before it.
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub source: Option<Source>,
    pub id: String,
}

impl Spec {
    pub fn parse(text: &str) -> Result<Self> {
        let none = Self { source: None, id: text.to_owned() };
        let Some((prefix, id)) = text.split_once(':') else { return Ok(none) };
        let Some(source) = Source::parse(prefix) else {
            // The path of a package can have a colon.
            ensure!(
                is_file(text),
                "unknown source {prefix:?} in {text:?}. There are: {}",
                Source::ALL.map(Source::key).join(", ")
            );
            return Ok(none);
        };
        ensure!(is_valid_id(source, id), "invalid name of a package in {text:?}");
        Ok(Self { source: Some(source), id: id.to_owned() })
    }

    /// The source, if it is not our own repository.
    pub fn other(&self) -> Option<Source> {
        self.source.filter(|source| *source != Source::Xyncos)
    }
}

pub fn is_file(text: &str) -> bool {
    text.contains('/') || text.ends_with(".xps")
}

/// An installed program.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub id: String,
    pub version: String,
}

impl Found {
    fn new(id: &str, version: &str) -> Self {
        Self { id: id.to_owned(), version: version.to_owned() }
    }
}

/// What xps installed from other sources, in ~/.local/share/xps/programs.toml. The tools of the
/// sources know what is installed: this is only what xps did with it.
#[derive(Default, Serialize, Deserialize)]
struct Records {
    #[serde(default)]
    program: Vec<Program>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Program {
    source: Source,
    id: String,
    /// Names, or paths in a box.
    commands: Vec<String>,
    /// Entries for the launcher, as paths in a box.
    #[serde(default)]
    entries: Vec<String>,
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

impl Program {
    /// The command that is meant by the name of the package.
    fn main_command(&self) -> Option<&str> {
        main_command(&self.commands, &self.id)
    }
}

fn main_command<'a>(commands: &'a [String], id: &str) -> Option<&'a str> {
    let same = commands.iter().find(|command| base_name(command) == id);
    let only = commands.first().filter(|_| commands.len() == 1);
    same.or(only).map(String::as_str)
}

impl Records {
    fn load(user: &User) -> Result<Self> {
        let path = user.data().join("programs.toml");
        let Some(text) = root::read_optional(&path)? else { return Ok(Self::default()) };
        toml::from_str(&text).with_context(|| format!("invalid {}", path.display()))
    }

    fn save(&self, user: &User) -> Result<()> {
        user::write_file(&user.data().join("programs.toml"), &toml::to_string(self)?)
    }

    fn get(&self, source: Source, id: &str) -> Option<&Program> {
        self.program.iter().find(|program| program.source == source && program.id == id)
    }

    fn set(&mut self, program: Program) {
        self.take(program.source, &program.id);
        self.program.push(program);
    }

    fn take(&mut self, source: Source, id: &str) -> Option<Program> {
        let position = self.program.iter().position(|p| p.source == source && p.id == id)?;
        Some(self.program.remove(position))
    }
}

/// Which names belong together, as far as the built-in list knows.
fn names_of(source: Option<Source>, id: &str) -> BTreeMap<Source, String> {
    let list: BTreeMap<String, BTreeMap<Source, String>> =
        toml::from_str(NAMES).expect("the list of names is valid");
    let get = |name: &str, names: &BTreeMap<Source, String>, source: Source| {
        names.get(&source).cloned().unwrap_or_else(|| name.to_owned())
    };
    let group = list.iter().find(|(name, names)| match source {
        Some(source) => get(name, names, source) == id,
        None => *name == id,
    });
    Source::ALL
        .into_iter()
        .map(|source| match group {
            Some((name, names)) => (source, get(name, names, source)),
            None => (source, id.to_owned()),
        })
        .collect()
}

/// Everything about one user and the system.
struct Session {
    user: User,
    repo: Repo,
    native: BTreeMap<String, Installed>,
    /// The sources that are not turned off in xps.conf.
    enabled: BTreeSet<Source>,
}

impl Session {
    fn open(root: &Root) -> Result<Self> {
        ensure!(root.is_live(), "other sources only work in the running system");
        Ok(Self {
            user: User::current()?,
            repo: Repo::load_optional(root)?,
            native: db::load_all(root)?,
            enabled: Config::load(root)?.sources.into_iter().collect(),
        })
    }

    /// Two at the same time would mix up the records.
    fn lock(&self) -> Result<File> {
        fs::create_dir_all(self.user.data())?;
        let file = File::create(self.user.data().join("lock"))?;
        file.try_lock().context("another xps process is running")?;
        Ok(file)
    }

    /// Whether the tools of a source are there, for this user.
    fn is_ready(&self, source: Source) -> bool {
        let user = &self.user;
        // Our own repository cannot be turned off.
        (source == Source::Xyncos || self.enabled.contains(&source))
            && match source {
                Source::Xyncos => true,
                Source::Flathub => user.has("flatpak"),
                Source::Arch | Source::Debian => user.has("distrobox") && user.has("podman"),
                Source::Nix => {
                    let uid = rustix::process::getuid().as_raw();
                    user.has("nix")
                        && fs::metadata(&user.nix).is_ok_and(|metadata| metadata.uid() == uid)
                }
            }
    }

    fn check_ready(&self, source: Source) -> Result<()> {
        if self.is_ready(source) {
            return Ok(());
        }
        let label = source.label();
        ensure!(self.enabled.contains(&source), "{label} is turned off in /etc/xps/xps.conf");
        ensure!(
            source != Source::Nix || !self.user.has("nix"),
            "Nix is for one user of this computer. To get it: doas nix-setup USER"
        );
        bail!("{label} needs a package that is not installed: xps install {}", source.package());
    }

    fn installed(&self, source: Source) -> Result<Vec<Found>> {
        if source == Source::Xyncos {
            let packages = self.native.values().map(|record| &record.metadata.package);
            return Ok(packages.map(|info| Found::new(&info.name, &info.full_version())).collect());
        }
        if !self.is_ready(source) {
            return Ok(Vec::new());
        }
        let mut found = match source {
            Source::Flathub => {
                let columns = "--columns=application,version";
                parse_flatpak(&self.user.output("flatpak", ["list", "--user", "--app", columns])?)
            }
            Source::Nix => parse_nix(&self.user.output("nix", ["profile", "list", "--json"])?)?
                .into_iter()
                .map(|(found, _)| found)
                .collect(),
            _ => boxes::installed(&self.user, source)?,
        };
        found.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(found)
    }

    /// Like `installed`, but a source that does not work does not hide the others.
    fn try_installed(&self, source: Source) -> Vec<Found> {
        self.installed(source).unwrap_or_else(|error| {
            eprintln!("warning: cannot list the programs from {}: {error:#}", source.label());
            Vec::new()
        })
    }

    /// The names of the same program in all sources.
    fn group(&self, spec: &Spec) -> Result<BTreeMap<Source, String>> {
        let mut names = names_of(spec.source, &spec.id);
        let flathub = List::Flathub.load(&self.user)?.unwrap_or_default();
        if spec.source == Some(Source::Flathub) {
            // Programs of Flathub have long names, and the others the one that is shown.
            if let Some(item) = flathub.iter().find(|item| item.id == spec.id)
                && names[&Source::Xyncos] == spec.id
            {
                let name = item.name.to_lowercase().replace(' ', "-");
                names = names_of(None, &name);
                names.insert(Source::Flathub, spec.id.clone());
            }
        } else if !names[&Source::Flathub].contains('.') {
            let name = names[&Source::Flathub].replace('-', " ");
            let found: Vec<&Item> =
                flathub.iter().filter(|item| item.name.to_lowercase() == name).collect();
            match found[..] {
                [item] => _ = names.insert(Source::Flathub, item.id.clone()),
                // None, or not clear which one.
                _ => _ = names.remove(&Source::Flathub),
            }
        }
        Ok(names)
    }

    fn native_commands(&self, name: &str) -> Vec<String> {
        let Some(record) = self.native.get(name) else { return Vec::new() };
        record
            .paths()
            .filter_map(|path| path.strip_prefix("usr/bin/"))
            .filter(|name| shims::is_valid_command(name))
            .map(str::to_owned)
            .collect()
    }

    /// Ask the tools of a source what an installed program has.
    fn inspect(&self, source: Source, id: &str) -> Result<Program> {
        let user = &self.user;
        let (commands, entries) = match source {
            Source::Xyncos => (self.native_commands(id), Vec::new()),
            Source::Flathub => {
                let metadata = user.output("flatpak", ["info", "--user", "-m", id])?;
                let command = metadata
                    .lines()
                    .find_map(|line| line.strip_prefix("command="))
                    .map(base_name)
                    .filter(|name| shims::is_valid_command(name));
                (command.map(str::to_owned).into_iter().collect(), Vec::new())
            }
            Source::Nix => {
                let list = parse_nix(&user.output("nix", ["profile", "list", "--json"])?)?;
                let (_, paths) = list
                    .into_iter()
                    .find(|(found, _)| found.id == id)
                    .with_context(|| format!("{id} is not installed from Nix"))?;
                let mut commands = BTreeSet::new();
                for path in paths {
                    let Ok(entries) = fs::read_dir(format!("{path}/bin")) else { continue };
                    commands.extend(entries.filter_map(|entry| {
                        let name = entry.ok()?.file_name().into_string().ok()?;
                        shims::is_valid_command(&name).then_some(name)
                    }));
                }
                (commands.into_iter().collect(), Vec::new())
            }
            _ => boxes::files(user, source, id)?,
        };
        Ok(Program { source, id: id.to_owned(), commands, entries })
    }

    /// What xps knows about a program, or what the tools say if the user installed it with them.
    fn program(&self, records: &Records, source: Source, id: &str) -> Result<Program> {
        match records.get(source, id) {
            Some(program) => Ok(program.clone()),
            None => self.inspect(source, id),
        }
    }

    /// The full name of a program of Flathub, if the user typed a short one.
    fn flathub_id(&self, name: &str) -> Result<String> {
        if name.matches('.').count() >= 2 {
            return Ok(name.to_owned());
        }
        let list = List::Flathub
            .load(&self.user)?
            .context("there is no list of Flathub yet, run `xps sync`")?;
        if let Some(id) = names_of(None, name).get(&Source::Flathub).filter(|id| id.contains('.')) {
            return Ok(id.clone());
        }
        let wanted = name.to_lowercase();
        let found: Vec<&str> = list
            .iter()
            .filter(|item| {
                let last = item.id.rsplit('.').next().unwrap_or_default().to_lowercase();
                item.name.to_lowercase() == wanted || last == wanted
            })
            .map(|item| item.id.as_str())
            .collect();
        match found[..] {
            [id] => Ok(id.to_owned()),
            [] => bail!("Flathub has no program {name}. Try: xps search {name}"),
            _ => {
                bail!("Flathub has more than one {name}:\n  flathub:{}", found.join("\n  flathub:"))
            }
        }
    }

    /// What the tool calls something that is installed, which can have a short name.
    fn local_id(&self, source: Source, id: &str, installed: &[Found]) -> Result<String> {
        if source != Source::Flathub {
            return Ok(nix_name(source, id).to_owned());
        }
        let is_it = |found: &&Found| {
            let last = found.id.rsplit('.').next().unwrap_or_default();
            found.id == id || last.eq_ignore_ascii_case(id)
        };
        let found: Vec<&Found> = installed.iter().filter(is_it).collect();
        match found[..] {
            [found] => Ok(found.id.clone()),
            _ => self.flathub_id(id),
        }
    }

    /// Where the program is installed already, other than from this source.
    fn duplicates(&self, source: Source, id: &str) -> Result<Vec<String>> {
        let spec = Spec { source: Some(source), id: id.to_owned() };
        let mut result = Vec::new();
        for (other, name) in self.group(&spec)? {
            if other == source {
                continue;
            }
            let found = self.try_installed(other).into_iter().find(|found| found.id == name);
            if let Some(found) = found {
                result.push(format!("[{}] {} {}", other.label(), found.id, found.version));
            } else if other == Source::Xyncos && self.user.has(&name) {
                result.push(format!("[{}] the command {name}", other.label()));
            }
        }
        Ok(result)
    }

    fn install(&self, source: Source, id: &str, ask: &mut Ask) -> Result<()> {
        self.check_ready(source)?;
        let id = if source == Source::Flathub { self.flathub_id(id)? } else { id.to_owned() };
        let is_installed =
            self.installed(source)?.iter().any(|found| found.id == nix_name(source, &id));
        if !is_installed {
            let duplicates = self.duplicates(source, &id)?;
            if !confirm_duplicate(source, &id, &duplicates, ask)? {
                bail!("{}:{id} was not installed", source.key());
            }
            println!("Installing {id} from {}", source.label());
        }
        match source {
            // Maybe the user did that with the tool of the source, and xps does the rest now.
            _ if is_installed => println!(
                "{id} is installed from {} already. To upgrade everything: xps upgrade --all",
                source.label()
            ),
            Source::Xyncos => unreachable!("our own packages are installed by root"),
            Source::Flathub => {
                self.user.run("flatpak", ["install", "--user", "-y", "flathub", &id])?;
            }
            Source::Nix => {
                self.user.run("nix", ["profile", "add", &format!("nixpkgs#{id}")])?;
            }
            _ => boxes::install(&self.user, source, &id)?,
        }
        // For Nix, the name in its list can be a shorter one.
        let program = self
            .inspect(source, nix_name(source, &id))
            .context("it is installed, but xps cannot see what it has")?;
        for entry in &program.entries {
            if let Err(error) = boxes::export(&self.user, source, entry, false) {
                eprintln!("warning: {entry} is not in the launcher: {error:#}");
            }
        }
        let mut records = Records::load(&self.user)?;
        records.set(program.clone());
        records.save(&self.user)?;
        refresh(&self.user, &records)?;
        if !is_installed {
            println!("Installed {id} from {}", source.label());
        }
        self.explain(&program);
        Ok(())
    }

    /// Tell the user how to start a program.
    fn explain(&self, program: &Program) {
        let (key, id) = (program.source.key(), &program.id);
        let Some(command) = program.main_command().map(base_name) else { return };
        match shims::default_source(&self.user, command) {
            Some(source) if source == program.source => println!("Start it with: {command}"),
            Some(source) => println!(
                "`{command}` still starts the one from {}. Start the new one with: xps run \
                 {key}:{id}\nTo change what `{command}` starts: xps default {id} {key}",
                source.label()
            ),
            None => println!("Start it with: xps run {key}:{id}"),
        }
    }

    fn remove(&self, source: Source, id: &str) -> Result<()> {
        self.check_ready(source)?;
        let installed = self.installed(source)?;
        let id = self.local_id(source, id, &installed)?;
        let id = id.as_str();
        ensure!(
            installed.iter().any(|found| found.id == id),
            "{id} is not installed from {}",
            source.label()
        );
        let mut records = Records::load(&self.user)?;
        println!("Removing {id} from {}", source.label());
        // While the files are still there.
        let program = self.program(&records, source, id)?;
        for entry in &program.entries {
            if let Err(error) = boxes::export(&self.user, source, entry, true) {
                eprintln!("warning: {entry} is still in the launcher: {error:#}");
            }
        }
        match source {
            Source::Xyncos => unreachable!("our own packages are removed by root"),
            Source::Flathub => self.user.run("flatpak", ["uninstall", "--user", "-y", id])?,
            Source::Nix => self.user.run("nix", ["profile", "remove", id])?,
            _ => boxes::remove(&self.user, source, id)?,
        }
        for (name, shim) in shims::read_all(&self.user) {
            if shim.source == source && shim.id == id {
                shims::delete(&self.user, &name)?;
            }
        }
        records.take(source, id);
        records.save(&self.user)?;
        refresh(&self.user, &records)
    }

    fn upgrade(&self, source: Source) -> Result<()> {
        match source {
            Source::Flathub => self.user.run("flatpak", ["update", "--user", "-y"]),
            Source::Nix => self.user.run("nix", ["profile", "upgrade", "--all"]),
            _ => boxes::upgrade(&self.user, source),
        }
    }

    /// Whether there is anything to upgrade, without making a box for that.
    fn is_used(&self, source: Source) -> bool {
        match source {
            Source::Arch | Source::Debian => boxes::exists(&self.user, source),
            Source::Nix => self.user.home.join(".nix-profile").exists(),
            _ => true,
        }
    }
}

type Ask<'a> = dyn FnMut(&str) -> Result<String> + 'a;

/// Warn about a second copy of a program, and go on only if the user wants it.
fn confirm_duplicate(source: Source, id: &str, others: &[String], ask: &mut Ask) -> Result<bool> {
    if others.is_empty() {
        return Ok(true);
    }
    println!("warning: {id} is installed already:\n  {}", others.join("\n  "));
    let question = format!("Install it from {} too? [y/N]", source.label());
    Ok(is_yes(&ask(&question)?))
}

/// Nix calls a program after the last part of its name.
fn nix_name(source: Source, id: &str) -> &str {
    if source == Source::Nix { id.rsplit('.').next().unwrap_or(id) } else { id }
}

fn parse_flatpak(text: &str) -> Vec<Found> {
    text.lines()
        .filter_map(|line| {
            let (id, version) = line.split_once('\t').unwrap_or((line, ""));
            is_valid_id(Source::Flathub, id.trim())
                .then(|| Found::new(id.trim(), &user::printable(version.trim())))
        })
        .collect()
}

/// The programs in the profile of Nix, with their directories in the store.
fn parse_nix(text: &str) -> Result<Vec<(Found, Vec<String>)>> {
    #[derive(Deserialize)]
    struct Profile {
        #[serde(default)]
        elements: BTreeMap<String, Element>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Element {
        #[serde(default)]
        store_paths: Vec<String>,
    }
    let profile: Profile =
        serde_json::from_str(text).context("Nix has an unknown format for its list")?;
    Ok(profile
        .elements
        .into_iter()
        .filter(|(name, _)| is_valid_id(Source::Nix, name))
        .map(|(name, element)| {
            // /nix/store/HASH-NAME-VERSION, where the version starts with a digit.
            let path = element.store_paths.first().map(|path| base_name(path)).unwrap_or_default();
            let version = path
                .match_indices('-')
                .skip(1)
                .map(|(position, _)| &path[position + 1..])
                .find(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
                .unwrap_or_default();
            (Found::new(&name, &user::printable(version)), element.store_paths)
        })
        .collect())
}

/// Make the scripts and the labels fit to what is installed now.
fn refresh(user: &User, records: &Records) -> Result<()> {
    for (name, shim) in shims::read_all(user) {
        // Our own programs start by default, also if they were installed later.
        if !shim.chosen && user.has(&name) {
            shims::delete(user, &name)?;
        }
    }
    for program in &records.program {
        for target in &program.commands {
            let name = base_name(target);
            // Commands of Nix are in the PATH already.
            if program.source == Source::Nix
                || !shims::is_valid_command(name)
                || user.home.join(".local/bin").join(name).symlink_metadata().is_ok()
                || shims::default_source(user, name).is_some()
            {
                continue;
            }
            let (source, id, target) = (program.source, program.id.clone(), target.clone());
            Shim { source, id, target, chosen: false }.write(user, name)?;
        }
    }
    launcher::refresh(user)
}

/// Do something for each source, and fail at the end if one of them did not work.
fn for_each(
    sources: impl IntoIterator<Item = Source>,
    what: &str,
    mut action: impl FnMut(Source) -> Result<()>,
) -> Result<()> {
    let mut failed = Vec::new();
    for source in sources {
        if let Err(error) = action(source) {
            eprintln!("error: cannot {what} {}: {error:#}", source.label());
            failed.push(source.label());
        }
    }
    ensure!(failed.is_empty(), "this did not work for: {}", failed.join(", "));
    Ok(())
}

/// Download the lists of the other sources.
pub fn sync(root: &Root) -> Result<()> {
    let session = Session::open(root)?;
    let _lock = session.lock()?;
    let lists = List::ALL.into_iter().filter(|list| session.is_ready(list.source()));
    let results = std::thread::scope(|scope| {
        let user = &session.user;
        let threads: Vec<_> =
            lists.map(|list| (list, scope.spawn(move || list.refresh(user)))).collect();
        threads.into_iter().map(|(list, thread)| (list, thread.join())).collect::<Vec<_>>()
    });
    for (list, result) in results {
        match result {
            Ok(Ok(Some(count))) => println!("Synced {count} packages of {}", list.label()),
            Ok(Ok(None)) => println!("{} has nothing new", list.label()),
            // The old list still works, and the next time can be better.
            Ok(Err(error)) => eprintln!("warning: no new list of {}: {error:#}", list.label()),
            Err(_) => eprintln!("warning: no new list of {}", list.label()),
        }
    }
    Ok(())
}

pub fn search(root: &Root, query: &str) -> Result<()> {
    let spec = Spec::parse(query)?;
    if spec.source.is_none_or(|source| source == Source::Xyncos) {
        crate::repo::search(root, &spec.id)?;
    }
    if !root.is_live() || is_superuser() || spec.source == Some(Source::Xyncos) {
        return Ok(());
    }
    let session = Session::open(root)?;
    let limit = if spec.source.is_some() { usize::MAX } else { SEARCH_LIMIT };
    let mut missing = false;
    for list in List::ALL {
        let source = list.source();
        if spec.source.is_some_and(|wanted| wanted != source) || !session.is_ready(source) {
            continue;
        }
        let Some(items) = list.load(&session.user)? else {
            missing = true;
            continue;
        };
        let found = catalog::search(&items, &spec.id);
        for item in found.iter().take(limit) {
            let name =
                if item.name == item.id { String::new() } else { format!(" ({})", item.name) };
            println!(
                "[{}] {}{name} {}\n    {}",
                list.label(),
                item.id,
                item.version,
                item.description
            );
        }
        if found.len() > limit {
            let more = found.len() - limit;
            println!("    ... and {more} more: xps search {}:{}", source.key(), spec.id);
        }
    }
    if missing {
        eprintln!("Some sources have no list yet. Get them with: xps sync");
    }
    Ok(())
}

/// Details of something from another source.
pub fn info(root: &Root, source: Source, id: &str) -> Result<()> {
    let session = Session::open(root)?;
    for list in List::ALL.into_iter().filter(|list| list.source() == source) {
        let items = list.load(&session.user)?.unwrap_or_default();
        if let Some(item) = items.iter().find(|item| item.id == id) {
            let installed = session.installed(source)?;
            let installed = installed.iter().find(|found| found.id == nix_name(source, id));
            println!("Name:         {}", item.name);
            println!("Source:       {}", list.label());
            println!("Version:      {}", item.version);
            println!("Installed:    {}", installed.map_or("no", |found| &found.version));
            println!("Description:  {}", item.description);
            println!("Install with: xps install {}:{id}", source.key());
            return Ok(());
        }
    }
    bail!("{} has no {id}, or there is no list of it yet: xps sync", source.label())
}

/// Install something with a prefix, as the user.
pub fn install(root: &Root, specs: &[Spec]) -> Result<()> {
    let session = Session::open(root)?;
    let _lock = session.lock()?;
    for spec in specs {
        let source = spec.other().context("not from another source")?;
        session.install(source, &spec.id, &mut |question| ask(question))?;
    }
    Ok(())
}

/// Show where a program exists that we do not have, and let the user choose.
pub fn choose(root: &Root, name: &str) -> Result<()> {
    let session = Session::open(root)?;
    let _lock = session.lock()?;
    let found = candidates(&session, name)?;
    if found.is_empty() {
        bail!(
            "there is no package {name} in any source. Try: xps sync, and then: xps search {name}"
        );
    }
    let (source, id) = pick(name, &found, &mut |question| ask(question))?;
    session.install(source, &id, &mut |question| ask(question))
}

fn candidates(session: &Session, name: &str) -> Result<Vec<(List, Item)>> {
    let names = session.group(&Spec { source: None, id: name.to_owned() })?;
    let mut result = Vec::new();
    for list in List::ALL {
        let source = list.source();
        if !session.is_ready(source) {
            continue;
        }
        let items = list.load(&session.user)?.unwrap_or_default();
        let wanted = names.get(&source).map_or(name, String::as_str);
        result.extend(
            items
                .into_iter()
                .filter(|item| {
                    item.id == wanted
                        || (source == Source::Flathub && item.name.eq_ignore_ascii_case(name))
                })
                .map(|item| (list, item)),
        );
    }
    Ok(result)
}

fn pick(name: &str, found: &[(List, Item)], ask: &mut Ask) -> Result<(Source, String)> {
    println!("xyncOS has no package {name}, but other sources have it:\n");
    for (n, (list, item)) in found.iter().enumerate() {
        let label = format!("[{}]", list.label());
        println!("  {}) {label:<10} {} {}", n + 1, item.id, item.version);
        println!("     {:<10} {}", "", item.description);
    }
    let answer = ask(&format!("\nWhich one? [1-{}, or nothing to stop]", found.len()))?;
    let choice = answer.parse::<usize>().ok().and_then(|n| found.get(n.checked_sub(1)?));
    let Some((list, item)) = choice else {
        let (list, item) = &found[0];
        let example = format!("xps install {}:{}", list.source().key(), item.id);
        bail!("nothing was installed. You can also name the source, for example: {example}");
    };
    Ok((list.source(), item.id.clone()))
}

pub fn remove(root: &Root, specs: &[Spec]) -> Result<()> {
    let session = Session::open(root)?;
    let _lock = session.lock()?;
    for spec in specs {
        session.remove(spec.other().context("not from another source")?, &spec.id)?;
    }
    Ok(())
}

/// Say which prefix is needed for something that is not our package.
pub fn explain_removal(root: &Root, name: &str) -> Result<()> {
    let session = Session::open(root)?;
    let names = session.group(&Spec { source: None, id: name.to_owned() })?;
    let mut found = Vec::new();
    for (source, id) in names {
        if source != Source::Xyncos
            && session.try_installed(source).iter().any(|found| found.id == id)
        {
            found.push(format!("xps remove {}:{id}", source.key()));
        }
    }
    ensure!(!found.is_empty(), "{name} is not installed");
    bail!("{name} is not from xyncOS, so its source is needed:\n  {}", found.join("\n  "))
}

/// Upgrade the programs of all other sources.
pub fn upgrade(root: &Root) -> Result<()> {
    let session = Session::open(root)?;
    let _lock = session.lock()?;
    let sources = Source::OTHERS
        .into_iter()
        .filter(|source| session.is_ready(*source) && session.is_used(*source));
    let result = for_each(sources, "upgrade", |source| {
        println!("Upgrading what is from {}", source.label());
        session.upgrade(source)
    });
    // New versions can have other commands.
    let mut records = Records::load(&session.user)?;
    for program in &mut records.program {
        if session.is_ready(program.source)
            && let Ok(new) = session.inspect(program.source, &program.id)
        {
            *program = new;
        }
    }
    records.save(&session.user)?;
    refresh(&session.user, &records)?;
    result
}

/// After our own packages changed, for the user who did that.
pub fn refresh_user(root: &Root) -> Result<()> {
    let session = Session::open(root)?;
    let _lock = session.lock()?;
    refresh(&session.user, &Records::load(&session.user)?)
}

/// List everything that is installed.
pub fn list_all(root: &Root) -> Result<()> {
    if !root.is_live() || is_superuser() {
        for (name, record) in db::load_all(root)? {
            println!("[xyncOS] {name} {}", record.metadata.package.full_version());
        }
        return Ok(());
    }
    let session = Session::open(root)?;
    let records = Records::load(&session.user)?;
    for source in Source::ALL {
        let came_along = match source {
            Source::Arch | Source::Debian => boxes::came_along(&session.user, source),
            _ => HashSet::new(),
        };
        for found in session.try_installed(source) {
            if !came_along.contains(&found.id) || records.get(source, &found.id).is_some() {
                println!("[{}] {} {}", source.label(), found.id, found.version);
            }
        }
    }
    Ok(())
}

/// One line of `xps list PACKAGE`.
#[derive(Debug, PartialEq)]
struct Row {
    source: Source,
    id: String,
    state: State,
    is_default: bool,
}

#[derive(Debug, PartialEq)]
enum State {
    Installed(String),
    Available(String),
    Missing,
    /// There is no list yet.
    Unknown,
    /// The tools are not there.
    Off,
}

fn table(name: &str, rows: &[Row]) -> String {
    let width = rows.iter().map(|row| row.id.len()).max().unwrap_or(0);
    let mut result = format!("Sources of {name}:\n\n");
    for row in rows {
        let (state, version) = match &row.state {
            State::Installed(version) => ("Installed", version.as_str()),
            State::Available(version) => ("Not installed", version.as_str()),
            State::Missing => ("Not available", ""),
            State::Unknown => ("Not installed", "(no list yet: xps sync)"),
            State::Off => ("Not set up", ""),
        };
        let mark = if row.is_default { "  <- starts by default" } else { "" };
        let label = format!("[{}]", row.source.label());
        let line = format!("{label:<9}  {:<width$}  {state:<13}  {version}{mark}", row.id);
        result += line.trim_end();
        result.push('\n');
    }
    result
}

/// Compare what all sources have of one program.
pub fn list_one(root: &Root, name: &str) -> Result<()> {
    let spec = Spec::parse(name)?;
    let session = Session::open(root)?;
    let records = Records::load(&session.user)?;
    let names = session.group(&spec)?;
    let mut rows = Vec::new();
    for source in Source::ALL {
        let Some(id) = names.get(&source) else {
            let state = if session.is_ready(source) { State::Missing } else { State::Off };
            rows.push(Row { source, id: "-".to_owned(), state, is_default: false });
            continue;
        };
        let local = nix_name(source, id);
        let installed = session.try_installed(source).into_iter().find(|found| found.id == local);
        let state = if let Some(found) = installed {
            State::Installed(found.version)
        } else if !session.is_ready(source) {
            State::Off
        } else {
            available(&session, source, id)?
        };
        let mut is_default = false;
        if matches!(state, State::Installed(_))
            && let Ok(program) = session.program(&records, source, local)
            && let Some(command) = program.main_command()
        {
            let name = base_name(command);
            is_default = shims::default_source(&session.user, name) == Some(source);
        }
        let id = if state == State::Missing { "-".to_owned() } else { id.clone() };
        rows.push(Row { source, id, state, is_default });
    }
    print!("{}", table(&spec.id, &rows));
    Ok(())
}

fn available(session: &Session, source: Source, id: &str) -> Result<State> {
    if source == Source::Xyncos {
        let entry = session.repo.packages.get(id);
        return Ok(entry.map_or(State::Missing, |entry| {
            State::Available(format!("{}-{}", entry.version, entry.release))
        }));
    }
    let mut state = State::Missing;
    for list in List::ALL.into_iter().filter(|list| list.source() == source) {
        let Some(items) = list.load(&session.user)? else {
            state = State::Unknown;
            continue;
        };
        if let Some(item) = items.into_iter().find(|item| item.id == id) {
            let note = if list == List::Aur { " (AUR)" } else { "" };
            return Ok(State::Available(item.version + note));
        }
    }
    Ok(state)
}

/// Choose which source starts if the user types a command.
pub fn set_default(root: &Root, name: &str, source: &str) -> Result<()> {
    let source = Source::parse(source).with_context(|| {
        format!("unknown source {source:?}. There are: {}", Source::ALL.map(Source::key).join(", "))
    })?;
    let session = Session::open(root)?;
    let _lock = session.lock()?;
    let spec = Spec::parse(name)?;
    let names = session.group(&spec)?;
    let id = names.get(&source).with_context(|| format!("{} has no {name}", source.label()))?;
    let id = nix_name(source, id);
    ensure!(
        session.installed(source)?.iter().any(|found| found.id == id),
        "{id} is not installed from {0}. Install it first: xps install {1}{id}",
        source.label(),
        if source == Source::Xyncos { String::new() } else { format!("{}:", source.key()) }
    );
    let records = Records::load(&session.user)?;
    let program = session.program(&records, source, id)?;
    ensure!(!program.commands.is_empty(), "{id} has no commands");
    // Commands that only the previous choice has start automatically again, if nothing else does.
    for (command, shim) in shims::read_all(&session.user) {
        if names.get(&shim.source).is_some_and(|id| nix_name(shim.source, id) == shim.id) {
            shims::delete(&session.user, &command)?;
        }
    }
    for target in &program.commands {
        let name = base_name(target);
        if source == Source::Xyncos {
            shims::delete(&session.user, name)?;
        } else {
            let (id, target) = (id.to_owned(), target.clone());
            Shim { source, id, target, chosen: true }.write(&session.user, name)?;
        }
    }
    refresh(&session.user, &records)?;
    let commands: Vec<&str> = program.commands.iter().map(|path| base_name(path)).collect();
    let commands = match &commands[..] {
        [first, second, third, _, rest @ ..] => {
            format!("{first}, {second}, {third} and {} more", rest.len() + 1)
        }
        all => all.join(", "),
    };
    println!("From now on, the one from {} starts for you: {commands}", source.label());
    println!("Scripts of the system still use the programs of xyncOS.");
    // Shells remember where they found a command.
    println!("In terminals that are open already, type this first: hash -r");
    Ok(())
}

/// Start the program of a source, whatever the default is. Only returns if that fails.
pub fn run(root: &Root, name: &str, args: &[String]) -> Result<()> {
    let spec = Spec::parse(name)?;
    let source = spec
        .source
        .with_context(|| format!("name the source too, for example: xps run arch:{name}"))?;
    let session = Session::open(root)?;
    session.check_ready(source)?;
    let id = match source {
        Source::Flathub => session.local_id(source, &spec.id, &session.installed(source)?)?,
        _ => nix_name(source, &spec.id).to_owned(),
    };
    let user = &session.user;
    if source == Source::Flathub {
        let mut command = user.command("flatpak");
        return Err(command.args(["run", "--user", &id]).args(args).exec())
            .context("cannot run flatpak");
    }
    let records = Records::load(user)?;
    let program = session.program(&records, source, &id);
    let command = match &program {
        Ok(program) => program.main_command().map(str::to_owned),
        Err(_) => None,
    };
    // The name can also be the one of a command.
    let command = command.or_else(|| match source {
        Source::Xyncos => user.has(&id).then(|| id.clone()),
        Source::Nix => user.home.join(".nix-profile/bin").join(&id).exists().then(|| id.clone()),
        _ => boxes::owner(user, source, &id).map(|_| format!("/usr/bin/{id}")),
    });
    let Some(command) = command else {
        let commands = program.map(|program| program.commands).unwrap_or_default();
        ensure!(!commands.is_empty(), "{id} is not installed from {}", source.label());
        let commands: Vec<&str> = commands.iter().map(|path| base_name(path)).collect();
        bail!("{id} has more than one command. Name one of them instead: {}", commands.join(" "));
    };
    let path = match source {
        Source::Xyncos => user.bin.join(command),
        Source::Nix => user.home.join(".nix-profile/bin").join(command),
        _ => return boxes::start(user, source, &command, args),
    };
    Err(std::process::Command::new(&path).args(args).exec())
        .with_context(|| format!("cannot run {}", path.display()))
}

#[cfg(test)]
mod tests;
