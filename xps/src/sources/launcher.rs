//! The entries of programs in the launcher. If two sources have the same program, the ones that
//! are not ours get a label, such as "Firefox (Arch)".

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;

use super::Source;
use super::user::{User, write_file};

/// In files that Distrobox exported for xps.
const SOURCE: &str = "X-Xps-Source";
/// In copies that only exist for the label.
const COPY: &str = "X-Xps-Copy";

struct Entry {
    source: Source,
    /// The file name.
    id: String,
    path: PathBuf,
    text: String,
}

/// The lines of the main group.
fn main_group(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .skip_while(|line| line.trim_end() != "[Desktop Entry]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
}

fn value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    main_group(text).find_map(|line| {
        let (name, value) = line.split_once('=')?;
        (name.trim() == key).then_some(value.trim())
    })
}

fn is_visible(text: &str) -> bool {
    value(text, "NoDisplay") != Some("true") && value(text, "Hidden") != Some("true")
}

fn suffix(source: Source) -> String {
    format!(" ({})", source.label())
}

/// Add the label to the name, in all languages, or remove it. Names of actions stay the same.
pub fn set_label(text: &str, source: Source, labelled: bool) -> String {
    let suffix = suffix(source);
    edit(text, |key, value| {
        if key != "Name" && !key.starts_with("Name[") {
            return Some(value.to_owned());
        }
        let name = value.strip_suffix(&suffix).unwrap_or(value);
        Some(if labelled { format!("{name}{suffix}") } else { name.to_owned() })
    })
}

/// Change the values in the main group, or remove lines.
fn edit(text: &str, change: impl Fn(&str, &str) -> Option<String>) -> String {
    let (mut inside, mut result) = (false, String::with_capacity(text.len() + 64));
    for line in text.lines() {
        if line.starts_with('[') {
            inside = line.trim_end() == "[Desktop Entry]";
        } else if inside
            && !line.starts_with('#')
            && let Some((key, value)) = line.split_once('=')
        {
            if let Some(value) = change(key.trim(), value.trim()) {
                result += &format!("{}={value}\n", key.trim());
            }
            continue;
        }
        result += line;
        result.push('\n');
    }
    result
}

fn add_line(text: &str, key: &str, value: &str) -> String {
    text.replacen("[Desktop Entry]\n", &format!("[Desktop Entry]\n{key}={value}\n"), 1)
}

fn applications(user: &User) -> PathBuf {
    user.home.join(".local/share/applications")
}

fn read_directory(path: &Path) -> Vec<(String, PathBuf, String)> {
    let Ok(entries) = fs::read_dir(path) else { return Vec::new() };
    let mut files: Vec<_> = entries
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let id = path.file_name()?.to_str()?.to_owned();
            // The format says that it is UTF-8.
            let text = id.ends_with(".desktop").then(|| fs::read_to_string(&path).ok())??;
            Some((id, path, text))
        })
        .collect();
    files.sort();
    files
}

/// Where the launcher finds the entries of a source that are not in the user's own directory.
fn directories(user: &User) -> [(Source, PathBuf); 3] {
    [
        (Source::Xyncos, user.bin.with_file_name("share/applications")),
        (Source::Flathub, user.home.join(".local/share/flatpak/exports/share/applications")),
        (Source::Nix, user.home.join(".nix-profile/share/applications")),
    ]
}

/// Mark an entry that Distrobox just exported, so that xps knows where it is from.
pub fn adopt(user: &User, source: Source, file: &str) -> Result<()> {
    let path = applications(user).join(file);
    let text = fs::read_to_string(&path)?;
    if value(&text, SOURCE).is_none() {
        write_file(&path, &add_line(&text, SOURCE, source.key()))?;
    }
    Ok(())
}

/// Give a label to entries that are there from more than one source, and remove labels that are
/// not needed anymore.
pub fn refresh(user: &User) -> Result<()> {
    let own = read_directory(&applications(user));
    let mut entries = Vec::new();
    for (source, directory) in directories(user) {
        entries.extend(read_directory(&directory).into_iter().map(|(id, path, text)| Entry {
            source,
            id,
            path,
            text,
        }));
    }
    for (id, path, text) in &own {
        if let Some(source) = value(text, SOURCE).and_then(Source::parse) {
            let (id, path, text) = (id.clone(), path.clone(), text.clone());
            entries.push(Entry { source, id, path, text });
        }
    }
    entries.retain(|entry| is_visible(&entry.text));

    let mut sources = BTreeMap::<String, BTreeSet<Source>>::new();
    let mut ids = BTreeMap::<&str, usize>::new();
    let plain_name = |entry: &Entry| {
        let name = value(&entry.text, "Name").unwrap_or_default();
        name.strip_suffix(&suffix(entry.source)).unwrap_or(name).to_lowercase()
    };
    for entry in &entries {
        sources.entry(plain_name(entry)).or_default().insert(entry.source);
        *ids.entry(&entry.id).or_default() += 1;
    }

    // What should be in the user's directory because of the labels.
    let mut wanted = BTreeMap::new();
    for entry in &entries {
        let twice = sources[&plain_name(entry)].len() > 1;
        if matches!(entry.source, Source::Arch | Source::Debian) {
            let text = set_label(&entry.text, entry.source, twice);
            if text != entry.text {
                write_file(&entry.path, &text)?;
            }
            continue;
        }
        // Of two files with the same name, the launcher only shows one.
        let hidden = ids[entry.id.as_str()] > 1;
        if !twice && !hidden {
            continue;
        }
        let (file, mut text) = match entry.source {
            Source::Xyncos if !hidden => continue,
            Source::Xyncos => (entry.id.clone(), entry.text.clone()),
            source => {
                let text = set_label(&entry.text, source, true);
                let prefix = if hidden { format!("{}-", source.key()) } else { String::new() };
                (format!("{prefix}{}", entry.id), text)
            }
        };
        text = edit(&text, |key, value| match key {
            // The name of the file has to be the one on the bus.
            "DBusActivatable" if hidden && entry.source != Source::Xyncos => None,
            _ => Some(value.to_owned()),
        });
        if entry.source == Source::Nix {
            text = start_with_nix(user, &text);
        }
        wanted.insert(file, add_line(&text, COPY, entry.source.key()));
    }

    for (id, path, text) in &own {
        if value(text, COPY).is_some() && !wanted.contains_key(id) {
            fs::remove_file(path)?;
        }
    }
    for (id, text) in wanted {
        match own.iter().find(|(other, ..)| *other == id) {
            // The user has an own version of it.
            Some((_, _, old)) if value(old, COPY).is_none() => {}
            Some((_, _, old)) if *old == text => {}
            _ => write_file(&applications(user).join(id), &text)?,
        }
    }
    Ok(())
}

/// Entries of Nix often have only the name of the command, which can start another one.
fn start_with_nix(user: &User, text: &str) -> String {
    let directory = user.home.join(".nix-profile/bin");
    let mut result = String::with_capacity(text.len() + 64);
    for line in text.lines() {
        let command = line.strip_prefix("Exec=").unwrap_or_default();
        let word = command.split(' ').next().unwrap_or_default();
        let path = directory.join(word);
        // Other characters would need quotes.
        let is_simple = path.to_str().is_some_and(|path| {
            path.chars().all(|c| c.is_ascii_alphanumeric() || "/._+-@".contains(c))
        });
        if word.is_empty() || word.contains('/') || !is_simple || !path.exists() {
            result += line;
        } else {
            result += &format!("Exec={}{}", path.display(), &command[word.len()..]);
        }
        result.push('\n');
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIREFOX: &str = "# A comment\n[Desktop Entry]\nName=Firefox\nName[pl]=Firefox PL\n\
                           Exec=firefox %u\nDBusActivatable=true\n\n[Desktop Action new]\n\
                           Name=New Window\nExec=firefox --new\n";

    struct Fixture(tempfile::TempDir, User);

    impl Fixture {
        fn new() -> Self {
            let home = tempfile::tempdir().unwrap();
            let bin = home.path().join("usr/bin");
            let user = User { home: home.path().into(), bin, nix: "/nix".into() };
            Self(home, user)
        }

        fn add(&self, path: &str, text: &str) {
            write_file(&self.0.path().join(path), text).unwrap();
        }

        fn names(&self) -> Vec<(String, String)> {
            refresh(&self.1).unwrap();
            read_directory(&applications(&self.1))
                .into_iter()
                .map(|(id, _, text)| (id, value(&text, "Name").unwrap().to_owned()))
                .collect()
        }
    }

    fn pairs(names: &[(&str, &str)]) -> Vec<(String, String)> {
        names.iter().map(|(a, b)| ((*a).to_owned(), (*b).to_owned())).collect()
    }

    #[test]
    fn labels_names_in_every_language_but_not_actions() {
        let text = set_label(FIREFOX, Source::Arch, true);
        assert!(text.contains("\nName=Firefox (Arch)\nName[pl]=Firefox PL (Arch)\n"));
        assert!(text.contains("\nName=New Window\n"));
        assert_eq!(set_label(&text, Source::Arch, true), text);
        assert_eq!(set_label(&text, Source::Arch, false), FIREFOX);
    }

    #[test]
    fn labels_only_what_is_there_twice() {
        const ARCH: &str = ".local/share/applications/arch-firefox.desktop";
        const FLATHUB: &str =
            ".local/share/flatpak/exports/share/applications/org.mozilla.firefox.desktop";
        let fixture = Fixture::new();
        fixture.add(ARCH, FIREFOX);
        adopt(&fixture.1, Source::Arch, "arch-firefox.desktop").unwrap();
        assert_eq!(fixture.names(), pairs(&[("arch-firefox.desktop", "Firefox")]));

        fixture.add(FLATHUB, FIREFOX);
        let both = pairs(&[
            ("arch-firefox.desktop", "Firefox (Arch)"),
            ("org.mozilla.firefox.desktop", "Firefox (Flathub)"),
        ]);
        assert_eq!(fixture.names(), both);
        assert_eq!(fixture.names(), both);

        // Ours has no label.
        fixture.add("usr/share/applications/firefox.desktop", FIREFOX);
        assert_eq!(fixture.names(), both);

        fs::remove_file(fixture.0.path().join(ARCH)).unwrap();
        fs::remove_file(fixture.0.path().join("usr/share/applications/firefox.desktop")).unwrap();
        assert_eq!(fixture.names(), []);
    }

    #[test]
    fn shows_both_of_two_files_with_the_same_name() {
        let fixture = Fixture::new();
        let id = "org.gnome.Calculator.desktop";
        fixture.add(&format!("usr/share/applications/{id}"), FIREFOX);
        fixture.add(&format!(".local/share/flatpak/exports/share/applications/{id}"), FIREFOX);
        let expected = pairs(&[
            ("flathub-org.gnome.Calculator.desktop", "Firefox (Flathub)"),
            (id, "Firefox"),
        ]);
        assert_eq!(fixture.names(), expected);
        let path = applications(&fixture.1).join("flathub-org.gnome.Calculator.desktop");
        assert!(!fs::read_to_string(path).unwrap().contains("DBusActivatable"));
    }

    #[test]
    fn leaves_files_of_the_user_alone() {
        let fixture = Fixture::new();
        fixture.add("usr/share/applications/firefox.desktop", FIREFOX);
        fixture.add(".nix-profile/share/applications/firefox2.desktop", FIREFOX);
        let mine = FIREFOX.replace("=Firefox\n", "=Mine\n");
        fixture.add(".local/share/applications/firefox2.desktop", &mine);
        assert_eq!(fixture.names(), pairs(&[("firefox2.desktop", "Mine")]));
    }

    #[test]
    fn an_entry_of_nix_starts_the_one_of_nix() {
        let fixture = Fixture::new();
        fixture.add("usr/share/applications/a.desktop", FIREFOX);
        fixture.add(".nix-profile/share/applications/b.desktop", FIREFOX);
        fixture.add(".nix-profile/bin/firefox", "");
        fixture.names();
        let text = fs::read_to_string(applications(&fixture.1).join("b.desktop")).unwrap();
        let path = fixture.0.path().join(".nix-profile/bin/firefox");
        assert!(text.contains(&format!("\nExec={} %u\n", path.display())), "{text}");
        assert!(text.contains(&format!("\nExec={} --new\n", path.display())), "{text}");
    }
}
