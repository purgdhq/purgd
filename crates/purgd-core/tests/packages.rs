//! Which `.deb` files don't have to wait 30 days.

use std::fs::{self, File, Permissions};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use purgd_core::engine::{Engine, Group};
use purgd_core::platform::Home;
use purgd_fixtures::Fixture;

const DPKG_DEB: &str = "/usr/bin/dpkg-deb";

struct Case {
    fixture: Fixture,
}

impl Case {
    fn new() -> Self {
        let fixture = Fixture::new()
            .dir("me/Downloads")
            .dir("usr/bin")
            .dir("var/lib/dpkg");
        Self { fixture }
    }

    /// `None`, and a note, if this system has no `dpkg-deb`.
    fn real() -> Option<Self> {
        if !Path::new(DPKG_DEB).exists() {
            eprintln!("skipped: no dpkg-deb");
            return None;
        }
        let case = Self::new();
        symlink(DPKG_DEB, case.program()).unwrap();
        Some(case)
    }

    fn with_program(script: &str) -> Self {
        let case = Self::new();
        let text = case.path("script");
        fs::write(&text, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&text, Permissions::from_mode(0o755)).unwrap();
        // Written by another process, as a program that is open for writing can't start.
        let copy = Command::new("cp").arg(text).arg(case.program()).status();
        assert!(copy.unwrap().success());
        case
    }

    fn path(&self, inside: &str) -> PathBuf {
        self.fixture.root().join(inside)
    }

    fn program(&self) -> PathBuf {
        self.path("usr/bin/dpkg-deb")
    }

    fn installed(&self, packages: &[(&str, &str, &str, &str)]) {
        let texts = packages.iter().map(|(name, version, architecture, status)| {
            format!("Package: {name}\nStatus: {status}\nArchitecture: {architecture}\nVersion: {version}\n")
        });
        let texts: Vec<_> = texts.collect();
        fs::write(self.path("var/lib/dpkg/status"), texts.join("\n")).unwrap();
    }

    fn deb(&self, file: &str, name: &str, version: &str, architecture: &str) -> PathBuf {
        let folder = self.path("build");
        fs::create_dir_all(folder.join("DEBIAN")).unwrap();
        let fields = format!("Package: {name}\nVersion: {version}\nArchitecture: {architecture}\n");
        let text = format!("{fields}Maintainer: x\nDescription: x\n Package: y\n");
        fs::write(folder.join("DEBIAN/control"), text).unwrap();
        let path = self.path("me/Downloads").join(file);
        let mut build = Command::new(DPKG_DEB);
        build
            .args(["--root-owner-group", "--build"])
            .arg(folder)
            .arg(&path);
        assert!(build.stdout(Stdio::null()).status().unwrap().success());
        path
    }

    /// Only its first bytes are right, which is enough for a stand-in.
    fn fake_deb(&self, file: &str) -> PathBuf {
        let path = self.path("me/Downloads").join(file);
        fs::write(&path, format!("!<arch>\ndebian-binary   {file}")).unwrap();
        path
    }

    /// The name of each file that is offered, and why.
    fn offered(&self) -> Vec<(String, String)> {
        let home = Home::new(self.path("me"));
        let mut engine = Engine::new(home, Vec::new()).unwrap();
        engine.root = self.fixture.root();
        let found = engine.scan(&|_| {}).unwrap();
        let report = found.report();
        let items = report.items.iter();
        let items = items.filter(|item| item.finding.entry.name == "Old installer");
        let mut offered: Vec<_> = items
            .map(|item| {
                assert_eq!(item.group, Group::Review);
                let name = item.finding.path.file_name().unwrap().to_str().unwrap();
                (
                    name.to_owned(),
                    item.finding.entry.condition.clone().unwrap_or_default(),
                )
            })
            .collect();
        offered.sort();
        offered
    }
}

fn why(name: &str, reason: &str) -> (String, String) {
    (name.to_owned(), reason.to_owned())
}

const OK: &str = "install ok installed";

#[test]
fn what_is_installed_counts_and_then_what_is_next_to_it() {
    let Some(case) = Case::real() else { return };
    // The name of the file says nothing.
    case.deb("old.deb", "spotifast", "0.17.3", "amd64");
    case.deb("spotifast_9.9_amd64.deb", "spotifast", "0.18.0", "amd64");
    case.deb("mechvibes.deb", "mechvibes", "2.3", "amd64");
    let here = why("old.deb", "You also have 0.18.0 here");
    // No dpkg status at all.
    assert_eq!(case.offered(), std::slice::from_ref(&here));
    for (packages, expected) in [
        (
            vec![("spotifast", "0.19.0", "amd64", OK)],
            vec![
                why("old.deb", "0.19.0 is installed"),
                why("spotifast_9.9_amd64.deb", "0.19.0 is installed"),
            ],
        ),
        // The same version.
        (
            vec![("spotifast", "0.18.0", "amd64", OK)],
            vec![
                why("old.deb", "0.18.0 is installed"),
                why("spotifast_9.9_amd64.deb", "0.18.0 is installed"),
            ],
        ),
        // An update that isn't installed yet.
        (
            vec![("spotifast", "0.17.3", "amd64", OK)],
            vec![why("old.deb", "0.17.3 is installed")],
        ),
        // The user holds it at this version, so it is installed.
        (
            vec![("spotifast", "0.17.3", "amd64", "hold ok installed")],
            vec![why("old.deb", "0.17.3 is installed")],
        ),
        (vec![("spotifast", "0.9", "amd64", OK)], vec![here.clone()]),
        (
            vec![("spotifast", "0.19.0", "arm64", OK)],
            vec![here.clone()],
        ),
        (
            vec![("spotifast-data", "0.19.0", "amd64", OK)],
            vec![here.clone()],
        ),
        (
            vec![("spotifast", "0.19.0", "amd64", "deinstall ok config-files")],
            vec![here.clone()],
        ),
        (
            vec![("spotifast", "0.19.0", "amd64", "install ok half-installed")],
            vec![here.clone()],
        ),
        (
            vec![("spotifast", "0.19.0", "amd64", "deinstall ok installed")],
            vec![here.clone()],
        ),
        (
            vec![("spotifast", "1\u{1b}[31m", "amd64", OK)],
            vec![here.clone()],
        ),
    ] {
        case.installed(&packages);
        assert_eq!(case.offered(), expected, "{packages:?}");
    }
}

#[test]
fn only_a_newer_version_of_the_same_package_counts() {
    for (one, other, expected) in [
        (
            ("aa", "0.9", "all"),
            ("aa", "0.10", "all"),
            "You also have 0.10 here",
        ),
        (
            ("aa", "1.0~rc1", "all"),
            ("aa", "1.0", "all"),
            "You also have 1.0 here",
        ),
        (
            ("aa", "9.0", "all"),
            ("aa", "1:1.0-1", "all"),
            "You also have 1:1.0-1 here",
        ),
        (
            ("aa", "1.0-1", "all"),
            ("aa", "1.0-2", "all"),
            "You also have 1.0-2 here",
        ),
        (("aa", "1.0", "all"), ("aa", "1.0", "all"), ""),
        (("aa", "1.0", "amd64"), ("aa", "2.0", "arm64"), ""),
        (("aa", "1.0", "all"), ("aa-b", "2.0", "all"), ""),
    ] {
        let Some(case) = Case::real() else { return };
        case.deb("1.deb", one.0, one.1, one.2);
        case.deb("2.deb", other.0, other.1, other.2);
        let expected: Vec<_> = [why("1.deb", expected)].into();
        let expected = if expected[0].1.is_empty() {
            Vec::new()
        } else {
            expected
        };
        assert_eq!(case.offered(), expected, "{one:?} {other:?}");
    }
}

#[test]
fn a_name_can_be_anything_and_a_damaged_one_waits() {
    let Some(case) = Case::real() else { return };
    case.installed(&[("app", "2.0", "all", OK)]);
    let names = [
        "--help.deb",
        "-x.deb",
        "a b.deb",
        "a\nb.deb",
        "$(touch x);.deb",
    ];
    for (i, name) in names.iter().enumerate() {
        case.deb(name, "app", &format!("1.{i}"), "all");
    }
    let whole = fs::read(case.deb("whole.deb", "app", "1.9", "all")).unwrap();
    for (name, length) in [("cut.deb", 150), ("head.deb", 70)] {
        fs::write(case.path("me/Downloads").join(name), &whole[..length]).unwrap();
    }
    let mut wrong = whole.clone();
    wrong[140..160].fill(0xff);
    fs::write(case.path("me/Downloads/wrong.deb"), wrong).unwrap();
    let offered = case.offered();
    let offered: Vec<_> = offered.iter().map(|(name, _)| &**name).collect();
    let mut expected = [&names[..], &["whole.deb"]].concat();
    expected.sort();
    assert_eq!(offered, expected);
}

/// A tar archive with one file.
fn archive(name: &str, text: &str) -> Vec<u8> {
    let mut archive = vec![0; 512];
    archive[..name.len()].copy_from_slice(name.as_bytes());
    let size = format!("{:011o}", text.len());
    archive[124..135].copy_from_slice(size.as_bytes());
    archive[156] = b'0';
    archive.extend(text.as_bytes());
    archive.resize(archive.len().next_multiple_of(512), 0);
    archive
}

const FIELDS: &str = "Package: app\nVersion: 1.0\nArchitecture: all\n";

#[test]
fn unclear_output_never_counts() {
    let end = [0; 1024];
    let good = archive("./control", FIELDS);
    let with = |fields: &str| archive("./control", fields);
    let mut too_long = good.clone();
    too_long[124..135].copy_from_slice(b"77777777777");
    let mut link = good.clone();
    link[156] = b'2';
    for (name, output, code, is_offered) in [
        ("good", [&good[..], &end].concat(), 0, true),
        (
            "after another",
            [&archive("./md5sums", "x"), &good[..], &end].concat(),
            0,
            true,
        ),
        ("failed", [&good[..], &end].concat(), 2, false),
        ("nothing", Vec::new(), 0, false),
        ("no archive", b"hello".repeat(500), 0, false),
        ("twice", [&good[..], &good, &end].concat(), 0, false),
        ("other file", archive("./postinst", FIELDS), 0, false),
        ("too long", too_long, 0, false),
        ("link", link, 0, false),
        (
            "no version",
            with("Package: app\nArchitecture: all\n"),
            0,
            false,
        ),
        (
            "two versions",
            with(&format!("{FIELDS}Version: 0.1\n")),
            0,
            false,
        ),
        (
            "codes",
            with("Package: app\nVersion: 1\u{1b}[31m\nArchitecture: all\n"),
            0,
            false,
        ),
        (
            "spaces",
            with("Package: app\nVersion: 1 0\nArchitecture: all\n"),
            0,
            false,
        ),
        (
            "too much",
            [&good[..], &vec![0; 11_000_000]].concat(),
            0,
            false,
        ),
    ] {
        let case = Case::with_program(&format!("cat \"$0.out\"; exit {code}"));
        fs::write(case.path("usr/bin/dpkg-deb.out"), output).unwrap();
        case.installed(&[("app", "2.0", "all", OK)]);
        case.fake_deb("a.deb");
        assert_eq!(case.offered().len(), usize::from(is_offered), "{name}");
    }
}

/// Whether a process of this group is alive. In a container, dead ones can stay listed for ever.
fn is_running(group: &str) -> bool {
    let processes = fs::read_dir("/proc").unwrap().flatten();
    let stats = processes.filter_map(|one| fs::read_to_string(one.path().join("stat")).ok());
    let mut stats = stats.filter(|stat| {
        // The name before it can contain anything.
        let (_, rest) = stat.rsplit_once(") ").unwrap();
        let fields: Vec<_> = rest.split(' ').collect();
        !matches!(fields[0], "Z" | "X") && fields[2] == group
    });
    stats.next().is_some()
}

#[test]
fn a_slow_program_is_stopped_with_what_it_started() {
    // It hangs, never stops printing, or closes its output and goes on.
    for (script, is_quick) in [
        ("echo $$ >> \"$0.log\"; sleep 77", false),
        ("echo $$ >> \"$0.log\"; yes", true),
        ("echo $$ >> \"$0.log\"; exec >&-; sleep 77", false),
    ] {
        let case = Case::with_program(script);
        case.installed(&[("app", "2.0", "all", OK)]);
        for name in ["a.deb", "b.deb", "c.deb"] {
            case.fake_deb(name);
        }
        let start = Instant::now();
        assert_eq!(case.offered(), []);
        // One time limit for all three.
        assert!(start.elapsed() < Duration::from_secs(8), "{script}");
        let log = fs::read_to_string(case.path("usr/bin/dpkg-deb.log")).unwrap();
        assert_eq!(
            log.lines().count(),
            if is_quick { 3 } else { 1 },
            "{script}"
        );
        for group in log.lines() {
            // It takes a moment until they are gone.
            while is_running(group) {
                assert!(start.elapsed() < Duration::from_secs(8), "{script}");
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[test]
fn it_runs_only_like_this_and_only_for_what_can_go() {
    let script = "{ tr '\\0' '\\n' < /proc/$$/environ; readlink /proc/$$/fd/0; pwd
        printf '<%s>' \"$@\"; } >> \"$0.log\"";
    let case = Case::with_program(script);
    let log = case.path("usr/bin/dpkg-deb.log");
    let path = case.fake_deb("-a b.deb");
    case.offered();
    let expected = format!(
        "LC_ALL=C\n/dev/null\n/\n<--ctrl-tarfile><{}>",
        path.display()
    );
    assert_eq!(fs::read_to_string(&log).unwrap(), expected);
    fs::remove_file(&log).unwrap();
    fs::remove_file(path).unwrap();

    // Not for any of these.
    fs::write(case.path("me/Downloads/text.deb"), "hello").unwrap();
    fs::write(case.path("me/Downloads/x.rpm"), b"\xed\xab\xee\xdb").unwrap();
    case.fake_deb("unfinished.deb");
    case.fake_deb("unfinished.deb.part");
    case.fake_deb("ruled.deb");
    fs::create_dir_all(case.path("me/.config/purgd")).unwrap();
    let rules = "[[entry]]\npath = '~/Downloads/ruled.deb'\nprotect = true\n";
    fs::write(case.path("me/.config/purgd/rules.toml"), rules).unwrap();
    symlink(
        case.fake_deb("../elsewhere.deb"),
        case.path("me/Downloads/link.deb"),
    )
    .unwrap();
    let open = File::open(case.fake_deb("open.deb")).unwrap();
    let mut other = Command::new("sleep").arg("60").stdin(open).spawn().unwrap();
    case.offered();
    other.kill().unwrap();
    other.wait().unwrap();
    assert!(!log.exists(), "{}", fs::read_to_string(log).unwrap());
    // And without the program.
    fs::remove_file(case.program()).unwrap();
    assert_eq!(case.offered(), []);
}

#[test]
fn a_file_that_changes_meanwhile_waits() {
    for (change, is_offered) in [
        ("", true),
        ("; echo >> \"$2\"", false),
        ("; touch \"$2\"", false),
    ] {
        let case = Case::with_program(&format!("cat \"$0.out\"{change}"));
        let output = [&archive("./control", FIELDS)[..], &[0; 1024]].concat();
        fs::write(case.path("usr/bin/dpkg-deb.out"), output).unwrap();
        case.installed(&[("app", "2.0", "all", OK)]);
        case.fake_deb("a.deb");
        assert_eq!(case.offered().len(), usize::from(is_offered), "{change}");
    }
}

/// `dpkg-deb`, which is part of the system. Files that a scan finds are only data.
#[test]
fn only_one_place_runs_a_program() {
    let mut folders = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
    let mut found = Vec::new();
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            let text = fs::read_to_string(&path).unwrap_or_default();
            // Tests may ask the real dpkg.
            let text = text.split("#[cfg(test)]").next().unwrap();
            let words = [
                "std::process",
                "process::Command",
                "Command::new",
                "execve",
                "fork(",
            ];
            if words.iter().any(|word| text.contains(word)) {
                found.push(path);
            }
        }
    }
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].ends_with("src/dpkg/run.rs"));
}
