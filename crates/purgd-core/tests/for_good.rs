//! What belongs to the system goes for good: only what was shown, only by its own tool, and only
//! after a yes. No test starts a real tool: see `purgd-fixtures/bin`.

mod common;

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::SystemTime;

use common::{MB, disk, engine, home, write_rules};
use purgd_core::clean::Plan;
use purgd_core::engine::{Cleaned, Engine};
use purgd_core::store::{Action, Status, What};
use purgd_fixtures::Fixture;

const DEB: &str = "var/cache/apt/archives/a_1_all.deb";
const CRASH: &str = "var/crash/a.crash";
const LOG: &str = "var/log/journal/0123456789abcdef0123456789abcdef";
const RUNTIME: &str = "me/.local/share/flatpak/runtime/org.gnome.Platform/x86_64/47";

fn computer() -> Fixture {
    let tools = ["rm", "journalctl", "dnf5"];
    let fixture = tools
        .iter()
        .fold(Fixture::new().with_apps(), |all, tool| all.with_tool(tool));
    // As the system has them, whatever the user running this lets others write.
    fs::create_dir_all(fixture.root().join("var/crash")).unwrap();
    for path in ["", "var", "var/crash"] {
        let path = fixture.root().join(path);
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fixture
}

fn with_kernels(mut fixture: Fixture) -> Fixture {
    let now = SystemTime::now();
    for version in ["7.0.0-1", "7.0.0-2", "7.0.0-3", "7.0.0-4"] {
        fixture = fixture
            .file(&format!("boot/vmlinuz-{version}"), 2 * MB, now)
            .file(&format!("usr/lib/modules/{version}/modules.dep"), MB, now)
            .with_package(&format!("linux-image-{version}"), "", &[]);
    }
    fixture.text("proc/sys/kernel/osrelease", "7.0.0-4")
}

/// The user ticked all of the system, and said yes if `is_asked`.
fn planned(engine: &Engine, is_asked: bool) -> Plan {
    let found = engine.scan(&|_| {}).unwrap();
    let findings = found.report().items.into_iter().enumerate();
    let of_system = findings.filter(|(_, item)| item.finding.goes_for_good());
    let items: HashSet<_> = of_system.map(|(i, _)| i).collect();
    found.plan(&items, is_asked).unwrap()
}

fn clean(engine: &Engine, plan: &Plan) -> Vec<Cleaned> {
    // Nothing of it is for the Trash.
    assert_eq!(engine.clean(plan, &mut |_| {}).unwrap(), []);
    let rounds = plan.of_system().into_iter();
    rounds
        .map(|items| engine.clean_system(&items, &|| {}))
        .collect()
}

fn actions(cleaned: &[Cleaned]) -> Vec<&Action> {
    cleaned
        .iter()
        .flat_map(|cleaned| &cleaned.actions)
        .collect()
}

fn why(action: &Action) -> String {
    match &action.result {
        Status::Failed(why) => why.to_string(),
        other => format!("{other:?}"),
    }
}

#[test]
fn each_tool_deletes_what_was_shown_and_it_is_measured() {
    let now = SystemTime::now();
    let archived = format!("{LOG}/system@0000000000000010-0123456789abcdef.journal~");
    let fixture = with_kernels(computer())
        .file(DEB, 2 * MB, now)
        .file("var/cache/apt/archives/lock", 10, now)
        .file("var/cache/libdnf5/fedora/packages/a.rpm", 3 * MB, now)
        .file("var/cache/pacman/pkg/gone-1-1-any.pkg.tar.zst", 4 * MB, now)
        .text("etc/pacman.conf", "[options]\n")
        .with_pacman_package("tool", &["usr/bin/tool"])
        .file(CRASH, 5 * MB, now)
        .file("var/crash/notes.txt", 10, now)
        .dir(LOG);
    for (name, megas) in [(&*format!("{LOG}/system.journal"), 490), (&archived, 20)] {
        let file = fs::File::create(fixture.root().join(name)).unwrap();
        rustix::fs::fallocate(&file, rustix::fs::FallocateFlags::empty(), 0, megas << 20).unwrap();
    }
    let engine = engine(&fixture);
    let plan = planned(&engine, true);
    let sizes: Vec<_> = plan.ready().map(|item| item.bytes).collect();
    let cleaned = clean(&engine, &plan);
    let all = actions(&cleaned);
    let names: Vec<_> = all
        .iter()
        .map(|action| action.item.as_deref().unwrap())
        .collect();
    let expected = [
        "APT package files",
        "DNF package files",
        "Pacman package files",
        "System log",
        "Crash reports",
        "Old kernel",
        "Old kernel",
    ];
    assert_eq!(names, expected);
    for (action, size) in all.iter().zip(sizes) {
        assert_eq!((action.what, &action.result), (What::Delete, &Status::Done));
        // Only the home is scanned here, so the modules of a kernel aren't in the size.
        let modules = if action.item.as_deref() == Some("Old kernel") {
            MB
        } else {
            0
        };
        let more = action.bytes.checked_sub(size + modules).unwrap();
        assert!(more < 50_000, "{action:?} {size}");
    }
    let is_there = |path: &str| fixture.root().join(path).exists();
    assert!(!is_there(DEB) && !is_there(CRASH) && !is_there(&archived));
    for path in ["var/cache/apt/archives/lock", "var/crash/notes.txt"] {
        assert!(is_there(path), "{path}");
    }
    assert!(!is_there("boot/vmlinuz-7.0.0-2") && is_there("boot/vmlinuz-7.0.0-3"));
    // Both kernels at once.
    let removed = fs::read_to_string(fixture.root().join("removed")).unwrap();
    assert_eq!(removed.lines().count(), 1, "{removed}");

    // Safety rule 10.
    let history = engine.history().unwrap();
    let sum: u64 = all.iter().map(|action| action.bytes).sum();
    assert_eq!(history.freed_bytes, sum);
    assert!(
        history
            .runs
            .iter()
            .all(|run| run.is_known && run.error.is_none())
    );
}

/// Without a password, and only the runtimes of the question.
#[test]
fn flatpak_deletes_the_unused_runtimes_of_the_user() {
    let now = SystemTime::now();
    let fixture = Fixture::new()
        .with_tool("flatpak")
        .file("me/.local/share/flatpak/repo/config", 0, now)
        .file(&format!("{RUNTIME}/c1/lib"), 3 * MB, now)
        .text(&format!("{RUNTIME}/c1/metadata"), "[Runtime]\n")
        .symlink(&format!("{RUNTIME}/active"), "c1");
    let engine = engine(&fixture);
    let plan = planned(&engine, true);
    let cleaned = clean(&engine, &plan);
    let [action] = actions(&cleaned)[..] else {
        panic!("another number");
    };
    assert_eq!(action.result, Status::Done);
    assert!(action.bytes >= 3 * MB && !fixture.root().join(RUNTIME).exists());

    // An app that needs one came since.
    let fixture = fixture
        .file(&format!("{RUNTIME}/c1/lib"), 3 * MB, now)
        .text(&format!("{RUNTIME}/c1/metadata"), "[Runtime]\n")
        .symlink(&format!("{RUNTIME}/active"), "c1");
    let plan = planned(&engine, true);
    let app = "me/.local/share/flatpak/app/org.example.App/x86_64/stable";
    let runtime = "[Application]\nruntime=org.gnome.Platform/x86_64/47\n";
    let fixture = fixture
        .text(&format!("{app}/c2/metadata"), runtime)
        .symlink(&format!("{app}/active"), "c2");
    let cleaned = clean(&engine, &plan);
    assert!(why(actions(&cleaned)[0]).contains("changed"));
    assert!(fixture.root().join(RUNTIME).exists());
}

/// What only the user doesn't need any more can be needed by an app of the system.
#[test]
fn each_flatpak_installation_only_loses_its_own_runtimes() {
    let now = SystemTime::now();
    let (system, user) = ("var/lib/flatpak", "me/.local/share/flatpak");
    let runtime = |of: &str, version| format!("{of}/runtime/org.gnome.Platform/x86_64/{version}");
    let app = format!("{system}/app/org.example.App/x86_64/stable");
    let mut fixture = Fixture::new()
        .with_tool("flatpak")
        .file(&format!("{system}/repo/config"), 0, now)
        .file(&format!("{user}/repo/config"), 0, now)
        .text(
            &format!("{app}/c2/metadata"),
            "[Application]\nruntime=org.gnome.Platform/x86_64/47\n",
        )
        .symlink(&format!("{app}/active"), "c2");
    for path in [runtime(system, 46), runtime(system, 47), runtime(user, 47)] {
        fixture = fixture
            .file(&format!("{path}/c1/lib"), 3 * MB, now)
            .text(&format!("{path}/c1/metadata"), "[Runtime]\n")
            .symlink(&format!("{path}/active"), "c1");
    }
    let engine = engine(&fixture);
    let plan = planned(&engine, true);
    assert_eq!(plan.of_system().len(), 2);
    let cleaned = clean(&engine, &plan);
    let all = actions(&cleaned);
    assert!(
        all.len() == 2 && all.iter().all(|action| action.result == Status::Done),
        "{all:?}"
    );
    let is_there = |path: String| fixture.root().join(path).exists();
    assert!(!is_there(runtime(user, 47)) && !is_there(runtime(system, 46)));
    assert!(is_there(runtime(system, 47)));
}

/// Safety rule 3.
#[test]
fn without_a_yes_nothing_of_the_system_goes() {
    let fixture = with_kernels(computer()).file(DEB, 2 * MB, SystemTime::now());
    let engine = engine(&fixture);
    let plan = planned(&engine, false);
    assert!(plan.items.len() == 3 && plan.of_system().is_empty());
    clean(&engine, &plan);
    assert!(fixture.root().join(DEB).exists());
}

#[test]
fn after_a_no_to_the_password_it_stays() {
    let fixture = with_kernels(computer())
        .file(DEB, 2 * MB, SystemTime::now())
        .text("password", "echo asked >> \"$root/asked\"; exit 126");
    let engine = engine(&fixture);
    let plan = planned(&engine, true);
    let kernels = plan.of_system().pop().unwrap();
    let cleaned = engine.clean_system(&kernels, &|| panic!("it didn't start"));
    let why = cleaned.refusal.unwrap().error;
    assert!(
        cleaned.actions.is_empty() && why.contains("cancelled"),
        "{why}"
    );
    let asked = fs::read_to_string(fixture.root().join("asked")).unwrap();
    assert_eq!(asked.lines().count(), 1);
    assert!(fixture.root().join("boot/vmlinuz-7.0.0-1").exists());
    let history = engine.history().unwrap();
    assert_eq!((history.freed_bytes, history.runs.len()), (0, 2));
    assert!(history.runs[0].error.is_some());
}

/// Safety rule 4: the question can be open for long.
#[test]
fn what_changed_since_it_was_shown_stays() {
    let now = SystemTime::now();
    let fixture = with_kernels(computer())
        .file(CRASH, 2 * MB, now)
        .file("var/crash/b.crash", 2 * MB, now)
        .file("var/crash/c.crash", 2 * MB, now)
        .file("me/precious", MB, now);
    let engine = engine(&fixture);
    let plan = planned(&engine, true);
    let root = fixture.root().to_owned();
    // A link in the place of a report, and a new report.
    fs::remove_file(root.join("var/crash/b.crash")).unwrap();
    symlink(root.join("me/precious"), root.join("var/crash/b.crash")).unwrap();
    let fixture = fixture
        .file("var/crash/new.crash", 2 * MB, now)
        // The computer was started again with an old kernel.
        .text("proc/sys/kernel/osrelease", "7.0.0-1");
    let cleaned = clean(&engine, &plan);
    let all = actions(&cleaned);
    assert_eq!(all[0].result, Status::Done);
    for name in ["b.crash", "new.crash"] {
        let path = root.join("var/crash").join(name);
        assert!(fs::symlink_metadata(path).is_ok(), "{name}");
    }
    assert!(root.join("me/precious").exists() && !root.join("var/crash/c.crash").exists());
    let results: Vec<_> = all[1..]
        .iter()
        .map(|action| (&action.path, why(action)))
        .collect();
    let stays = results
        .iter()
        .find(|(path, _)| path.ends_with("vmlinuz-7.0.0-1"))
        .unwrap();
    assert!(stays.1.contains("changed"), "{results:?}");
    assert!(root.join("boot/vmlinuz-7.0.0-1").exists());
    assert!(!root.join("boot/vmlinuz-7.0.0-2").exists());
    drop(fixture);
}

#[test]
fn a_tool_that_does_nothing_or_fails_is_no_success() {
    let now = SystemTime::now();
    let fixture = with_kernels(computer())
        .file(DEB, 2 * MB, now)
        .text("dpkg-fails", "");
    let tool = fixture.root().join("usr/bin/apt-get");
    fs::remove_file(&tool).unwrap();
    fs::write(&tool, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    let engine = engine(&fixture);
    let cleaned = clean(&engine, &planned(&engine, true));
    let all = actions(&cleaned);
    assert_eq!(why(all[0]), "apt-get deleted nothing.");
    for action in &all[1..] {
        let why = why(action);
        assert!(
            why.starts_with("dpkg couldn't delete it. the disk is full."),
            "{why}"
        );
        assert!(
            why.contains("sudo dpkg --purge -- linux-image-7.0.0-"),
            "{why}"
        );
    }
    assert!(all.iter().all(|action| action.bytes == 0));
    assert_eq!(engine.history().unwrap().freed_bytes, 0);
}

#[test]
fn a_stop_counts_until_the_tool_starts() {
    let fixture = computer().file(DEB, 2 * MB, SystemTime::now());
    let engine = engine(&fixture);
    let plan = planned(&engine, true);
    engine.stop.store(true, Ordering::Relaxed);
    let cleaned = clean(&engine, &plan).pop().unwrap();
    assert!(cleaned.actions.is_empty() && cleaned.refusal.is_some());
    assert!(fixture.root().join(DEB).exists());
    // Once it runs, it isn't stopped halfway.
    engine.stop.store(false, Ordering::Relaxed);
    let fixture = fixture.text("usr/bin/slow", "");
    let tool = fixture.root().join("usr/bin/apt-get");
    fs::remove_file(&tool).unwrap();
    let text = format!(
        "#!/bin/sh\nsleep 0.3\nrm '{}'\n",
        fixture.root().join(DEB).display()
    );
    fs::write(&tool, text).unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    let items = &plan.of_system()[0];
    let cleaned = engine.clean_system(items, &|| engine.stop.store(true, Ordering::Relaxed));
    assert!(engine.stop.load(Ordering::Relaxed));
    assert_eq!(cleaned.actions[0].result, Status::Done);
}

/// Safety rule 10: without a log, nothing is deleted.
#[test]
fn without_a_log_nothing_goes_for_good() {
    let fixture = computer().file(DEB, 2 * MB, SystemTime::now());
    let engine = engine(&fixture);
    let plan = planned(&engine, true);
    let data = home(&fixture).join(".local/share/purgd");
    let _ = fs::remove_dir_all(&data);
    fs::create_dir_all(data.parent().unwrap()).unwrap();
    fs::write(&data, "").unwrap();
    let cleaned = engine.clean_system(&plan.of_system()[0], &|| {});
    assert!(cleaned.actions.is_empty() && cleaned.refusal.is_some());
    assert!(fixture.root().join(DEB).exists());
}

/// Two older versions of one snap, with data in the home.
fn with_snaps(fixture: Fixture) -> Fixture {
    let now = SystemTime::now();
    fixture
        .file("var/lib/snapd/snaps/web_11.snap", 2 * MB, now)
        .file("var/lib/snapd/snaps/web_12.snap", 2 * MB, now)
        .file("var/lib/snapd/snaps/web_15.snap", 2 * MB, now)
        .file("me/snap/web/11/a", MB, now)
        .symlink("snap/web/current", "15")
}

/// Stands in for snapd: these answers, one after the other. A version goes if the answer is about a
/// change. Returns what it was asked.
fn snapd(root: &Path, answers: &[&'static str]) -> Receiver<String> {
    fs::create_dir_all(root.join("run")).unwrap();
    let listener = UnixListener::bind(root.join("run/snapd.socket")).unwrap();
    let (root, answers) = (root.to_owned(), answers.to_vec());
    let (sender, receiver) = channel();
    thread::spawn(move || {
        for answer in answers {
            let (mut purgd, _) = listener.accept().unwrap();
            let (mut text, mut part) = (String::new(), [0; 4096]);
            while !text.ends_with('}') && !(text.starts_with("GET") && text.ends_with("\r\n\r\n")) {
                let length = purgd.read(&mut part).unwrap();
                text += std::str::from_utf8(&part[..length]).unwrap();
            }
            if answer.contains("Done") {
                let last = fs::read_to_string(root.join("last")).unwrap();
                fs::remove_file(root.join(format!("var/lib/snapd/snaps/web_{last}.snap"))).unwrap();
                let _ = fs::remove_dir_all(root.join(format!("me/snap/web/{last}")));
            }
            if let Some((_, revision)) = text.split_once("\"revision\":\"") {
                fs::write(root.join("last"), revision.trim_end_matches("\"}")).unwrap();
            }
            sender.send(text).unwrap();
            write!(purgd, "HTTP/1.0 200 OK\r\nX: y\r\n\r\n{answer}").unwrap();
        }
    });
    receiver
}

const ACCEPTED: &str = r#"{"status-code":202,"change":"7"}"#;
const DOING: &str = r#"{"result":{"ready":false,"status":"Doing"}}"#;
const DONE: &str = r#"{"result":{"ready":true,"status":"Done"}}"#;

/// Safety rule 7: nothing but the old versions in the question.
#[test]
fn snapd_is_only_asked_for_the_old_versions() {
    let fixture = with_snaps(computer());
    let asked = snapd(&fixture.root(), &[ACCEPTED, DOING, DONE, ACCEPTED, DONE]);
    let engine = engine(&fixture);
    let plan = planned(&engine, true);
    let cleaned = clean(&engine, &plan);
    let all = actions(&cleaned);
    assert!(
        all.len() == 2 && all.iter().all(|action| action.result == Status::Done),
        "{all:?}"
    );
    assert!(all.iter().any(|action| action.bytes >= 3 * MB));
    let texts: Vec<_> = asked.try_iter().collect();
    let posts: Vec<_> = texts
        .iter()
        .filter(|text| text.starts_with("POST"))
        .collect();
    let mut bodies = Vec::new();
    for post in &posts {
        assert!(
            post.starts_with("POST /v2/snaps/web HTTP/1.0\r\n"),
            "{post}"
        );
        assert!(post.contains("X-Allow-Interaction: true\r\n"));
        bodies.push(post.split_once("\r\n\r\n").unwrap().1);
    }
    bodies.sort_unstable();
    let body = |revision| format!(r#"{{"action":"remove","revision":"{revision}"}}"#);
    assert_eq!(bodies, [body(11), body(12)]);
    let gets = texts
        .iter()
        .filter(|text| text.starts_with("GET /v2/changes/7 "));
    assert_eq!(gets.count(), 3);
    assert!(
        fixture
            .root()
            .join("var/lib/snapd/snaps/web_15.snap")
            .exists()
    );
}

#[test]
fn what_snapd_refuses_stays() {
    for (answer, is_final, text) in [
        (
            r#"{"status-code":403,"result":{"message":"cancelled","kind":"auth-cancelled"}}"#,
            true,
            "The question for the password was cancelled.",
        ),
        (
            r#"{"status-code":401,"result":{"message":"access denied"}}"#,
            true,
            "Your system didn't allow it.",
        ),
        (
            r#"{"status-code":400,"result":{"message":"cannot remove active revision 11"}}"#,
            false,
            "snapd couldn't remove it. cannot remove active revision 11.",
        ),
        (
            r#"{"status-code":202,"change":"7/../../x"}"#,
            false,
            "snapd couldn't remove it.",
        ),
        ("not JSON", false, "snapd couldn't remove it."),
    ] {
        let fixture = with_snaps(computer());
        let asked = snapd(&fixture.root(), &[answer, answer]);
        let engine = engine(&fixture);
        let plan = planned(&engine, true);
        let cleaned = clean(&engine, &plan).pop().unwrap();
        // Nobody is asked for the password again after a no.
        assert_eq!(asked.try_iter().count(), if is_final { 1 } else { 2 });
        let why = match is_final {
            true => cleaned.refusal.unwrap().to_string(),
            false => why(&cleaned.actions[0]),
        };
        assert!(why.starts_with(text), "{why}");
        assert!(
            fixture
                .root()
                .join("var/lib/snapd/snaps/web_11.snap")
                .exists()
        );
    }
}

/// snapd only says no after the password, so purgd looks before it asks.
#[test]
fn a_snap_version_that_changed_is_never_asked_for() {
    for change in 0..4 {
        let fixture = with_snaps(computer());
        let root = fixture.root().to_owned();
        let asked = snapd(&root, &[ACCEPTED, DONE]);
        let engine = engine(&fixture);
        let plan = planned(&engine, true);
        let current = root.join("snap/web/current");
        match change {
            // The user went back to it, or the snap was turned off.
            0 => {
                fs::remove_file(&current).unwrap();
                symlink("11", &current).unwrap();
            }
            1 => fs::remove_file(&current).unwrap(),
            2 => {
                let rule = "[[entry]]\npath = '~/snap/web'\nprotect = true\n";
                write_rules(&fixture, rule);
            }
            _ => {
                for revision in [11, 12] {
                    let file = format!("var/lib/snapd/snaps/web_{revision}.snap");
                    fs::remove_file(root.join(file)).unwrap();
                }
            }
        }
        let cleaned = clean(&engine, &plan).pop().unwrap();
        assert_eq!(asked.try_iter().count(), 0, "{change}");
        assert_eq!(cleaned.actions.len(), 2);
        let is_done = |action: &Action| action.result == Status::Done;
        assert!(!cleaned.actions.iter().any(is_done), "{change}");
    }
}

/// The amber sign means the same everywhere.
#[test]
fn what_goes_for_good_is_in_the_sum_of_what_needs_a_look() {
    let fixture = computer().file(DEB, 2 * MB, SystemTime::now());
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let size = disk(&fixture.root().join(DEB));
    assert_eq!((report.review.items, report.review.bytes), (1, size));
}
