//! Runs the xps binary against a file:// repository and a temporary root.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};
use tar::{Builder, EntryType, Header};
use tempfile::TempDir;

/// Contents of a test package.
#[derive(Default)]
struct Spec<'a> {
    version: &'a str,
    depends: &'a [&'a str],
    dirs: &'a [&'a str],
    files: &'a [(&'a str, &'a str)],
    symlinks: &'a [(&'a str, &'a str)],
    /// Unlisted file, to break the manifest.
    extra: Option<&'a str>,
}

struct Fixture {
    tmp: TempDir,
    /// Signs the repository.
    secret: String,
    index: BTreeMap<String, String>,
}

fn sha256(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|byte| format!("{byte:02x}")).collect()
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("repo")).unwrap();
        fs::create_dir_all(tmp.path().join("root/etc/xps")).unwrap();
        let config = format!("repository = \"file://{}/repo\"\n", tmp.path().display());
        fs::write(tmp.path().join("root/etc/xps/xps.conf"), config).unwrap();
        let (public, secret) = keygen();
        fs::create_dir(tmp.path().join("root/etc/xps/keys")).unwrap();
        fs::write(tmp.path().join("root/etc/xps/keys/test.pub"), public).unwrap();
        Self { tmp, secret, index: BTreeMap::new() }
    }

    fn repo(&self, path: &str) -> PathBuf {
        self.tmp.path().join("repo").join(path)
    }

    fn sign(&self, secret: &str) {
        let output = Command::new(env!("CARGO_BIN_EXE_xps"))
            .arg("sign")
            .arg(self.repo("repo.toml"))
            .args(["--key-env", "TEST_KEY"])
            .env("TEST_KEY", secret)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    fn root(&self, path: &str) -> PathBuf {
        self.tmp.path().join("root").join(path)
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.root(path)).unwrap()
    }

    /// Add a package to the repository and sync the root.
    fn publish(&mut self, name: &str, spec: &Spec) {
        let mut metadata = format!(
            "[package]\nname = \"{name}\"\nversion = \"{}\"\nrelease = 1\narchitecture = \"x86_64_v3\"\n\
             description = \"The {name} package\"\nlicense = \"MIT\"\ndepends = {:?}\n\n\
             [hooks]\npost_install = [\"rebuild-uki\"]\n\n[files]\n",
            spec.version, spec.depends
        );
        for (path, data) in spec.files {
            writeln!(metadata, "\"{path}\" = \"{}\"", sha256(data.as_bytes())).unwrap();
        }
        metadata += "\n[symlinks]\n";
        for (path, target) in spec.symlinks {
            writeln!(metadata, "\"{path}\" = \"{target}\"").unwrap();
        }

        let mut archive = Builder::new(zstd::Encoder::new(Vec::new(), 1).unwrap());
        let mut add = |path: String, kind: EntryType, mode: u32, data: &str, link: &str| {
            let mut header = Header::new_gnu();
            header.set_entry_type(kind);
            header.set_mode(mode);
            header.set_uid(0);
            header.set_gid(0);
            header.set_mtime(1_000_000_000);
            header.set_size(data.len() as u64);
            if kind.is_symlink() {
                archive.append_link(&mut header, path, link).unwrap();
            } else {
                archive.append_data(&mut header, path, data.as_bytes()).unwrap();
            }
        };
        add("METADATA.toml".into(), EntryType::Regular, 0o644, &metadata, "");
        add("FILES/".into(), EntryType::Directory, 0o755, "", "");
        for path in spec.dirs {
            add(format!("FILES/{path}/"), EntryType::Directory, 0o755, "", "");
        }
        for (path, data) in spec.files {
            add(format!("FILES/{path}"), EntryType::Regular, 0o755, data, "");
        }
        for (path, target) in spec.symlinks {
            add(format!("FILES/{path}"), EntryType::Symlink, 0o777, "", target);
        }
        if let Some(path) = spec.extra {
            add(format!("FILES/{path}"), EntryType::Regular, 0o644, "extra", "");
        }
        let data = archive.into_inner().unwrap().finish().unwrap();

        let filename = format!("{name}-{}-1-x86_64_v3.xps", spec.version);
        fs::write(self.tmp.path().join("repo").join(&filename), &data).unwrap();
        self.index.insert(
            name.to_owned(),
            format!(
                "[packages.\"{name}\"]\nversion = \"{}\"\nrelease = 1\narchitecture = \"x86_64_v3\"\n\
                 description = \"The {name} package\"\nlicense = \"MIT\"\ndepends = {:?}\n\
                 filename = \"{filename}\"\nsize = {}\nsha256 = \"{}\"\n",
                spec.version,
                spec.depends,
                data.len(),
                sha256(&data)
            ),
        );
        let index: String = self.index.values().cloned().collect();
        fs::write(self.tmp.path().join("repo/repo.toml"), index).unwrap();
        self.sign(&self.secret);
        self.xps(&["sync"]);
    }

    fn run(&self, args: &[&str]) -> (bool, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_xps"))
            .arg("--root")
            .arg(self.root(""))
            .args(args)
            .output()
            .unwrap();
        let text = [output.stdout, output.stderr].concat();
        (output.status.success(), String::from_utf8(text).unwrap())
    }

    #[track_caller]
    fn xps(&self, args: &[&str]) -> String {
        let (success, output) = self.run(args);
        assert!(success, "xps {args:?} failed:\n{output}");
        output
    }

    #[track_caller]
    fn xps_fails(&self, args: &[&str], message: &str) {
        let (success, output) = self.run(args);
        assert!(!success, "xps {args:?} did not fail:\n{output}");
        assert!(output.contains(message), "no {message:?} in:\n{output}");
    }
}

/// Return a new public and secret key.
fn keygen() -> (String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_xps")).arg("keygen").output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let mut lines = text.lines().map(str::to_owned);
    (lines.next().unwrap(), lines.next().unwrap())
}

fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

#[test]
fn installs_with_dependencies_and_removes() {
    let mut fixture = Fixture::new();
    fixture.publish(
        "lib",
        &Spec {
            version: "1",
            files: &[("usr/lib/lib.so", "lib")],
            dirs: &["usr", "usr/lib"],
            ..Default::default()
        },
    );
    fixture.publish(
        "app",
        &Spec {
            version: "1",
            depends: &["lib", "absent"],
            dirs: &["etc", "etc/app.d", "usr", "usr/bin"],
            files: &[("usr/bin/app", "app")],
            symlinks: &[("usr/bin/alias", "app")],
            ..Default::default()
        },
    );
    assert!(fixture.xps(&["search", "APP"]).contains("app 1-1\n"));

    let output = fixture.xps(&["install", "app"]);
    assert!(output.contains("not in the repository, install them separately: absent"), "{output}");
    assert!(output.contains("skipping the snapshot"), "{output}");
    assert!(output.contains("skipping hooks: rebuild-uki"), "{output}");
    assert_eq!(fixture.read("usr/lib/lib.so"), "lib");
    assert_eq!(fixture.read("usr/bin/alias"), "app");
    assert!(fixture.root("etc/app.d").is_dir());
    let mode = fixture.root("usr/bin/app").metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o7777, 0o755);
    assert!(fixture.xps(&["info", "app"]).contains("Installed:    1-1"));
    assert!(fixture.xps(&["install", "app"]).contains("up to date"));

    fixture.xps_fails(&["remove", "lib"], "app depends on lib");
    fixture.xps(&["remove", "app", "lib"]);
    assert!(!exists(&fixture.root("usr")));
    assert!(!exists(&fixture.root("etc/app.d")));
    assert!(exists(&fixture.root("etc/xps/xps.conf")));
    assert!(!exists(&fixture.root("var/lib/xps/local/app.toml")));
}

#[test]
fn keeps_login_shells() {
    let mut fixture = Fixture::new();
    let version = |version, files| Spec {
        version,
        dirs: &["usr", "usr/bin"],
        files,
        symlinks: &[("usr/bin/rsh", "fancy")],
        ..Default::default()
    };
    fixture.publish("shells", &version("1", &[("usr/bin/fancy", "1"), ("usr/bin/old", "1")]));
    fixture.xps(&["install", "shells"]);
    symlink("usr/bin", fixture.root("bin")).unwrap();
    let path = fixture.root("etc/passwd");
    let passwd = |shell: &str| {
        let text = format!("root:x:0:0::/root:/bin/none\nada:x:1000:1000:Ada:/home/ada:{shell}\n");
        fs::write(&path, text).unwrap();
    };

    // Also through links to its directory and to the program itself.
    for shell in ["/usr/bin/fancy", "/bin/fancy", "/bin/rsh"] {
        passwd(shell);
        let message = format!("{shell} is the login shell of ada");
        fixture.xps_fails(&["remove", "shells"], &message);
        assert!(exists(&fixture.root("usr/bin/fancy")));
    }
    passwd("/usr/bin/old");
    fixture.publish("shells", &version("2", &[("usr/bin/fancy", "2")]));
    fixture.xps_fails(&["upgrade"], "/usr/bin/old is the login shell of ada");
    assert_eq!(fixture.read("usr/bin/fancy"), "1");
    passwd("/usr/bin/fancy");
    fixture.xps(&["upgrade"]);
    passwd("/usr/bin/other");
    fixture.xps(&["remove", "shells"]);
}

#[test]
fn upgrade_replaces_files_and_keeps_changed_configuration() {
    let mut fixture = Fixture::new();
    let old = [("etc/changed", "1"), ("etc/same", "1"), ("usr/old", "1"), ("usr/app", "1")];
    let new = [("etc/changed", "2"), ("etc/same", "2"), ("usr/app", "2")];
    fixture.publish("app", &Spec { version: "1.9", files: &old, ..Default::default() });
    fixture.xps(&["install", "app"]);
    fs::write(fixture.root("etc/changed"), "mine").unwrap();

    assert!(fixture.xps(&["upgrade"]).contains("Nothing to do"));
    fixture.publish("app", &Spec { version: "1.10", files: &new, ..Default::default() });
    fixture.xps(&["upgrade"]);
    assert_eq!(fixture.read("usr/app"), "2");
    assert_eq!(fixture.read("etc/same"), "2");
    assert_eq!(fixture.read("etc/changed"), "mine");
    assert_eq!(fixture.read("etc/changed.xpsnew"), "2");
    assert!(!exists(&fixture.root("usr/old")));

    // Every system has its own accounts, so new ones are added to them.
    fixture.publish("base", &Spec { files: &[("etc/group", "a:x:1:\n")], ..Default::default() });
    fixture.xps(&["install", "base"]);
    fs::write(fixture.root("etc/group"), "a:x:1:me\nme:x:1000:\n").unwrap();
    let new = [("etc/group", "a:x:1:\nb:x:2:\n")];
    fixture.publish("base", &Spec { version: "2", files: &new, ..Default::default() });
    // Version 0.1.0 saved new accounts here.
    fs::write(fixture.root("etc/group.xpsnew"), "a:x:1:\nc:x:3:\n").unwrap();
    fixture.xps(&["upgrade"]);
    assert_eq!(fixture.read("etc/group"), "a:x:1:me\nme:x:1000:\nc:x:3:\nb:x:2:\n");
    assert!(!exists(&fixture.root("etc/group.xpsnew")));

    // An older version in the repository is not a downgrade.
    fixture.publish("app", &Spec { version: "1.9", files: &old, ..Default::default() });
    assert!(fixture.xps(&["upgrade"]).contains("Nothing to do"));

    fixture.xps(&["remove", "app"]);
    assert_eq!(fixture.read("etc/changed"), "mine");
    assert!(!exists(&fixture.root("etc/same")));
}

#[test]
fn keeps_account_files_in_other_encodings() {
    let mut fixture = Fixture::new();
    let spec = |version, text| Spec { version, files: text, ..Default::default() };
    fixture.publish("app", &spec("1", &[("etc/passwd", "a:x:1:\n"), ("usr/x", "1")]));
    fixture.xps(&["install", "app"]);
    let old = b"a:x:1:\nb:x:2:2:Ren\xe9:\n";
    fs::write(fixture.root("etc/passwd"), old).unwrap();
    fixture.publish("app", &spec("2", &[("etc/passwd", "a:x:1:\nc:x:3:\n"), ("usr/x", "2")]));
    // The second time, there is a saved file as well.
    for _ in 0..2 {
        fixture.xps(&["install", "app"]);
        assert_eq!(fs::read(fixture.root("etc/passwd")).unwrap(), old);
        assert_eq!(fixture.read("etc/passwd.xpsnew"), "a:x:1:\nc:x:3:\n");
        assert_eq!(fixture.read("usr/x"), "2");
        fixture.publish("app", &spec("3", &[("etc/passwd", "a:x:1:\nc:x:3:\n"), ("usr/x", "2")]));
    }
}

#[test]
fn upgrade_keeps_one_previous_kernel() {
    let mut fixture = Fixture::new();
    for version in ["1", "2", "3"] {
        let dir = format!("usr/lib/modules/{version}");
        let file = format!("{dir}/vmlinuz");
        let dirs = ["usr", "usr/lib", "usr/lib/modules", &dir];
        fixture.publish(
            "linux",
            &Spec { version, dirs: &dirs, files: &[(&file, version)], ..Default::default() },
        );
        fixture.xps(if version == "1" { &["install", "linux"] } else { &["upgrade"] });
    }
    assert!(!exists(&fixture.root("usr/lib/modules/1")));
    assert_eq!(fixture.read("usr/lib/modules/2/vmlinuz"), "2");
    assert_eq!(fixture.read("usr/lib/modules/3/vmlinuz"), "3");
    fixture.xps(&["remove", "linux"]);
    assert!(!exists(&fixture.root("usr")));
}

#[test]
fn refuses_conflicts_before_changing_anything() {
    let mut fixture = Fixture::new();
    fixture
        .publish("a", &Spec { version: "1", files: &[("usr/bin/x", "a")], ..Default::default() });
    fixture.publish(
        "b",
        &Spec {
            version: "1",
            files: &[("usr/bin/first", "b"), ("usr/sbin/x", "b")],
            ..Default::default()
        },
    );
    fs::create_dir_all(fixture.root("usr/bin")).unwrap();
    symlink("bin", fixture.root("usr/sbin")).unwrap();
    fs::write(fixture.root("usr/bin/x"), "untracked").unwrap();

    fixture.xps_fails(&["install", "a"], "belongs to no package");
    assert_eq!(fixture.read("usr/bin/x"), "untracked");
    fixture.xps(&["install", "--overwrite", "a"]);
    assert_eq!(fixture.read("usr/bin/x"), "a");

    // The same file through the /usr/sbin link.
    fixture.xps_fails(&["install", "--overwrite", "b"], "/usr/sbin/x belongs to a");
    assert!(!exists(&fixture.root("usr/bin/first")));
}

#[test]
fn rejects_bad_packages() {
    let mut fixture = Fixture::new();
    let files = [("usr/x", "x")];
    fixture.publish(
        "extra",
        &Spec { version: "1", files: &files, extra: Some("usr/evil"), ..Default::default() },
    );
    fixture.xps_fails(&["install", "extra"], "do not match the manifest");

    fixture.publish("app", &Spec { version: "1", files: &files, ..Default::default() });
    let archive = fixture.tmp.path().join("repo/app-1-1-x86_64_v3.xps");
    let mut data = fs::read(&archive).unwrap();
    *data.last_mut().unwrap() ^= 1;
    fs::write(&archive, data).unwrap();
    fixture.xps_fails(&["install", "app"], "checksum mismatch");
    assert!(!exists(&fixture.root("usr")));
}

#[test]
fn never_writes_through_links_out_of_the_root() {
    let mut fixture = Fixture::new();
    let outside = fixture.tmp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, fixture.root("opt")).unwrap();
    fixture.publish(
        "app",
        &Spec { version: "1", dirs: &["opt"], files: &[("opt/x", "x")], ..Default::default() },
    );
    fixture.xps(&["install", "app"]);
    assert!(!exists(&outside.join("x")));
    fixture.xps(&["remove", "app"]);
}

#[test]
fn needs_a_synced_index_and_a_safe_url() {
    let fixture = Fixture::new();
    fixture.xps_fails(&["search", "x"], "run `xps sync` first");
    fixture.xps_fails(&["rollback"], "only works on the live root");
    fs::write(fixture.root("etc/xps/xps.conf"), "repository = \"http://example.com\"\n").unwrap();
    fixture.xps_fails(&["sync"], "must be an https:// or file:/// URL");
}

#[test]
fn sync_only_accepts_a_signed_index() {
    let mut fixture = Fixture::new();
    fixture.publish("app", &Spec { version: "1", files: &[("usr/x", "x")], ..Default::default() });
    let (index, signature) = (fixture.repo("repo.toml"), fixture.repo("repo.toml.sig"));
    let good = fs::read_to_string(&index).unwrap();
    let good_signature = fs::read_to_string(&signature).unwrap();
    let cached = || fixture.read("var/lib/xps/sync/repo.toml");
    let refused = |message| {
        fixture.xps_fails(&["sync"], "SECURITY: cannot verify the repository index");
        fixture.xps_fails(&["sync"], message);
        assert_eq!(cached(), good);
    };

    fs::write(&index, good.replace("The app package", "An evil package")).unwrap();
    refused("the signature does not match");
    fs::remove_file(&signature).unwrap();
    refused("there is no signature");
    fs::write(&signature, "").unwrap();
    refused("does not start with xps-signature:");
    // Signed, but by someone else.
    fixture.sign(&keygen().1);
    refused("not from a trusted key");

    // An index that is signed, but not valid.
    fs::write(&index, "junk").unwrap();
    fixture.sign(&fixture.secret);
    fixture.xps_fails(&["sync"], "invalid repository index");
    assert_eq!(cached(), good);

    // A key file that cannot be read must not be ignored.
    fs::write(&index, &good).unwrap();
    fs::write(&signature, good_signature).unwrap();
    fixture.xps(&["sync"]);
    fs::write(fixture.root("etc/xps/keys/other.pub"), "junk").unwrap();
    refused("invalid key in");
    // No connection is not a security problem.
    fs::remove_file(&index).unwrap();
    let (success, output) = fixture.run(&["sync"]);
    assert!(!success && output.contains("repo.toml") && !output.contains("SECURITY"), "{output}");
    fs::write(&index, &good).unwrap();
    fs::remove_file(fixture.root("etc/xps/keys/other.pub")).unwrap();
    fs::remove_file(fixture.root("etc/xps/keys/test.pub")).unwrap();
    refused("not from a trusted key");
}

#[test]
fn signs_only_with_a_secret_key() {
    let fixture = Fixture::new();
    let file = fixture.repo("file");
    fs::write(&file, "data").unwrap();
    let file = file.to_str().unwrap();
    fixture.xps_fails(&["sign", file], "required");
    fixture.xps_fails(&["sign", file, "--key-env", "NOT_SET"], "cannot read $NOT_SET");
    // The message must not show the key.
    let key = fixture.repo("key");
    fs::write(&key, "xps-secret:12345").unwrap();
    let (success, output) = fixture.run(&["sign", file, "--key-file", key.to_str().unwrap()]);
    assert!(!success && output.contains("no secret key in") && !output.contains("12345"));
    assert!(!exists(&fixture.repo("file.sig")));
    fs::write(&key, format!("{}\n", fixture.secret)).unwrap();
    fixture.xps(&["sign", file, "--key-file", key.to_str().unwrap()]);
    assert!(exists(&fixture.repo("file.sig")));
}

#[test]
fn reads_the_configuration() {
    let fixture = Fixture::new();
    fixture.xps_fails(&["prune"], "only works on the live root");
    fixture.xps_fails(&["prune", "--keep", "0"], "invalid value '0'");
    for line in ["keep_snapshots = 0", "keep_snapshots = -1", "auto_prune = 1", "keep = 1"] {
        fs::write(fixture.root("etc/xps/xps.conf"), line).unwrap();
        fixture.xps_fails(&["sync"], "invalid");
    }
}
