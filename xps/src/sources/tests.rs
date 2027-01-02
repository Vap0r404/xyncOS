use super::*;
use std::os::unix::fs::PermissionsExt;

/// A home directory, and tools that only write down how they were started.
struct Fixture {
    /// Deleted at the end of the test.
    _directory: tempfile::TempDir,
    session: Session,
}

fn item(id: &str, name: &str, version: &str, extra: &str) -> Item {
    let description = format!("About {name}");
    Item {
        id: id.into(),
        name: name.into(),
        version: version.into(),
        description,
        extra: extra.into(),
    }
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let (home, bin) = (directory.path().join("home"), directory.path().join("usr/bin"));
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&bin).unwrap();
        let nix = directory.path().join("nix");
        fs::create_dir(&nix).unwrap();
        let session = Session {
            user: User { home, bin, nix },
            repo: Repo::default(),
            native: BTreeMap::new(),
            enabled: Source::OTHERS.into_iter().collect(),
        };
        let fixture = Self { _directory: directory, session };
        fixture.tool(
            "flatpak",
            "case $1 in list) cat \"$HOME/flatpaks\" 2>/dev/null || :;; \
            install) printf '%s\\t1\\n' \"$5\" >> \"$HOME/flatpaks\";; \
            uninstall) rm \"$HOME/flatpaks\";; \
            info) echo command=firefox;; esac",
        );
        fixture.tool(
            "distrobox",
            "shift 5; case $* in *-Qlq*) echo /usr/bin/git; echo /usr/bin/gitk;; \
            'pacman -Si -- git') ;; 'pacman -Si'*) exit 1;; esac",
        );
        fixture.tool(
            "podman",
            "case $* in *Running*) echo true;; container*) ;; unshare*) [ -e \"$HOME/empty\" ] || \
            printf '%%NAME%%\\ngit\\n\\n%%VERSION%%\\n2-1\\n%%END%%\\n';; esac",
        );
        fixture.tool("nix", "echo '{\"elements\":{}}'");
        let user = &fixture.session.user;
        let save = |list: List, items: Vec<Item>| list.save(user, "", items).unwrap();
        save(
            List::Flathub,
            vec![
                item("org.mozilla.firefox", "Firefox", "162", ""),
                item("org.a.Clock", "Clock", "1", ""),
                item("org.b.Clock", "Clock", "2", ""),
                item("org.x.Only", "Only", "3", ""),
            ],
        );
        save(
            List::Arch,
            vec![item("git", "git", "2-1", ""), item("firefox", "firefox", "162-1", "")],
        );
        save(List::Aur, vec![item("yay", "yay", "1-1", "yay")]);
        save(
            List::Debian,
            vec![item("git", "git", "1:2.47", ""), item("firefox-esr", "firefox-esr", "140", "")],
        );
        save(List::Nix, vec![item("git", "git", "2.98", "git")]);
        fixture
    }

    fn tool(&self, name: &str, script: &str) {
        let path = self.session.user.bin.join(name);
        let text = format!("#!/bin/sh\necho \"{name} $*\" >> \"$HOME/calls\"\n{script}\n");
        fs::write(&path, text).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn calls(&self) -> String {
        let path = self.session.user.home.join("calls");
        let text = fs::read_to_string(&path).unwrap_or_default();
        let _ = fs::remove_file(path);
        text
    }

    fn shim(&self, name: &str) -> Option<Shim> {
        shims::read(&self.session.user, name)
    }
}

fn never(question: &str) -> Result<String> {
    panic!("unexpected question: {question}")
}

#[test]
fn reads_prefixes() {
    let spec = |text: &str| Spec::parse(text).unwrap();
    assert_eq!(spec("git"), Spec { source: None, id: "git".into() });
    assert_eq!(spec("arch:git"), Spec { source: Some(Source::Arch), id: "git".into() });
    assert_eq!(spec("Flathub:org.x.Y").source, Some(Source::Flathub));
    assert_eq!(spec("nix:python3Packages.numpy").id, "python3Packages.numpy");
    assert_eq!(spec("debian:g++").id, "g++");
    assert_eq!(spec("xyncos:git").other(), None);
    assert_eq!(spec("./a:b.xps"), Spec { source: None, id: "./a:b.xps".into() });

    for text in [
        "fedora:git",
        "arch:",
        ":git",
        "arch:-Rns",
        "arch:a b",
        "debian:../x",
        "nix:a#b",
        "nix:a;b",
        "flathub:$(x)",
        "arch:git\n",
        "debian:_x",
        "arch:.x",
    ] {
        assert!(Spec::parse(text).is_err(), "{text:?}");
    }
}

#[test]
fn the_list_of_names_is_valid() {
    let list: BTreeMap<String, BTreeMap<Source, String>> = toml::from_str(NAMES).unwrap();
    for (name, names) in &list {
        assert!(is_valid_id(Source::Xyncos, name), "{name}");
        for (source, id) in names {
            assert!(is_valid_id(*source, id), "{id}");
            assert_ne!(id, name, "this is the default");
        }
    }
    let names = names_of(Some(Source::Debian), "firefox-esr");
    assert_eq!(names[&Source::Arch], "firefox");
    assert_eq!(names[&Source::Flathub], "org.mozilla.firefox");
    assert_eq!(names_of(None, "htop")[&Source::Nix], "htop");
}

#[test]
fn warns_about_a_second_copy() {
    let others = ["[xyncOS] git 2-1".to_owned()];
    let confirm = |answer: &str| {
        let mut question = String::new();
        let result = confirm_duplicate(Source::Arch, "git", &others, &mut |text| {
            question = text.to_owned();
            Ok(answer.to_owned())
        });
        assert_eq!(question, "Install it from Arch too? [y/N]");
        result.unwrap()
    };
    assert!(confirm("y") && !confirm("") && !confirm("no"));
    assert!(confirm_duplicate(Source::Arch, "git", &[], &mut never).unwrap());

    let fixture = Fixture::new();
    // The fake box has Git already, and so has the system.
    fixture.tool("git", "");
    let found = fixture.session.duplicates(Source::Nix, "git").unwrap();
    assert_eq!(found, ["[xyncOS] the command git", "[Arch] git 2-1"]);
    fixture.calls();
    let result = fixture.session.install(Source::Nix, "git", &mut |_| Ok(String::new()));
    assert!(result.unwrap_err().to_string().contains("was not installed"));
    assert!(!fixture.calls().contains("nix profile install"));
}

#[test]
fn installs_and_removes_with_the_tools_of_each_source() {
    let fixture = Fixture::new();
    let session = &fixture.session;
    session.install(Source::Flathub, "firefox", &mut never).unwrap();
    assert!(fixture.calls().contains("flatpak install --user -y flathub org.mozilla.firefox\n"));
    let shim = fixture.shim("firefox").unwrap();
    assert_eq!((shim.source, shim.chosen), (Source::Flathub, false));
    session.remove(Source::Flathub, "org.mozilla.firefox").unwrap();
    assert!(fixture.calls().contains("flatpak uninstall --user -y org.mozilla.firefox\n"));
    assert_eq!(fixture.shim("firefox"), None);

    let empty = session.user.home.join("empty");
    fs::write(&empty, "").unwrap();
    session.install(Source::Arch, "git", &mut never).unwrap();
    fs::remove_file(&empty).unwrap();
    let calls = fixture.calls();
    let sudo = format!("distrobox enter --no-workdir -n arch -- {}", boxes::SUDO.join(" "));
    assert!(calls.contains(&format!("{sudo} pacman --noconfirm -Syu\n")), "{calls}");
    assert!(calls.contains(&format!("{sudo} pacman --noconfirm -S --needed -- git\n")));
    assert!(!calls.contains("create"));
    assert_eq!(fixture.shim("git").unwrap().target, "/usr/bin/git");
    assert!(fixture.shim("gitk").is_some());
    // A second time changes nothing.
    session.install(Source::Arch, "git", &mut never).unwrap();
    assert!(!fixture.calls().contains("sudo"));

    // Ours start by default, also if they come later.
    fixture.tool("git", "");
    let records = Records::load(&session.user).unwrap();
    refresh(&session.user, &records).unwrap();
    assert_eq!(fixture.shim("git"), None);
    assert!(fixture.shim("gitk").is_some());
    // But not if the user chose another one.
    let shim = Shim {
        source: Source::Arch,
        id: "git".into(),
        target: "/usr/bin/git".into(),
        chosen: true,
    };
    shim.write(&session.user, "git").unwrap();
    refresh(&session.user, &records).unwrap();
    assert_eq!(fixture.shim("git"), Some(shim));

    session.remove(Source::Arch, "git").unwrap();
    assert!(fixture.calls().contains(&format!("{sudo} pacman --noconfirm -Rns -- git\n")));
    assert!(shims::read_all(&session.user).is_empty());
    assert!(Records::load(&session.user).unwrap().program.is_empty());
}

#[test]
fn short_names_of_flathub_have_to_be_clear() {
    let fixture = Fixture::new();
    assert_eq!(fixture.session.flathub_id("only").unwrap(), "org.x.Only");
    assert_eq!(fixture.session.flathub_id("Firefox").unwrap(), "org.mozilla.firefox");
    assert_eq!(fixture.session.flathub_id("com.any.Thing").unwrap(), "com.any.Thing");
    let error = fixture.session.flathub_id("clock").unwrap_err().to_string();
    assert!(error.contains("flathub:org.a.Clock") && error.contains("flathub:org.b.Clock"));
    assert!(fixture.session.flathub_id("nothing").is_err());
    // What is installed is clear enough.
    let installed = [Found::new("org.b.Clock", "2")];
    let local = |id| fixture.session.local_id(Source::Flathub, id, &installed).unwrap();
    assert_eq!(
        (local("clock"), local("org.a.Clock")),
        ("org.b.Clock".into(), "org.a.Clock".into())
    );
    let nix = fixture.session.local_id(Source::Nix, "python3Packages.numpy", &[]).unwrap();
    assert_eq!(nix, "numpy");
}

#[test]
fn offers_what_other_sources_have() {
    let fixture = Fixture::new();
    let found = candidates(&fixture.session, "firefox").unwrap();
    let ids: Vec<&str> = found.iter().map(|(_, item)| item.id.as_str()).collect();
    assert_eq!(ids, ["org.mozilla.firefox", "firefox", "firefox-esr"]);
    let choose = |answer: &str| pick("firefox", &found, &mut |_| Ok(answer.to_owned()));
    assert_eq!(choose("2").unwrap(), (Source::Arch, "firefox".into()));
    for answer in ["", "0", "4", "-1", "y", "firefox"] {
        let error = choose(answer).unwrap_err().to_string();
        assert!(error.contains("xps install flathub:org.mozilla.firefox"), "{error}");
    }
    assert_eq!(candidates(&fixture.session, "clock").unwrap().len(), 2);
    assert!(candidates(&fixture.session, "nothing").unwrap().is_empty());
}

#[test]
fn a_source_can_be_off() {
    let mut fixture = Fixture::new();
    fixture.session.enabled.remove(&Source::Arch);
    fs::remove_file(fixture.session.user.bin.join("flatpak")).unwrap();
    let error = |source| fixture.session.check_ready(source).unwrap_err().to_string();
    assert!(error(Source::Arch).contains("turned off"));
    assert!(error(Source::Flathub).contains("xps install flatpak"));
    assert!(fixture.session.check_ready(Source::Debian).is_ok());
    assert!(fixture.session.check_ready(Source::Xyncos).is_ok());
    assert!(fixture.session.install(Source::Arch, "git", &mut never).is_err());
}

#[test]
fn compares_the_sources() {
    let row =
        |source, id: &str, state, is_default| Row { source, id: id.into(), state, is_default };
    let rows = [
        row(Source::Xyncos, "git", State::Installed("2.98.0-1".into()), true),
        row(Source::Flathub, "-", State::Missing, false),
        row(Source::Arch, "git", State::Installed("2.98.1-1".into()), false),
        row(Source::Debian, "git", State::Available("1:2.47".into()), false),
        row(Source::Nix, "git", State::Off, false),
    ];
    let expected = "\
Sources of git:

[xyncOS]   git  Installed      2.98.0-1  <- starts by default
[Flathub]  -    Not available
[Arch]     git  Installed      2.98.1-1
[Debian]   git  Not installed  1:2.47
[Nix]      git  Not set up
";
    assert_eq!(table("git", &rows), expected);
}

#[test]
fn one_broken_source_does_not_stop_the_others() {
    let mut done = Vec::new();
    let result = for_each(Source::OTHERS, "upgrade", |source| {
        done.push(source);
        ensure!(source != Source::Arch, "no connection");
        Ok(())
    });
    assert_eq!(done, Source::OTHERS);
    assert_eq!(result.unwrap_err().to_string(), "this did not work for: Arch");
}

#[test]
fn reads_the_lists_of_the_tools() {
    let found = parse_flatpak("org.a.B\t1.0\norg.c.D\n--x\t1\n");
    assert_eq!(found, [Found::new("org.a.B", "1.0"), Found::new("org.c.D", "")]);
    let text = r#"{"elements":{"hello":{"active":true,"storePaths":["/nix/store/abc-hello-wide-2.12.3"]},
                  "a b":{}},"version":3}"#;
    let found = parse_nix(text).unwrap();
    assert_eq!(found[0].0, Found::new("hello", "2.12.3"));
    assert_eq!(found[0].1, ["/nix/store/abc-hello-wide-2.12.3"]);
    assert_eq!(found.len(), 1);
    assert!(parse_nix("no").is_err());
}

#[test]
fn finds_the_main_command() {
    let commands = |list: &[&str]| list.iter().map(|c| (*c).to_owned()).collect::<Vec<_>>();
    assert_eq!(
        main_command(&commands(&["/usr/bin/gitk", "/usr/bin/git"]), "git"),
        Some("/usr/bin/git")
    );
    assert_eq!(main_command(&commands(&["/usr/bin/rg"]), "ripgrep"), Some("/usr/bin/rg"));
    assert_eq!(main_command(&commands(&["a", "b"]), "c"), None);
}

#[test]
fn a_pattern_is_no_name_for_debian() {
    let fixture = Fixture::new();
    // What apt does with a name that it does not know.
    fixture.tool(
        "distrobox",
        "case $* in *apt-cache*) printf 'Package: http\\nPackage: htop\\n';; esac",
    );
    let error = boxes::install(&fixture.session.user, Source::Debian, "ht.p").unwrap_err();
    assert_eq!(error.to_string(), "Debian has no package ht.p");
    assert!(!fixture.calls().contains(" install "));
    boxes::install(&fixture.session.user, Source::Debian, "htop").unwrap();
    assert!(fixture.calls().contains("apt-get -y install -- htop"));
}

#[test]
fn all_parts_of_a_recipe_are_installed_in_order() {
    let fixture = Fixture::new();
    let user = &fixture.session.user;
    // foo and foo-common are from one recipe. foo-common needs bar, and bar needs baz.
    fixture.tool(
        "distrobox",
        r#"shift 5
case "$*" in
*"git clone"*)
  for path; do :; done; mkdir -p "$path"; echo x > "$path/PKGBUILD"
  case $path in
  */foo) printf '%s\n' 'pkgname = foo' 'depends = foo-common' 'depends = glibc' \
    'pkgname = foo-common' 'depends = bar' 'pkgname = foo-data' ;;
  *) printf '%s\n' 'pkgname = bar' 'depends = baz' ;;
  esac > "$path/.SRCINFO" ;;
*"pacman -T"*) shift 4; for name; do [ "$name" = glibc ] || echo "$name"; done ;;
*"pacman -Sp"*) exit 1 ;;
*--packagelist*) for name in foo foo-common foo-data bar baz; do
  case $7/$name in */foo/foo* | */foo/foo | */bar/bar | */baz/baz)
    echo "$7/$name-1-1-any.pkg.tar.zst" ;; esac; done ;;
esac"#,
    );
    let item = |id: &str, base: &str| {
        (id.to_owned(), Item { id: id.to_owned(), extra: base.to_owned(), ..Item::default() })
    };
    let list = [item("foo", "foo"), item("foo-common", "foo"), item("bar", "bar")];
    let list: std::collections::HashMap<_, _> = list.into_iter().collect();
    let mut questions = 0;
    // baz is nowhere, so nothing may be built.
    let mut yes = |_: &str| {
        questions += 1;
        Ok("y".to_owned())
    };
    assert!(aur::build(user, &list, &["foo"], &mut yes).is_err());
    assert!(!fixture.calls().contains("makepkg"));

    let list: std::collections::HashMap<_, _> =
        list.into_iter().chain([item("baz", "baz")]).collect();
    // The recipe of baz is like the one of bar here, and so needs only itself.
    assert!(aur::build(user, &list, &["foo"], &mut yes).unwrap());
    let calls = fixture.calls();
    let installed: Vec<&str> = calls
        .lines()
        .filter_map(|line| line.split_once("pacman --noconfirm "))
        .map(|(_, line)| line)
        .collect();
    let cache = user.cache().join("aur");
    let file =
        |base: &str, id: &str| format!("{}/{base}/{id}-1-1-any.pkg.tar.zst", cache.display());
    assert_eq!(
        installed[1..],
        [
            format!("-U -- {}", file("baz", "baz")),
            "-D --asdeps -- baz".to_owned(),
            format!("-U -- {}", file("bar", "bar")),
            "-D --asdeps -- bar".to_owned(),
            format!("-U -- {} {}", file("foo", "foo"), file("foo", "foo-common")),
            "-D --asdeps -- foo-common".to_owned(),
        ]
    );
    // Each recipe is shown once: foo and bar, and then all three.
    assert_eq!(questions, 5);
}
