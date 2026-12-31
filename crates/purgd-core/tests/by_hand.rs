//! Apps in a folder of their own, which no package tool installed.

mod common;

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::SystemTime;

use common::{engine, home, moved, write_rules};
use purgd_core::clean::Plan;
use purgd_core::engine::{Engine, Failure, Found, Row};
use purgd_core::platform::{OpenFiles, PlatformError};
use purgd_core::store::Status;
use purgd_fixtures::{Fixture, Running, start};

const FOLDER: &str = "usr/local/lib/vicinae";
const UNITS: &str = "usr/local/lib/systemd";
const MENU: &str = "usr/local/share/applications";
const HOME_MENU: &str = "me/.local/share/applications";
/// All that goes with it, in this order.
const PARTS: [&str; 5] = [
    "usr/local/lib/systemd/user/vicinae.service",
    "usr/local/share/applications/vicinae-url-handler.desktop",
    "usr/local/share/applications/vicinae.desktop",
    "usr/local/bin/vicinae",
    FOLDER,
];

fn leaving<'e>(engine: &'e Engine, name: &str) -> Result<Found<'e>, Failure> {
    engine.leaving(&engine.apps(&[name.to_owned()])?.concat())
}

fn plan_all(found: &Found) -> Plan {
    let items: HashSet<_> = found.apps[0].items.iter().copied().collect();
    found.plan(&items, true).unwrap()
}

fn vicinae() -> Fixture {
    Fixture::new().with_apps().with_script_app()
}

fn entry(lines: &str) -> String {
    format!("[Desktop Entry]\nType=Application\n{lines}\n")
}

/// In `~/.local/zed.app`, with a link for its program.
fn zed(folder: &str) -> Fixture {
    let fixture = Fixture::new().with_apps();
    let program = home(&fixture).join(folder).join("bin/zed");
    let lines = "Name=Zed\nStartupWMClass=dev.zed.Zed\nExec=";
    let more = "%U\n[Desktop Action New]\nExec=";
    let text = entry(&format!("{lines}{0} {more}{0} --new", program.display()));
    fixture
        .file(
            &format!("me/{folder}/bin/zed"),
            3_000_000,
            SystemTime::now(),
        )
        .text(&format!("me/{folder}/libexec/editor"), "a program")
        .text(&format!("{HOME_MENU}/dev.zed.Zed.desktop"), &text)
        .symlink("me/.local/bin/zed", program)
        .file("me/.config/zed/settings", 2_000_000, SystemTime::now())
}

/// What `purgd remove` would be for each row of what apps keep.
fn commands(engine: &Engine) -> Vec<String> {
    let found = engine.scan(&|_| {}).unwrap();
    let Some(Row::Around(all)) = found.kept_by_apps(&found.report()) else {
        return Vec::new();
    };
    let rows = all.rows.iter().map(|row| match row {
        Row::Kept(kept) => kept.command.clone(),
        _ => panic!("another row"),
    });
    rows.collect()
}

/// It stays, for a reason that has this, and has no row.
fn stays(fixture: Fixture, name: &str, why: &str) {
    let fixture = fixture.closed();
    let engine = engine(&fixture);
    let Err(error) = leaving(&engine, name) else {
        panic!("it can go, but: {why}");
    };
    assert!(error.error.contains(why), "{why}: {}", error.error);
    assert!(
        !commands(&engine).contains(&format!("purgd remove {name}")),
        "{why}"
    );
}

#[test]
fn an_app_of_a_script_goes_with_its_service_entries_and_links() {
    let fixture = vicinae()
        // What the user made for its service stays, and doesn't keep it.
        .text(
            "me/.config/systemd/user/vicinae.service.d/mine.conf",
            "[Service]\nExecStartPre=/usr/local/bin/vicinae clean\n",
        )
        .symlink(
            "me/.config/systemd/user/default.target.wants/vicinae.service",
            "/usr/local/lib/systemd/user/vicinae.service",
        )
        .text(
            "etc/systemd/system/other.service",
            "[Service]\nExecStart=/opt/vicinae-2/a\n",
        )
        .text("usr/local/share/vicinae/theme", "stays")
        .closed();
    let engine = engine(&fixture);
    assert!(commands(&engine).contains(&"purgd remove vicinae".to_owned()));
    let found = leaving(&engine, "vicinae").unwrap();
    let app = &found.apps[0].app;
    assert!(app.is_by_root() && app.why_not_now().is_none());
    let plan = plan_all(&found);
    let item = plan.ready().next().unwrap();
    let action = engine.remove(item, &|| {}).unwrap();
    assert_eq!(action.result, Status::Done);
    assert!(action.bytes >= 5_000_000);
    let told = fs::read_to_string(fixture.root().join("removed")).unwrap();
    let parts = PARTS.map(|part| fixture.root().join(part).display().to_string());
    assert_eq!(told.trim_end(), parts.join(" "));
    assert!(parts.iter().all(|part| fs::symlink_metadata(part).is_err()));
    assert!(
        fixture
            .root()
            .join("usr/local/share/vicinae/theme")
            .exists()
    );
    assert_eq!(
        moved(&engine, &plan),
        [home(&fixture).join(".config/vicinae")]
    );
}

#[test]
fn what_starts_something_in_its_folder_keeps_it() {
    let start = "ExecStart=/usr/local/bin/vicinae";
    let unit = |text: &str| format!("[Service]\n{text}\n");
    let own = PARTS[0];
    let system = format!("{UNITS}/system");
    for (path, text) in [
        // Other services, also only in their text.
        ("etc/systemd/system/other.service", unit(start)),
        ("etc/systemd/user/vicinae.service", unit(start)),
        ("me/.config/systemd/user/vicinae.service", unit(start)),
        (
            "usr/lib/systemd/system/a.service",
            unit("ExecStart=sh -c '/usr/local/lib/vicinae/AppRun'"),
        ),
        ("etc/systemd/system/a.service.d/b.conf", unit(start)),
        (&*format!("{system}/other.service"), unit(start)),
        (&*format!("{system}/vicinae.timer"), unit(start)),
        // Its own does more than start it.
        (own, unit(&format!("{start}\nExecStop=/usr/bin/other"))),
        (own, unit(&format!("{start} ; /usr/bin/other"))),
        (own, unit(&format!("{start} \\\n ; /usr/bin/other"))),
        // Other entries.
        (
            "usr/share/applications/a.desktop",
            entry("Name=A\nExec=/usr/local/bin/vicinae"),
        ),
        (
            &*format!("{HOME_MENU}/a.desktop"),
            entry("Name=A\nExec=vicinae a"),
        ),
        (
            &*format!("{MENU}/a.desktop"),
            entry("Name=A\nExec=/usr/local/lib/vicinae/AppRun2"),
        ),
        (
            &*format!("{MENU}/a.desktop"),
            entry("Name=A\nExec=sh -c \"/usr/local/lib/vicinae/b\""),
        ),
        (
            &*format!("{MENU}/a.desktop"),
            entry("Name=A\nExec=vicinae\n[Desktop Action b]\nExec=b"),
        ),
    ] {
        let fixture = vicinae()
            .text("usr/local/lib/vicinae/AppRun2", "")
            .text(path, &text);
        stays(fixture, "vicinae", " starts something in its folder too.");
    }
}

#[test]
fn a_script_that_starts_it_keeps_it() {
    let script = "#!/bin/sh\nexec /usr/local/lib/vicinae/AppRun \"$@\"\n";
    let by_link = "#!/bin/sh\n/usr/local/bin/vicinae open\n";
    for (path, text) in [
        ("usr/local/bin/mine", script),
        ("usr/local/bin/mine", by_link),
        ("me/.local/bin/mine", script),
    ] {
        let why = format!("{path} starts something in its folder too.");
        stays(vicinae().text(path, text), "vicinae", &why);
    }
    // A program isn't a script, and this one is about something else.
    let fixture = vicinae()
        .text("usr/local/bin/program", &script[1..])
        .text(
            "usr/local/bin/other",
            "#!/bin/sh\n/usr/local/lib/vicinae-2/a\n",
        )
        .closed();
    assert!(leaving(&engine(&fixture), "vicinae").is_ok());
}

#[test]
fn what_cannot_be_read_keeps_an_app_of_the_system() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let service = "me/.config/systemd/user/other.service";
    for path in [
        "etc/systemd/system/other.service",
        "etc/systemd/system/other.service.d/a.conf",
        "usr/share/applications/other.desktop",
        "usr/local/bin/other",
        service,
    ] {
        let fixture = vicinae().text(path, "");
        let file = fixture.root().join(path);
        fs::set_permissions(file, PermissionsExt::from_mode(0o000)).unwrap();
        stays(fixture, "vicinae", &format!("{path}."));
    }
    let fixture = vicinae()
        .dir("etc/systemd/system")
        .symlink("usr/local/bin/gone", "nothing")
        .closed();
    let engine_of = engine(&fixture);
    assert!(leaving(&engine_of, "vicinae").is_ok());
    let folder = fixture.root().join("etc/systemd/system");
    fs::set_permissions(&folder, PermissionsExt::from_mode(0o300)).unwrap();
    let why = leaving(&engine_of, "vicinae").err().unwrap().error;
    assert!(why.ends_with("etc/systemd/system."), "{why}");
    // In the home it can come back from the Trash.
    let fixture = zed("zed.app").text(service, "");
    let file = fixture.root().join(service);
    fs::set_permissions(file, PermissionsExt::from_mode(0o000)).unwrap();
    assert!(leaving(&engine(&fixture), "zed").is_ok());
}

#[test]
fn a_folder_of_the_system_has_to_be_certain() {
    let inside = format!("{FOLDER}/usr/bin/vicinae");
    for package in [FOLDER, &*inside, PARTS[3], PARTS[0]] {
        let path = format!("/{package}");
        let fixture = vicinae().text("var/lib/dpkg/info/other.list", &format!("/.\n{path}\n"));
        let engine = engine(&fixture.closed());
        assert!(leaving(&engine, "vicinae").is_err(), "{package}");
    }
    let of_pacman = vicinae().with_pacman_package("other", &[&inside]).closed();
    assert!(leaving(&engine(&of_pacman), "vicinae").is_err());
    let rpm = |fixture: Fixture, paths: &str| {
        let fixture = fixture
            .with_tool("rpm")
            .text("rpm-packages", "other\tother-1\t1\t1\t1\n");
        fixture.text("rpm-paths", paths)
    };
    stays(
        rpm(vicinae(), &format!("other-1\t/{inside}\n")),
        "vicinae",
        "of a package",
    );
    let free = rpm(vicinae(), "other-1\t/usr/bin/other\n").closed();
    assert!(leaving(&engine(&free), "vicinae").is_ok());
    // Nobody can say.
    let broken = vicinae().text("usr/bin/rpm", "#!/bin/sh\nexit 1\n");
    stays(broken, "vicinae", "can't tell whether a package has it");
    let none = vicinae();
    fs::remove_dir_all(none.root().join("var/lib/dpkg")).unwrap();
    stays(none, "vicinae", "can't tell whether a package has it");
}

#[test]
fn what_others_can_change_stays() {
    for path in [
        FOLDER,
        &*format!("{FOLDER}/usr/bin"),
        &*format!("{FOLDER}/usr/bin/vicinae"),
        "usr/local/lib",
        "usr/local/bin",
        "usr/local",
        MENU,
        PARTS[0],
        PARTS[2],
    ] {
        for mode in [0o775, 0o757] {
            let fixture = vicinae();
            fs::set_permissions(fixture.root().join(path), PermissionsExt::from_mode(mode))
                .unwrap();
            let engine = engine(&fixture);
            let error = leaving(&engine, "vicinae").err().map(|why| why.error);
            let error = error.unwrap_or_default();
            assert!(
                error.contains("Not only the system can change"),
                "{path}: {error}"
            );
        }
    }
}

/// Everything is looked at again right before the password.
#[test]
fn what_changed_since_the_question_stays() {
    let unit = "etc/systemd/system/other.service";
    let text = "[Service]\nExecStart=/usr/local/bin/vicinae\n";
    let changes: [&dyn Fn(Fixture) -> Fixture; 4] = [
        &|fixture| fixture.text(unit, text),
        &|fixture| fixture.symlink("usr/local/bin/second", "../lib/vicinae/AppRun"),
        &|fixture| fixture.text("var/lib/dpkg/info/other.list", &format!("/{FOLDER}\n")),
        &|fixture| {
            let folder = fixture.root().join(FOLDER);
            fs::rename(&folder, folder.with_file_name("else")).unwrap();
            fixture.symlink(FOLDER, "else")
        },
    ];
    for (i, change) in changes.iter().enumerate() {
        let fixture = vicinae();
        let engine = engine(&fixture);
        let plan = plan_all(&leaving(&engine, "vicinae").unwrap());
        let fixture = change(fixture).closed();
        let action = engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
        assert!(matches!(action.result, Status::Failed(_)), "{i}");
        assert!(!fixture.root().join("removed").exists(), "{i}");
        assert!(moved(&engine, &plan).is_empty(), "{i}");
    }
}

/// Another user runs a program that has this name, and purgd can't read more of it.
fn run_by_others(name: &str) -> Result<OpenFiles, PlatformError> {
    let of_others = [name.to_owned()].into();
    Ok(OpenFiles {
        of_others,
        ..OpenFiles::default()
    })
}

#[test]
fn a_running_app_of_the_system_stays_also_if_purgd_cannot_read_it() {
    // Linux cuts long names.
    let long = "a-program-with-a-long-name";
    let fixture = vicinae().text(&format!("{FOLDER}/{long}"), "").closed();
    for program in ["usr/bin/vicinae", long] {
        let program = fixture.root().join(FOLDER).join(program);
        fs::set_permissions(program, PermissionsExt::from_mode(0o755)).unwrap();
    }
    let is_free = |fixture: &Fixture, open_files| {
        let mut engine = engine(fixture);
        engine.open_files = open_files;
        let found = leaving(&engine, "vicinae").unwrap();
        found.apps[0].app.why_not_now().is_none()
    };
    assert!(is_free(&fixture, || run_by_others("other")));
    assert!(!is_free(&fixture, || run_by_others("vicinae")));
    assert!(!is_free(&fixture, || run_by_others("a-program-with-")));

    // A service of the system, by its group.
    let text = "[Service]\nExecStart=/usr/local/bin/vicinae\n";
    let fixture = fixture
        .text(&format!("{UNITS}/system/vicinae.service"), text)
        .closed();
    assert!(is_free(&fixture, || run_by_others("other")));
    let fixture = fixture.dir("sys/fs/cgroup/system.slice/vicinae.service");
    assert!(!is_free(&fixture.closed(), || run_by_others("other")));
}

#[test]
fn an_app_in_the_home_goes_to_the_trash() {
    let fixture = zed(".local/zed.app");
    let engine = engine(&fixture);
    assert!(commands(&engine).contains(&"purgd remove zed".to_owned()));
    let found = leaving(&engine, "zed").unwrap();
    assert!(found.apps[0].app.is_file() && !found.apps[0].app.is_by_root());
    assert_eq!(
        found.apps[0].app.links,
        [home(&fixture).join(".local/bin/zed")]
    );
    let plan = plan_all(&found);
    let parts = [
        ".local/zed.app",
        ".local/share/applications/dev.zed.Zed.desktop",
        ".config/zed",
    ];
    let parts = parts.map(|path| home(&fixture).join(path));
    let gone: HashSet<_> = moved(&engine, &plan).into_iter().collect();
    assert_eq!(gone, HashSet::from(parts));
    // purgd deletes no links.
    assert!(home(&fixture).join(".local/bin/zed").is_symlink());
    let trash = engine.trash().unwrap();
    engine
        .restore(&trash.iter().collect::<Vec<_>>(), &mut |_| {})
        .unwrap();
    assert!(leaving(&engine, "zed").is_ok());
}

#[test]
fn a_folder_in_the_home_that_is_more_than_an_app_stays() {
    for (folder, more, why) in [
        ("code/zed", "me/code/zed/.git/HEAD", "in a project"),
        ("code/zed/zed.app", "me/code/zed/Cargo.toml", "in a project"),
        ("zed.app", "me/zed.app/package.json", "in a project"),
        (".local/share/zed", "me/a", "where apps keep their data"),
        (".config/zed/zed.app", "me/a", "where apps keep their data"),
    ] {
        stays(zed(folder).text(more, "x"), "zed", why);
    }
    // Something else starts it.
    let fixture = zed("zed.app");
    let folder = home(&fixture).join("zed.app");
    let text = format!("[Service]\nExecStart={}/libexec/editor\n", folder.display());
    let fixture = fixture.text("me/.config/systemd/user/mine.service", &text);
    stays(
        fixture,
        "zed",
        "mine.service starts something in its folder too",
    );
    for line in ["%h/.local/bin/zed", "sh -c '$HOME/zed.app/bin/zed'"] {
        let text = format!("[Service]\nExecStart={line}\n");
        let fixture = zed("zed.app").text("me/.config/systemd/user/mine.service", &text);
        stays(
            fixture,
            "zed",
            "mine.service starts something in its folder too",
        );
    }
    let fixture = zed("zed.app");
    write_rules(
        &fixture,
        "[[entry]]\npath = \"~/zed.app/libexec\"\nverdict = \"keep\"\n",
    );
    stays(fixture, "zed", "It has to stay");
}

#[test]
fn an_app_in_the_home_that_changed_or_runs_stays() {
    let fixture = zed("zed.app");
    let engine = engine(&fixture);
    let plan = plan_all(&leaving(&engine, "zed").unwrap());
    let fixture = fixture.text("me/zed.app/mine/notes", "new");
    assert!(moved(&engine, &plan).is_empty());
    // A rule that is new since then.
    let plan = plan_all(&leaving(&engine, "zed").unwrap());
    let rule = "[[entry]]\npath = \"~/zed.app/libexec\"\nverdict = \"keep\"\n";
    write_rules(&fixture, rule);
    assert!(moved(&engine, &plan).is_empty());
    write_rules(&fixture, "");

    let program = home(&fixture).join("zed.app/bin/zed");
    fs::copy("/bin/sh", &program).unwrap();
    let mut command = Command::new(&program);
    let command = command.args(["-c", "read line"]).stdin(Stdio::piped());
    let running = Running(start(command).unwrap());
    let found = leaving(&engine, "zed").unwrap();
    assert!(found.apps[0].app.why_not_now().is_some());
    assert_eq!(plan_all(&found).ready().count(), 0);
    drop(running);
    assert_eq!(
        plan_all(&leaving(&engine, "zed").unwrap()).ready().count(),
        3
    );
}

#[test]
fn a_program_without_a_folder_of_its_own_is_left() {
    let fixture = Fixture::new()
        .with_apps()
        .text("me/.local/bin/example-app", "a program");
    let text = entry("Name=Example\nExec=example-app");
    let fixture = fixture.text(&format!("{HOME_MENU}/a.desktop"), &text);
    let engine = engine(&fixture);
    for name in ["example", "example-app"] {
        let why = engine.apps(&[name.to_owned()]).unwrap_err().error;
        assert!(
            why.contains("only the file ~/.local/bin/example-app,"),
            "{why}"
        );
    }
}
