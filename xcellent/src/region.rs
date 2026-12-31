//! The time zone, the language and the keyboard layout.

use std::fs;
use std::path::Path;

use anyhow::{Result, ensure};

const ZONES: &str = "/usr/share/zoneinfo";
const LOCALES: &str = "/usr/share/i18n/SUPPORTED";
const KEYMAPS: &str = "/usr/share/keymaps";

/// These end up in paths, and in files that a shell reads.
fn is_safe(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_+-./@".contains(&b))
        && !name.split('/').any(|part| part.is_empty() || part.starts_with('.'))
}

/// Without the list of time zones, as on another system in a dry run, only checks the form.
pub fn check_timezone(name: &str) -> Result<()> {
    let zones = Path::new(ZONES);
    // Every time zone file starts like this. There are lists in the directory too.
    let is_zone = || fs::read(zones.join(name)).is_ok_and(|data| data.starts_with(b"TZif"));
    ensure!(
        is_safe(name) && (!zones.join("Europe").is_dir() || is_zone()),
        "there is no time zone {name:?}. They look like Europe/Warsaw or America/New_York"
    );
    Ok(())
}

pub fn check_locale(name: &str) -> Result<()> {
    let listed = match fs::read_to_string(LOCALES) {
        Ok(list) => list.lines().any(|line| line == format!("{name} UTF-8")),
        Err(_) => true,
    };
    ensure!(
        is_safe(name) && name.contains(".UTF-8") && (name == "C.UTF-8" || listed),
        "there is no language {name:?}. They look like pl_PL.UTF-8 or en_US.UTF-8"
    );
    Ok(())
}

pub fn check_keymap(name: &str) -> Result<()> {
    fn exists(directory: &Path, file: &str) -> bool {
        fs::read_dir(directory).into_iter().flatten().flatten().any(|entry| {
            let is_directory = entry.file_type().is_ok_and(|kind| kind.is_dir());
            entry.file_name() == file || is_directory && exists(&entry.path(), file)
        })
    }
    let keymaps = Path::new(KEYMAPS);
    ensure!(
        is_safe(name)
            && !name.contains('/')
            && (!keymaps.is_dir() || exists(keymaps, &format!("{name}.map.gz"))),
        "there is no keyboard layout {name:?}. They look like us, pl, de-latin1 or uk"
    );
    Ok(())
}

/// The layout and the variant for desktops, which have other names than on the text console.
pub fn desktop_layout(keymap: &str) -> (&'static str, &'static str) {
    match keymap {
        "dvorak" => return ("us", "dvorak"),
        "colemak" => return ("us", "colemak"),
        "br-abnt2" | "br-abnt" => return ("br", ""),
        "la-latin1" => return ("latam", ""),
        "sv-latin1" => return ("se", ""),
        _ => {}
    }
    // The part before the first - or digit is the country in most names.
    let country = keymap.split(|c: char| !c.is_ascii_alphabetic()).next().unwrap_or_default();
    const SAME: [&str; 29] = [
        "be", "bg", "by", "ca", "cz", "de", "dk", "es", "fi", "fr", "gr", "hu", "ie", "il", "is",
        "it", "jp", "lt", "lv", "mk", "nl", "no", "pl", "pt", "ro", "ru", "se", "sk", "ua",
    ];
    let layout = match country {
        "uk" => "gb",
        "et" => "ee",
        "croat" => "hr",
        "slovene" => "si",
        "sr" => "rs",
        "trq" => "tr",
        "sg" => "ch",
        "cf" => "ca",
        _ => SAME.into_iter().find(|name| *name == country).unwrap_or("us"),
    };
    (layout, "")
}

/// /etc/vconsole.conf, which console-setup, the initramfs and xync-session read.
pub fn vconsole(keymap: &str, locale: &str) -> String {
    let (layout, variant) = desktop_layout(keymap);
    // The font of the kernel only has the letters of English and a few others.
    let font = if ["en_US.", "C."].iter().any(|prefix| locale.starts_with(prefix)) {
        ""
    } else {
        "eurlatgr"
    };
    format!(
        "# The text console: the layout is a file in /usr/share/keymaps, and the font one in\n\
         # /usr/share/consolefonts. Without a font, the kernel chooses.\n\
         KEYMAP={keymap}\nFONT={font}\n\n\
         # Desktops, unless their own settings say something else.\n\
         XKBLAYOUT={layout}\nXKBVARIANT={variant}\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_names() {
        for name in ["", "../etc/passwd", "/UTC", "a//b", "a b", "a\nb", "$(id)", ".x", "a/../b"] {
            assert!(check_timezone(name).is_err(), "{name}");
            assert!(check_locale(&format!("{name}.UTF-8")).is_err() || name == "a", "{name}");
            assert!(check_keymap(name).is_err(), "{name}");
        }
        check_timezone("UTC").unwrap();
        check_locale("en_US.UTF-8").unwrap();
        check_locale("C.UTF-8").unwrap();
        check_keymap("us").unwrap();
        assert!(check_locale("de_DE").is_err());
        assert!(check_keymap("i386/qwerty/us").is_err());
    }

    #[test]
    fn finds_the_layout_for_desktops() {
        for (keymap, expected) in [
            ("us", ("us", "")),
            ("pl2", ("pl", "")),
            ("de-latin1-nodeadkeys", ("de", "")),
            ("uk", ("gb", "")),
            ("sv-latin1", ("se", "")),
            ("dvorak", ("us", "dvorak")),
            ("unknown", ("us", "")),
        ] {
            assert_eq!(desktop_layout(keymap), expected, "{keymap}");
        }
        assert!(vconsole("pl", "pl_PL.UTF-8").contains("KEYMAP=pl\nFONT=eurlatgr\n"));
        assert!(vconsole("us", "en_US.UTF-8").contains("KEYMAP=us\nFONT=\n"));
    }
}
