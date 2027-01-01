//! The repository index and downloads.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use reqwest::blocking::Client;
use serde::Deserialize;
use tempfile::NamedTempFile;

use crate::db;
use crate::package::{self, Package, PackageInfo};
use crate::root::{self, Root};
use crate::sign;
use crate::sources::Source;

const DEFAULT_REPOSITORY: &str =
    "https://github.com/Vap0r404/xyncOS/releases/download/x86_64_v3-rolling";
const INDEX: &str = "var/lib/xps/sync/repo.toml";
const CACHE: &str = "var/cache/xps";
const MAX_INDEX_SIZE: u64 = 64 << 20;
const MAX_SIGNATURE_SIZE: u64 = 1024;

/// `<root>/etc/xps/xps.conf`. The package has an example with all settings, `xps.conf`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    /// Base URL holding repo.toml, repo.toml.sig and the packages.
    repository: String,
    /// How many snapshots pruning leaves.
    pub keep_snapshots: NonZeroUsize,
    /// Whether to prune after each transaction.
    pub auto_prune: bool,
    /// Where else `xps` looks for programs.
    pub sources: Vec<Source>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            repository: DEFAULT_REPOSITORY.to_owned(),
            keep_snapshots: const { NonZeroUsize::new(10).unwrap() },
            auto_prune: true,
            sources: Source::OTHERS.to_vec(),
        }
    }
}

impl Config {
    pub fn load(root: &Root) -> Result<Self> {
        let path = root.resolve("etc/xps/xps.conf")?;
        let Some(text) = root::read_optional(&path)? else { return Ok(Self::default()) };
        toml::from_str(&text).with_context(|| format!("invalid {}", path.display()))
    }
}

/// The parsed repo.toml.
#[derive(Default, Deserialize)]
pub struct Repo {
    pub packages: BTreeMap<String, Entry>,
}

#[derive(Deserialize)]
pub struct Entry {
    pub version: String,
    pub release: u64,
    pub description: String,
    pub license: String,
    pub depends: Vec<String>,
    pub filename: String,
    pub size: u64,
    pub sha256: String,
}

impl Entry {
    pub fn is_newer_than(&self, installed: &PackageInfo) -> bool {
        crate::version::compare(&self.version, &installed.version)
            .then(self.release.cmp(&installed.release))
            .is_gt()
    }
}

impl Repo {
    pub fn load(root: &Root) -> Result<Self> {
        let text = root::read_optional(&root.resolve(INDEX)?)?
            .context("no repository index, run `xps sync` first")?;
        Self::parse(&text)
    }

    /// Like `load`, but without an index there are just no packages.
    pub fn load_optional(root: &Root) -> Result<Self> {
        match root::read_optional(&root.resolve(INDEX)?)? {
            Some(text) => Self::parse(&text),
            None => Ok(Self::default()),
        }
    }

    /// Add a package from a file, or replace the one of the repository. The cache gets a copy,
    /// which nobody can change between the check and the installation.
    pub fn add_file(&mut self, root: &Root, file: &Path) -> Result<String> {
        let show = file.display();
        ensure!(
            file.metadata().with_context(|| format!("cannot open {show}"))?.is_file(),
            "{show} is not a file"
        );
        let cache = root.create_dir(CACHE, 0o755)?;
        let mut copy = NamedTempFile::new_in(&cache)?;
        io::copy(&mut File::open(file)?, &mut copy)
            .with_context(|| format!("cannot copy {show}"))?;

        let signature = file.with_added_extension("sig");
        match root::read_optional(&signature)? {
            Some(signature) => {
                sign::verify(&fs::read(copy.path())?, &signature, &sign::trusted_keys(root)?)
                    .with_context(|| {
                        format!("SECURITY: {show} has a signature that is not valid")
                    })?;
                println!("{show} has a valid signature");
            }
            None => eprintln!("warning: {show} is not signed, so only its contents were checked"),
        }

        let info = Package::open(copy.path())
            .with_context(|| format!("cannot use {show}"))?
            .metadata
            .package;
        ensure!(package::is_valid_name(&info.version), "{show} has an invalid version");
        let entry = Entry {
            filename: info.filename(),
            size: copy.as_file().metadata()?.len(),
            sha256: package::file_sha256(copy.path())?,
            version: info.version,
            release: info.release,
            description: info.description,
            license: info.license,
            depends: info.depends,
        };
        copy.persist(cache.join(&entry.filename))?;
        self.packages.insert(info.name.clone(), entry);
        Ok(info.name)
    }

    fn parse(text: &str) -> Result<Self> {
        let repo: Self = toml::from_str(text).context("invalid repository index")?;
        for (name, entry) in &repo.packages {
            // Both end up in paths under the root.
            ensure!(package::is_valid_name(name), "invalid package name {name:?} in the index");
            ensure!(
                package::is_valid_name(&entry.filename),
                "invalid file name {:?} in the index",
                entry.filename
            );
        }
        Ok(repo)
    }

    pub fn get(&self, name: &str) -> Result<&Entry> {
        self.packages.get(name).with_context(|| format!("package {name} is not in the repository"))
    }
}

fn client() -> Result<Client> {
    Ok(Client::builder()
        .https_only(true)
        .user_agent(concat!("xps/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(3600))
        .build()?)
}

/// Download any file. The caller has to check it.
pub fn download(url: &str, output: &Path) -> Result<()> {
    let mut response = client()?.get(url).send()?.error_for_status()?;
    io::copy(&mut response, &mut File::create(output)?)
        .with_context(|| format!("cannot download {url}"))?;
    Ok(())
}

/// The version of a file on a server, or nothing if the server does not say.
pub fn etag(url: &str) -> Result<String> {
    let response = client()?.head(url).send()?.error_for_status()?;
    let tag = response.headers().get(reqwest::header::ETAG).and_then(|tag| tag.to_str().ok());
    Ok(tag.unwrap_or_default().to_owned())
}

/// Read a file from a server. The caller has to check it, and to stop reading at some point.
pub fn open(url: &str) -> Result<impl Read + use<>> {
    println!("Fetching {url}");
    Ok(client()?.get(url).send()?.error_for_status()?)
}

/// Whether the server said that there is no such file, so that trying again is useless.
pub fn is_missing(error: &anyhow::Error) -> bool {
    let status = error.downcast_ref::<reqwest::Error>().and_then(reqwest::Error::status);
    status.is_some_and(|status| matches!(status.as_u16(), 403 | 404 | 410))
}

/// Fetches files from the configured repository.
pub struct Fetcher {
    base: String,
    client: Client,
}

impl Fetcher {
    pub fn new(root: &Root) -> Result<Self> {
        let base = Config::load(root)?.repository.trim_end_matches('/').to_owned();
        ensure!(
            base.starts_with("https://") || base.starts_with("file:///"),
            "the repository must be an https:// or file:/// URL, not {base}"
        );
        Ok(Self { base, client: client()? })
    }

    fn open(&self, name: &str) -> Result<Box<dyn Read>> {
        let url = format!("{}/{name}", self.base);
        println!("Fetching {url}");
        if let Some(directory) = self.base.strip_prefix("file://") {
            let path = Path::new(directory).join(name);
            let file =
                File::open(&path).with_context(|| format!("cannot open {}", path.display()))?;
            return Ok(Box::new(file));
        }
        Ok(Box::new(self.client.get(url).send()?.error_for_status()?))
    }

    fn text(&self, name: &str, limit: u64) -> Result<String> {
        let mut text = String::new();
        self.open(name)?
            .take(limit)
            .read_to_string(&mut text)
            .with_context(|| format!("cannot download {name}"))?;
        Ok(text)
    }

    /// Download the signature of the index, and check it.
    fn verify(&self, root: &Root, index: &str) -> Result<()> {
        let keys = sign::trusted_keys(root)?;
        let signature = self
            .text("repo.toml.sig", MAX_SIGNATURE_SIZE)
            .context("there is no signature that can be read")?;
        sign::verify(index.as_bytes(), &signature, &keys)
    }

    /// Download a package into the cache and verify it, unless a verified copy is
    /// there already.
    pub fn package(&self, root: &Root, entry: &Entry) -> Result<PathBuf> {
        let path = root.create_dir(CACHE, 0o755)?.join(&entry.filename);
        if path.is_file() && package::file_sha256(&path)? == entry.sha256 {
            return Ok(path);
        }
        let partial = path.with_added_extension("part");
        // Read one byte past the expected size, enough to notice a longer file.
        let mut body = self.open(&entry.filename)?.take(entry.size + 1);
        io::copy(&mut body, &mut File::create(&partial)?)
            .with_context(|| format!("cannot download {}", entry.filename))?;
        let actual = package::file_sha256(&partial)?;
        if actual != entry.sha256 {
            fs::remove_file(&partial)?;
            bail!(
                "checksum mismatch for {}: expected {}, got {actual}\n\
                 If the repository changed since the last sync, run `xps sync` and try again.",
                entry.filename,
                entry.sha256
            );
        }
        fs::rename(&partial, &path)?;
        Ok(path)
    }
}

pub fn sync(root: &Root) -> Result<()> {
    let _lock = db::lock(root)?;
    let fetcher = Fetcher::new(root)?;
    // Without a connection it already fails here, which is not a security problem.
    let text = fetcher.text("repo.toml", MAX_INDEX_SIZE)?;
    fetcher.verify(root, &text).context(
        "SECURITY: cannot verify the repository index, so it was not used and nothing was changed.\n\
         If the repository is being updated at this moment, try again in a minute",
    )?;
    // Only look at the contents once they are known to be genuine.
    let repo = Repo::parse(&text)?;
    root.create_dir("var/lib/xps/sync", 0o755)?;
    root::write_atomic(&root.resolve(INDEX)?, &text)?;
    println!("Synced {} packages", repo.packages.len());
    Ok(())
}

pub fn search(root: &Root, query: &str) -> Result<()> {
    let query = query.to_lowercase();
    let installed = db::load_all(root)?;
    for (name, entry) in &Repo::load(root)?.packages {
        if !name.to_lowercase().contains(&query)
            && !entry.description.to_lowercase().contains(&query)
        {
            continue;
        }
        let mark = if installed.contains_key(name) { " [installed]" } else { "" };
        println!(
            "[xyncOS] {name} {}-{}{mark}\n    {}",
            entry.version, entry.release, entry.description
        );
    }
    Ok(())
}

pub fn info(root: &Root, name: &str) -> Result<()> {
    let repo = Repo::load(root)?;
    let entry = repo.get(name)?;
    let installed = match db::load_all(root)?.get(name) {
        Some(record) => record.metadata.package.full_version(),
        None => "no".to_owned(),
    };
    println!("Name:         {name}");
    println!("Version:      {}-{}", entry.version, entry.release);
    println!("Installed:    {installed}");
    println!("Description:  {}", entry.description);
    println!("License:      {}", entry.license);
    println!("Depends on:   {}", entry.depends.join(" "));
    println!("Package size: {} bytes", entry.size);
    println!("SHA-256:      {}", entry.sha256);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_names_that_escape_the_root() {
        let index = |name: &str, filename: &str| {
            format!(
                "[packages.\"{name}\"]\nversion = \"1\"\nrelease = 1\ndescription = \"\"\nlicense = \"\"\n\
                 depends = []\nfilename = \"{filename}\"\nsize = 1\nsha256 = \"\"\n"
            )
        };
        assert!(Repo::parse(&index("a", "a.xps")).is_ok());
        assert!(Repo::parse(&index("../a", "a.xps")).is_err());
        assert!(Repo::parse(&index("a", "../../etc/passwd")).is_err());
    }
}
