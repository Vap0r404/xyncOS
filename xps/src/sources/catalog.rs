//! The lists of what the other sources have. `xps sync` makes them for the user, and searching
//! only reads them. Nothing in them is trusted: the tools of a source check what they install.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};

use super::user::{User, printable};
use super::{Source, is_valid_id};
use crate::repo;

const ARCH: &str = "https://geo.mirror.pkgbuild.com";
const AUR: &str = "https://aur.archlinux.org/packages-meta-v1.json.gz";
const DEBIAN: &str = "https://deb.debian.org/debian/dists/stable/main/binary-amd64/Packages.gz";
/// The same version of nixpkgs that Nix uses for `nixpkgs#NAME`.
const NIX: &str = "https://channels.nixos.org/nixpkgs-unstable/packages.json.br";
/// More than any list has after it is unpacked.
const MAX_SIZE: u64 = 2 << 30;
const MAX_TEXT: usize = 300;

/// A program or package that a source has.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    /// What its tool calls it.
    pub id: String,
    /// What people call it. Only for Flathub this is something else.
    pub name: String,
    pub version: String,
    pub description: String,
    /// For the AUR, the repository with the recipe. For Nix, the main command.
    pub extra: String,
}

/// The lists are separate for the two parts of Arch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum List {
    Flathub,
    Arch,
    Aur,
    Debian,
    Nix,
}

impl List {
    pub const ALL: [Self; 5] = [Self::Flathub, Self::Arch, Self::Aur, Self::Debian, Self::Nix];

    pub fn source(self) -> Source {
        match self {
            Self::Flathub => Source::Flathub,
            Self::Arch | Self::Aur => Source::Arch,
            Self::Debian => Source::Debian,
            Self::Nix => Source::Nix,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Aur => "Arch AUR",
            list => list.source().label(),
        }
    }

    fn file_name(self) -> &'static str {
        match self {
            Self::Flathub => "flathub.tsv",
            Self::Arch => "arch.tsv",
            Self::Aur => "aur.tsv",
            Self::Debian => "debian.tsv",
            Self::Nix => "nix.tsv",
        }
    }

    fn path(self, user: &User) -> PathBuf {
        user.cache().join(self.file_name())
    }

    /// Read the list, or return None if there is none yet.
    pub fn load(self, user: &User) -> Result<Option<Vec<Item>>> {
        let path = self.path(user);
        if !path.exists() {
            return Ok(None);
        }
        let text = fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
        let text = String::from_utf8_lossy(&text);
        Ok(Some(text.lines().skip(1).filter_map(read_line).collect()))
    }

    /// The first line says which version of the files on the servers this is.
    fn version(self, user: &User) -> Option<String> {
        let mut line = String::new();
        BufReader::new(File::open(self.path(user)).ok()?).read_line(&mut line).ok()?;
        line.strip_prefix("# ").map(|line| line.trim_end().to_owned())
    }

    /// Download the list again, unless it is still the same. Returns how many items it has.
    pub fn refresh(self, user: &User) -> Result<Option<usize>> {
        let old = self.version(user);
        let mut version = String::new();
        let mut items = Vec::new();
        let mut add = |item: Item| items.push(item);
        match self {
            Self::Flathub => {
                user.output("flatpak", ["update", "--user", "--appstream", "flathub"])?;
                let columns = "--columns=application,name,version,description";
                let list =
                    user.output("flatpak", ["remote-ls", "--user", "--app", columns, "flathub"])?;
                parse_flathub(&list, &mut add);
            }
            Self::Arch => {
                let urls =
                    ["core", "extra"].map(|name| format!("{ARCH}/{name}/os/x86_64/{name}.db"));
                let current = urls.iter().map(|url| repo::etag(url)).collect::<Result<Vec<_>>>()?;
                version = current.join(" ");
                if old.as_ref() == Some(&version) && !version.trim().is_empty() {
                    return Ok(None);
                }
                for url in &urls {
                    parse_arch(unpack(repo::open(url)?)?, &mut add)?;
                }
            }
            Self::Aur | Self::Debian | Self::Nix => {
                let url = match self {
                    Self::Aur => AUR,
                    Self::Debian => DEBIAN,
                    _ => NIX,
                };
                version = repo::etag(url)?;
                if old.as_ref() == Some(&version) && !version.is_empty() {
                    return Ok(None);
                }
                let body = repo::open(url)?;
                match self {
                    Self::Aur => parse_aur(unpack(body)?, &mut add)?,
                    Self::Debian => parse_debian(unpack(body)?, &mut add)?,
                    _ => {
                        let body = brotli_decompressor::Decompressor::new(body, 1 << 16);
                        parse_nix(body.take(MAX_SIZE), &mut add)?;
                    }
                }
            }
        }
        // An empty answer is a mistake somewhere, and the old list is better.
        ensure!(!items.is_empty(), "the list is empty");
        let count = items.len();
        self.save(user, &version, items)?;
        Ok(Some(count))
    }

    pub fn save(self, user: &User, version: &str, items: Vec<Item>) -> Result<()> {
        fs::create_dir_all(user.cache())?;
        let file = tempfile::NamedTempFile::new_in(user.cache())?;
        let mut output = BufWriter::new(file);
        writeln!(output, "# {}", clean(version))?;
        for item in items {
            let fields = [&item.id, &item.name, &item.version, &item.description, &item.extra]
                .map(|s| clean(s));
            writeln!(output, "{}", fields.join("\t"))?;
        }
        output.into_inner().context("cannot write the list")?.persist(self.path(user))?;
        Ok(())
    }
}

/// One line that can be shown, and that is not endless.
fn clean(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    printable(&text.chars().take(MAX_TEXT).collect::<String>())
}

fn read_line(line: &str) -> Option<Item> {
    let fields: Vec<&str> = line.split('\t').collect();
    let [id, name, version, description, extra] = fields[..] else { return None };
    let [id, name, version, description, extra] =
        [id, name, version, description, extra].map(str::to_owned);
    Some(Item { id, name, version, description, extra })
}

/// Unpack what the servers of Arch and Debian send, in either format.
fn unpack(body: impl Read + 'static) -> Result<Box<dyn Read>> {
    let mut body = BufReader::new(body);
    let start = body.fill_buf()?;
    Ok(if start.starts_with(&[0x1f, 0x8b]) {
        Box::new(flate2::read::MultiGzDecoder::new(body).take(MAX_SIZE))
    } else if start.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        Box::new(zstd::Decoder::new(body)?.take(MAX_SIZE))
    } else {
        bail!("the list has an unknown format")
    })
}

fn parse_flathub(text: &str, add: &mut impl FnMut(Item)) {
    for line in text.lines() {
        let mut fields = line.splitn(4, '\t').map(str::trim);
        let id = fields.next().unwrap_or_default().to_owned();
        let name = fields.next().unwrap_or_default().to_owned();
        let version = fields.next().unwrap_or_default().to_owned();
        let description = fields.next().unwrap_or_default().to_owned();
        if is_valid_id(Source::Flathub, &id) && !id.ends_with(".BaseApp") {
            add(Item { id, name, version, description, ..Item::default() });
        }
    }
}

/// The fields of a file `desc`, which has a %NAME% and then its lines.
pub fn arch_fields(text: &str) -> BTreeMap<&str, Vec<&str>> {
    let mut fields = BTreeMap::<&str, Vec<&str>>::new();
    let mut name = "";
    for line in text.lines() {
        match line.strip_prefix('%').and_then(|line| line.strip_suffix('%')) {
            Some(field) => name = field,
            None if line.is_empty() => {}
            None => fields.entry(name).or_default().push(line),
        }
    }
    fields
}

fn parse_arch(list: impl Read, add: &mut impl FnMut(Item)) -> Result<()> {
    for entry in tar::Archive::new(list).entries()? {
        let mut entry = entry?;
        if !entry.path()?.ends_with("desc") {
            continue;
        }
        let mut text = Vec::new();
        entry.by_ref().take(1 << 20).read_to_end(&mut text)?;
        let text = String::from_utf8_lossy(&text);
        let fields = arch_fields(&text);
        let get = |name| fields.get(name).map(|lines| lines.join(" ")).unwrap_or_default();
        let id = get("NAME");
        if is_valid_id(Source::Arch, &id) {
            let (version, description) = (get("VERSION"), get("DESC"));
            add(Item { name: id.clone(), id, version, description, ..Item::default() });
        }
    }
    Ok(())
}

fn parse_aur(list: impl Read, add: &mut impl FnMut(Item)) -> Result<()> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Package {
        name: String,
        package_base: String,
        version: String,
        description: Option<String>,
    }
    let packages: Vec<Package> = serde_json::from_reader(BufReader::new(list))?;
    for package in packages {
        let Package { name: id, package_base: extra, version, description } = package;
        if is_valid_id(Source::Arch, &id) && is_valid_id(Source::Arch, &extra) {
            let description = description.unwrap_or_default();
            add(Item { name: id.clone(), id, version, description, extra });
        }
    }
    Ok(())
}

fn parse_debian(list: impl Read, add: &mut impl FnMut(Item)) -> Result<()> {
    let mut item = Item::default();
    let mut lines = BufReader::new(list).split(b'\n');
    loop {
        let line = lines.next().transpose()?;
        let line = line.as_deref().map(String::from_utf8_lossy);
        match line.as_deref().map(|line| line.split_once(": ").unwrap_or((line, ""))) {
            Some(("Package", value)) => {
                item.id = value.to_owned();
                item.name = value.to_owned();
            }
            Some(("Version", value)) => item.version = value.to_owned(),
            Some(("Description", value)) => item.description = value.to_owned(),
            // An empty line ends a package.
            None | Some(("", _)) => {
                let item = std::mem::take(&mut item);
                if is_valid_id(Source::Debian, &item.id) {
                    add(item);
                }
                if line.is_none() {
                    return Ok(());
                }
            }
            _ => {}
        }
    }
}

/// This list is too large to keep all of it in memory.
fn parse_nix(list: impl Read, add: &mut impl FnMut(Item)) -> Result<()> {
    #[derive(Default, Deserialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Meta {
        description: Option<String>,
        main_program: Option<String>,
    }
    #[derive(Deserialize)]
    struct Package {
        #[serde(default)]
        version: String,
        #[serde(default)]
        meta: Meta,
    }
    struct Packages<'a, F>(&'a mut F);
    impl<'de, F: FnMut(Item)> DeserializeSeed<'de> for Packages<'_, F> {
        type Value = ();
        fn deserialize<D: serde::Deserializer<'de>>(self, from: D) -> Result<(), D::Error> {
            from.deserialize_map(self)
        }
    }
    impl<'de, F: FnMut(Item)> Visitor<'de> for Packages<'_, F> {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("the packages")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
            while let Some((id, package)) = map.next_entry::<String, Package>()? {
                if is_valid_id(Source::Nix, &id) {
                    self.0(Item {
                        name: id.clone(),
                        id,
                        version: package.version,
                        description: package.meta.description.unwrap_or_default(),
                        extra: package.meta.main_program.unwrap_or_default(),
                    });
                }
            }
            Ok(())
        }
    }
    struct File<'a, F>(&'a mut F);
    impl<'de, F: FnMut(Item)> Visitor<'de> for File<'_, F> {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("the list of packages")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
            while let Some(key) = map.next_key::<String>()? {
                if key == "packages" {
                    map.next_value_seed(Packages(&mut *self.0))?;
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(())
        }
    }
    let mut json = serde_json::Deserializer::from_reader(BufReader::new(list));
    serde::Deserializer::deserialize_map(&mut json, File(add))?;
    Ok(())
}

/// How well an item fits, the best first. None if it does not.
fn rank(item: &Item, query: &str) -> Option<(u8, usize)> {
    let (id, name) = (item.id.to_lowercase(), item.name.to_lowercase());
    let class = if id == query || name == query {
        0
    } else if id.starts_with(query) || name.starts_with(query) {
        1
    } else if id.contains(query) || name.contains(query) {
        2
    } else if item.description.to_lowercase().contains(query) {
        3
    } else {
        return None;
    };
    Some((class, id.len()))
}

/// What contains the text, the best first.
pub fn search<'a>(items: &'a [Item], query: &str) -> Vec<&'a Item> {
    let query = query.to_lowercase();
    let mut found: Vec<_> =
        items.iter().filter_map(|item| Some((rank(item, &query)?, item))).collect();
    found.sort_by(|a, b| (a.0, &a.1.id).cmp(&(b.0, &b.1.id)));
    found.into_iter().map(|(_, item)| item).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(parse: impl FnOnce(&mut dyn FnMut(Item))) -> Vec<Item> {
        let mut items = Vec::new();
        parse(&mut |item| items.push(item));
        items
    }

    fn item(id: &str, name: &str, version: &str, description: &str, extra: &str) -> Item {
        let [id, name, version, description, extra] =
            [id, name, version, description, extra].map(str::to_owned);
        Item { id, name, version, description, extra }
    }

    #[test]
    fn reads_every_list() {
        let text = "org.gnome.Calculator\tCalculator\t51.1\tAdds numbers\n\
                    org.mozilla.firefox.BaseApp\tbase\n--evil\tx\t1\ty\n";
        let found = collect(|add| parse_flathub(text, &mut |item| add(item)));
        assert_eq!(found, [item("org.gnome.Calculator", "Calculator", "51.1", "Adds numbers", "")]);

        let mut archive = tar::Builder::new(Vec::new());
        for (path, data) in [
            ("git-2-1/desc", "%NAME%\ngit\n\n%VERSION%\n2-1\n\n%DESC%\nVersions\n"),
            ("git-2-1/files", "%NAME%\nwrong\n"),
            ("bad-2-1/desc", "%NAME%\n-Rf\n"),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            archive.append_data(&mut header, path, data.as_bytes()).unwrap();
        }
        let data = zstd::encode_all(&*archive.into_inner().unwrap(), 1).unwrap();
        let data = unpack(std::io::Cursor::new(data)).unwrap();
        let found = collect(|add| parse_arch(data, &mut |item| add(item)).unwrap());
        assert_eq!(found, [item("git", "git", "2-1", "Versions", "")]);

        let text = r#"[{"ID":1,"Name":"yay-bin","PackageBase":"yay","Version":"1-1",
                        "Description":null,"URL":"x"}]"#;
        let found = collect(|add| parse_aur(text.as_bytes(), &mut |item| add(item)).unwrap());
        assert_eq!(found, [item("yay-bin", "yay-bin", "1-1", "", "yay")]);

        let text = "Package: git\nVersion: 1:2.47-1\nDescription: fast: version control\n\n\
                    Package: bad name\nVersion: 1\n\nPackage: hello\nVersion: 2.10\n";
        let found = collect(|add| parse_debian(text.as_bytes(), &mut |item| add(item)).unwrap());
        assert_eq!(found[0], item("git", "git", "1:2.47-1", "fast: version control", ""));
        assert_eq!((found.len(), found[1].id.as_str()), (2, "hello"));

        let text = r#"{"version":2,"packages":{"ripgrep":{"meta":{"description":"Search",
            "mainProgram":"rg","license":[1]},"name":"ripgrep-15","version":"15"},
            "a b":{"version":"1"},"old":{"pname":"old"}}}"#;
        let found = collect(|add| parse_nix(text.as_bytes(), &mut |item| add(item)).unwrap());
        assert_eq!(found[0], item("ripgrep", "ripgrep", "15", "Search", "rg"));
        assert_eq!((found.len(), found[1].id.as_str()), (2, "old"));
    }

    #[test]
    fn keeps_lists_in_the_cache() {
        let home = tempfile::tempdir().unwrap();
        let user = User { home: home.path().into(), bin: "/usr/bin".into(), nix: "/nix".into() };
        assert_eq!(List::Nix.load(&user).unwrap(), None);
        let evil = item("x", "x\ty", "1", "a\u{1b}[31m\nb", "");
        List::Nix.save(&user, "\"tag\"", vec![evil]).unwrap();
        let expected = item("x", "x y", "1", "a\\u{1b}[31m b", "");
        assert_eq!(List::Nix.load(&user).unwrap(), Some(vec![expected]));
        assert_eq!(List::Nix.version(&user).unwrap(), "\"tag\"");
    }

    #[test]
    fn shows_the_best_first() {
        let items = ["lazygit", "git", "gitui", "tig"]
            .map(|id| item(id, id, "1", if id == "tig" { "A Git browser" } else { "" }, ""));
        let found: Vec<&str> = search(&items, "GIT").iter().map(|item| item.id.as_str()).collect();
        assert_eq!(found, ["git", "gitui", "lazygit", "tig"]);
        assert!(search(&items, "nothing").is_empty());
    }
}
