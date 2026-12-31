//! With programs that stand in for the real tools: nothing here asks for a password or removes a
//! package of this computer.

mod common;

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

use common::{engine, home, write, write_rules};
use purgd_core::clean::{Plan, Step};
use purgd_core::engine::{Engine, Failure, Found, Group};
use purgd_core::store::{Status, What};
use purgd_fixtures::{Fixture, Running, start};

fn slack() -> Fixture {
    Fixture::new().with_apps()
}

fn leaving<'e>(engine: &'e Engine, names: &[&str]) -> Result<Found<'e>, Failure> {
    let names: Vec<_> = names.iter().map(|name| (*name).to_owned()).collect();
    engine.leaving(&engine.apps(&names)?.concat())
}

/// Everything of the apps, as if the user had ticked and seen all of it.
fn plan_all(found: &Found) -> Plan {
    let items: HashSet<_> = found
        .apps
        .iter()
        .flat_map(|app| app.items.clone())
        .collect();
    found.plan(&items, true).unwrap()
}

/// Each with its path in the fixture, after its group.
fn rows(found: &Found, fixture: &Fixture) -> Vec<(Group, String)> {
    let report = found.report();
    let items = found.apps.iter().flat_map(|app| &app.items);
    let rows = items.map(|item| {
        let item = &report.items[*item];
        let path = item.finding.path.strip_prefix(fixture.root()).unwrap();
        (item.group, path.display().to_string())
    });
    rows.collect()
}

fn reasons(plan: &Plan) -> Vec<String> {
    let refused = plan.items.iter().filter_map(|item| match &item.step {
        Step::Refused(why) => Some(why.to_string()),
        _ => None,
    });
    refused.collect()
}

fn owned(names: &[(Group, &str)]) -> Vec<(Group, String)> {
    let names = names.iter();
    names
        .map(|(group, name)| (*group, (*name).to_owned()))
        .collect()
}

#[test]
fn an_app_goes_with_what_belongs_to_it() {
    let fixture = slack();
    let engine = engine(&fixture);
    let config = home(&fixture).join(".config/Slack");
    for name in ["slack", "Slack", "slack-desktop", "apt:slack-desktop"] {
        let found = leaving(&engine, &[name]).unwrap();
        let expected = owned(&[
            (Group::App, "usr/share/applications/slack.desktop"),
            (Group::Review, "me/.config/Slack"),
            (Group::Review, "me/.cache/slack"),
        ]);
        assert_eq!(rows(&found, &fixture), expected, "{name}");
        assert!(found.apps[0].app.others.is_empty());
    }
    let found = leaving(&engine, &["slack"]).unwrap();
    // Without a look, only the app is ready.
    let items = found.apps[0].items.iter().copied().collect();
    assert_eq!(found.plan(&items, false).unwrap().ready().count(), 1);

    let plan = plan_all(&found);
    // Its files never go before it.
    let early = engine.clean(&plan, &mut |_| {}).unwrap();
    assert_eq!(early.len(), 2);
    for action in &early {
        let Status::Failed(why) = &action.result else {
            panic!("{action:?}");
        };
        assert_eq!(why.error, "Slack is still there, so this stays.");
    }
    let app = plan.ready().next().unwrap();
    assert!(app.is_app());
    let action = engine.remove(app, &|| {}).unwrap();
    assert_eq!((action.result, action.bytes), (Status::Done, 310 * 1024));
    let removed = fs::read_to_string(fixture.root().join("removed")).unwrap();
    assert_eq!(removed, "slack-desktop\n");
    let moved = common::moved(&engine, &plan);
    assert_eq!(moved.len(), 2, "{moved:?}");
    assert!(!config.exists());

    let logged = engine.history().unwrap();
    let run = logged.runs.iter().find(|run| run.what == What::Remove);
    assert!(run.is_some());
}

#[test]
fn if_it_stays_so_does_all_of_it() {
    for (file, text, reason) in [
        (
            "password",
            "exit 126",
            "The question for the password was cancelled.",
        ),
        ("password", "exit 127", "Your system didn't allow it."),
        ("password", "exit 0", "apt couldn't remove Slack."),
        ("dpkg-fails", "", "apt couldn't remove Slack."),
    ] {
        // Root needs no password.
        if file == "password" && rustix::process::geteuid().is_root() {
            continue;
        }
        let fixture = slack().text(file, text);
        let engine = engine(&fixture);
        let found = leaving(&engine, &["slack"]).unwrap();
        let plan = plan_all(&found);
        let action = engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
        let Status::Failed(why) = &action.result else {
            panic!("{file} {text}");
        };
        assert_eq!((&*why.error, action.bytes), (reason, 0));
        if file == "dpkg-fails" {
            assert_eq!(why.next, "the disk is full. See all of it.");
            assert_eq!(why.command, "sudo apt remove slack-desktop");
        }
        assert!(common::moved(&engine, &plan).is_empty(), "{file} {text}");
    }
}

#[test]
fn without_a_tick_on_the_app_nothing_of_it_goes() {
    let fixture = slack();
    let engine = engine(&fixture);
    let found = leaving(&engine, &["slack"]).unwrap();
    let files = found.apps[0].items[1..].iter().copied().collect();
    let plan = found.plan(&files, true).unwrap();
    assert_eq!(plan.ready().count(), 0);
    assert_eq!(reasons(&plan), ["Slack stays, so this does too."; 2]);
}

#[test]
fn a_running_app_stays() {
    let fixture = slack();
    let engine = engine(&fixture);
    let _running = Running::holding(&fixture.root().join("usr/bin/slack"));
    let plan = plan_all(&leaving(&engine, &["slack"]).unwrap());
    assert_eq!(plan.ready().count(), 0);
}

#[test]
fn what_the_system_needs_is_never_removed() {
    let release = |fixture: Fixture| fixture.text("proc/sys/kernel/osrelease", "7.0\n");
    let itself = std::env::current_exe().unwrap().display().to_string();
    for (fields, path, why) in [
        ("Essential: yes\n", "/a", "is part of your system"),
        ("Protected: yes\n", "/a", "is part of your system"),
        ("Priority: required\n", "/a", "is part of your system"),
        (
            "Section: metapackages\n",
            "/a",
            "holds a part of your system together",
        ),
        (
            "Section: universe/metapackages\n",
            "/a",
            "holds a part of your system together",
        ),
        (
            "",
            "/usr/share/wayland-sessions/a.desktop",
            "is your desktop",
        ),
        ("", "/boot/vmlinuz-7.0", "is the Linux that runs now"),
    ] {
        // Itself, and also if it would only go along.
        let own = release(slack().with_package("tool", fields, &[path]))
            .with_entry("tool", "Name=Tool\nExec=tool");
        let along = release(slack().with_package("other", fields, &[path]))
            .text("apt-says", "Remv other [1.0]\n");
        for (fixture, name) in [(own, "tool"), (along, "slack")] {
            let error = leaving(&engine(&fixture), &[name]).err().unwrap().error;
            assert!(error.contains(why), "{fields}{path}: {error}");
            assert!(!fixture.root().join("removed").exists());
        }
    }
    let fixture = slack();
    let list = fixture.root().join("var/lib/dpkg/info/slack-desktop.list");
    fs::write(
        &list,
        format!("/usr/share/applications/slack.desktop\n{itself}\n"),
    )
    .unwrap();
    let error = leaving(&engine(&fixture), &["slack"]).err().unwrap().error;
    assert_eq!(error, "Slack can't be removed: it is purgd itself.");

    let fixture = slack();
    let status = fixture.root().join("var/lib/dpkg/status");
    let text = fs::read_to_string(&status).unwrap();
    fs::write(&status, text.replace("install ok", "hold ok")).unwrap();
    let error = leaving(&engine(&fixture), &["slack"]).err().unwrap().error;
    assert!(error.contains("on hold"), "{error}");
}

#[test]
fn only_what_apt_names_clearly_is_removed() {
    for says in [
        "Inst other [1.0]",
        "Remv --force-all [1]",
        "Remv a;b [1]",
        "Remv ../a [1]",
    ] {
        let fixture = slack().text("apt-says", says);
        assert!(leaving(&engine(&fixture), &["slack"]).is_err(), "{says}");
    }
    let fixture = slack()
        .with_package("plugin", "", &["/a"])
        .text("apt-says", "Remv plugin [1.0]\n");
    let engine = engine(&fixture);
    let found = leaving(&engine, &["slack"]).unwrap();
    assert_eq!(found.apps[0].app.others, ["plugin"]);
    let plan = plan_all(&found);
    engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
    let removed = fs::read_to_string(fixture.root().join("removed")).unwrap();
    assert_eq!(removed, "slack-desktop plugin\n");
}

#[test]
fn a_name_that_fits_another_app_too_says_nothing() {
    // Another package, an app that no package brought, and a program.
    let fixtures = [
        slack().with_package("slack", "", &["/a"]),
        slack().text("me/slack", "").text("me/.local/bin/slack", ""),
        slack().text(
            "me/.local/share/applications/other.desktop",
            "[Desktop Entry]\nType=Application\nName=Other\nStartupWMClass=slack\nExec=a",
        ),
    ];
    for fixture in fixtures {
        let found = &engine(&fixture);
        let found = leaving(found, &["apt:slack-desktop"]).unwrap();
        assert_eq!(rows(&found, &fixture).len(), 1);
    }
}

#[test]
fn what_is_protected_or_kept_stays_with_its_folder() {
    let fixture = slack().text("me/.config/Slack/mine/a", "mine");
    write_rules(
        &fixture,
        "[[entry]]\nname = 'Mine'\npath = '~/.config/Slack/mine'\nprotect = true\n",
    );
    let engine = engine(&fixture);
    let plan = plan_all(&leaving(&engine, &["slack"]).unwrap());
    engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
    let moved = common::moved(&engine, &plan);
    assert_eq!(moved, [home(&fixture).join(".cache/slack")]);
    assert!(home(&fixture).join(".config/Slack/mine/a").exists());

    // Also if the rule is only there after the plan was made.
    let fixture = slack().text("me/.config/Slack/mine/a", "mine");
    let engine = common::engine(&fixture);
    let plan = plan_all(&leaving(&engine, &["slack"]).unwrap());
    assert_eq!(plan.ready().count(), 3);
    write_rules(
        &fixture,
        "[[entry]]\nname = 'Mine'\npath = '~/.config/Slack/mine'\nprotect = true\n",
    );
    engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
    let moved = common::moved(&engine, &plan);
    assert_eq!(moved, [home(&fixture).join(".cache/slack")]);
}

#[test]
fn links_are_never_of_an_app() {
    let fixture = slack().symlink_outside("me/.local/share/slack");
    let found = &engine(&fixture);
    let found = leaving(found, &["slack"]).unwrap();
    assert_eq!(rows(&found, &fixture).len(), 3);
}

#[test]
fn flatpak_apps_keep_their_data_in_one_place() {
    let fixture = slack();
    let engine = engine(&fixture);
    let found = leaving(&engine, &["clock"]).unwrap();
    let expected = owned(&[
        (Group::App, "var/lib/flatpak/app/org.example.Clock"),
        (Group::Review, "me/.var/app/org.example.Clock"),
    ]);
    assert_eq!(rows(&found, &fixture), expected);
    let plan = plan_all(&found);
    let action = engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
    assert_eq!(action.result, Status::Done);
    assert_eq!(common::moved(&engine, &plan).len(), 1);

    // The same app a second time still needs its files.
    let fixture = slack();
    let user = "me/.local/share/flatpak/app/org.example.Clock/x86_64/stable";
    let fixture = fixture.symlink(&format!("{user}/active"), "abc");
    let engine = common::engine(&fixture);
    let found = leaving(&engine, &["clock"]).unwrap();
    assert_eq!(rows(&found, &fixture), expected[..1]);

    // Nobody can tell whether it is in a third place.
    let fixture = slack();
    write(&fixture.root().join("etc/flatpak"), "not a folder");
    let engine = common::engine(&fixture);
    let found = leaving(&engine, &["clock"]).unwrap();
    assert_eq!(rows(&found, &fixture), expected[..1]);
}

#[test]
fn what_apps_left_is_found_with_proof() {
    let fixture = slack();
    let engine = engine(&fixture);
    let gone = |engine: &Engine| -> Vec<(String, Vec<PathBuf>)> {
        let found = engine.gone().unwrap();
        let report = found.report();
        let apps = found.apps.iter().map(|app| {
            let paths = app.items.iter();
            let paths = paths.map(|item| report.items[*item].finding.path.clone());
            (app.app.app.name.clone(), paths.collect())
        });
        apps.collect()
    };
    // Also not a folder that only looks like one.
    write(&home(&fixture).join(".config/unknown-app/a"), "a");
    assert!(gone(&engine).is_empty());

    let found = leaving(&engine, &["slack", "clock"]).unwrap();
    let ticked = found.apps.iter().map(|app| app.items[0]).collect();
    let plan = found.plan(&ticked, false).unwrap();
    for item in plan.ready() {
        assert_eq!(engine.remove(item, &|| {}).unwrap().result, Status::Done);
    }
    let home = home(&fixture);
    let mut left = gone(&engine);
    left.sort();
    let slack = vec![home.join(".config/Slack"), home.join(".cache/slack")];
    let clock = vec![home.join(".var/app/org.example.Clock")];
    assert_eq!(
        left,
        [("Clock".to_owned(), clock), ("Slack".to_owned(), slack)]
    );
    // Those can go without the app.
    let found = engine.gone().unwrap();
    assert_eq!(common::moved(&engine, &plan_all(&found)).len(), 3);
    assert!(gone(&engine).is_empty());
}

#[test]
fn unknown_names_and_no_way_to_ask_change_nothing() {
    let fixture = slack();
    let error = engine(&fixture).apps(&["slac".to_owned()]).err().unwrap();
    assert!(
        error.error.contains("no app called slac"),
        "{}",
        error.error
    );
    if rustix::process::geteuid().is_root() {
        return;
    }
    fs::remove_file(fixture.root().join("usr/bin/pkexec")).unwrap();
    let error = leaving(&engine(&fixture), &["slack"]).err().unwrap();
    assert!(error.error.contains("can't ask for the password"));
    assert_eq!(error.command, "sudo apt remove slack-desktop");
}

#[test]
fn everything_is_looked_at_again_right_before_it_goes() {
    type Change = fn(&Fixture) -> Option<Running>;
    let changes: [(&str, Change); 3] = [
        ("In use by ", |fixture| {
            Some(Running::holding(&fixture.root().join("usr/bin/slack")))
        }),
        (
            "What goes with Slack has changed since it was shown.",
            |fixture| {
                write(&fixture.root().join("apt-says"), "Remv plugin [1.0]\n");
                None
            },
        ),
        ("Slack can't be removed: it is on hold", |fixture| {
            let status = fixture.root().join("var/lib/dpkg/status");
            let text = fs::read_to_string(&status).unwrap();
            fs::write(&status, text.replace("install ok", "hold ok")).unwrap();
            None
        }),
    ];
    for (reason, change) in changes {
        let fixture = slack().with_package("plugin", "", &["/a"]);
        let engine = engine(&fixture);
        let plan = plan_all(&leaving(&engine, &["slack"]).unwrap());
        let _running = change(&fixture);
        let action = engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
        let Status::Failed(why) = action.result else {
            panic!("no: {reason}");
        };
        assert!(why.error.starts_with(reason), "{}", why.error);
        assert!(!fixture.root().join("removed").exists());
        assert!(common::moved(&engine, &plan).is_empty());
    }
}

#[test]
fn a_package_that_another_one_took_along_is_gone_too() {
    let fixture = slack()
        .with_package("base", "", &["/a"])
        .with_entry("base", "Name=Base\nExec=a");
    let says = fixture.root().join("apt-says");
    let engine = engine(&fixture);
    write(&says, "Remv slack-desktop [1.0]\n");
    let found = leaving(&engine, &["base", "slack"]).unwrap();
    let plan = plan_all(&found);
    assert_eq!(plan.items.iter().filter(|item| item.is_app()).count(), 2);
    for item in plan.ready().filter(|item| item.is_app()) {
        assert_eq!(engine.remove(item, &|| {}).unwrap().result, Status::Done);
    }
    let removed = fs::read_to_string(fixture.root().join("removed")).unwrap();
    assert_eq!(removed.lines().count(), 1, "{removed}");
}

#[test]
fn what_dpkg_left_halfway_is_for_apt() {
    let fixture = slack();
    let status = fixture.root().join("var/lib/dpkg/status");
    let text = fs::read_to_string(&status).unwrap();
    fs::write(&status, text.replace("ok installed", "ok half-installed")).unwrap();
    let error = engine(&fixture).apps(&["slack-desktop".to_owned()]);
    assert_eq!(
        error.err().unwrap().command,
        "sudo apt remove slack-desktop"
    );
}

#[test]
fn a_snap_goes_with_its_data() {
    let fixture = slack()
        .with_snap("notes", "Notes", "strict")
        .text("me/snap/notes/12/mine", "mine")
        .text("me/.config/notes/a", "of another one");
    let engine = engine(&fixture);
    let found = leaving(&engine, &["notes"]).unwrap();
    // It never keeps anything outside its own folder.
    let menu = "var/lib/snapd/desktop/applications/notes_notes.desktop";
    assert_eq!(rows(&found, &fixture), owned(&[(Group::App, menu)]));
    let app = &found.apps[0].app;
    assert!(app.data.unwrap().bytes > 0 && !app.has_other_people);
    let plan = plan_all(&found);
    // An older copy says nothing about this one.
    write(
        &fixture.root().join("copies"),
        "3  notes  90d  1.0  9  5MB  auto\n",
    );
    let action = engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
    assert_eq!((action.result, action.copy), (Status::Done, Some(7)));
    assert!(action.bytes >= 9_000_000);
    assert!(engine.gone().unwrap().apps.is_empty());

    let fixture = slack()
        .with_snap("notes", "Notes", "strict")
        .text("no-copies", "")
        .text("copies", "3  notes  90d  1.0  9  5MB  auto\n");
    let engine = common::engine(&fixture);
    let plan = plan_all(&leaving(&engine, &["notes"]).unwrap());
    let action = engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
    assert_eq!((action.result, action.copy), (Status::Done, None));
}

#[test]
fn a_snap_with_something_that_stays_is_not_removed() {
    let snap = || slack().with_snap("web", "Web", "strict");
    let rule = "[[entry]]\nname = 'Mine'\npath = '~/snap/web/common/mine'\nprotect = true\n";
    for (file, rules) in [
        ("me/snap/web/common/.mozilla/a", ""),
        ("me/snap/web/12/.config/chromium/a", ""),
        ("me/snap/web/common/mine/a", rule),
    ] {
        let fixture = snap().text(file, "secret");
        write_rules(&fixture, rules);
        let error = leaving(&engine(&fixture), &["web"]).err().unwrap();
        assert!(error.error.contains("which has to stay"), "{}", error.error);
        assert_eq!(error.command, "sudo snap remove web");
    }
    // Also if that is only known after the question.
    let fixture = snap().text("me/snap/web/common/mine/a", "secret");
    let engine = engine(&fixture);
    let plan = plan_all(&leaving(&engine, &["web"]).unwrap());
    write_rules(&fixture, rule);
    let action = engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
    assert!(matches!(action.result, Status::Failed(_)));
    assert!(home(&fixture).join("snap/web/common/mine/a").exists());
}

#[test]
fn a_classic_snap_has_folders_with_its_name() {
    let fixture = slack()
        .with_snap("code", "Code", "classic")
        .text("me/.config/Code/a", "a");
    let engine = engine(&fixture);
    let found = leaving(&engine, &["code"]).unwrap();
    assert_eq!(rows(&found, &fixture)[1].1, "me/.config/Code");
    let ticked = [found.apps[0].items[0]].into();
    let plan = found.plan(&ticked, false).unwrap();
    engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
    assert_eq!(engine.gone().unwrap().apps.len(), 1);
}

#[test]
fn a_snap_can_be_of_other_people_too() {
    let people = "root:x:0:0::/root:/bin/sh\nme:x:1000:1000::/me:/bin/sh\n\
        nobody:x:65534:65534::/snap:/bin/sh\n";
    let snap = slack().with_snap("notes", "Notes", "strict").dir("root");
    let fixture = snap.text("etc/passwd", people);
    let has_others = |fixture: &Fixture| {
        let engine = engine(fixture);
        let found = leaving(&engine, &["notes"]).unwrap();
        found.apps[0].app.has_other_people
    };
    assert!(!has_others(&fixture));
    let more = format!("{people}you:x:1001:1001::/people/you:/bin/sh\n");
    let fixture = fixture.text("etc/passwd", &more).dir("people/you");
    assert!(has_others(&fixture));
}

#[test]
fn without_a_window_the_question_is_in_the_terminal() {
    // Root needs no password.
    if rustix::process::geteuid().is_root() {
        return;
    }
    for (app, has_agent, answer, reason) in [
        ("slack", true, "", None),
        ("clock", true, "", None),
        (
            "slack",
            true,
            "exit 126",
            Some("The question for the password was cancelled."),
        ),
        (
            "clock",
            true,
            "exit 126",
            Some("The question for the password was cancelled."),
        ),
        (
            "slack",
            true,
            "exit 127",
            Some("Your system didn't allow it."),
        ),
        (
            "slack",
            false,
            "",
            Some("Nothing here can ask for the password."),
        ),
        (
            "clock",
            false,
            "",
            Some("Nothing here can ask for the password."),
        ),
    ] {
        let fixture = Fixture::new()
            .with_apps()
            .text("no-window", "")
            .text("password", answer);
        let root = fixture.root();
        if !has_agent {
            fs::remove_file(root.join("usr/bin/pkttyagent")).unwrap();
        }
        let engine = engine(&fixture);
        let plan = plan_all(&leaving(&engine, &[app]).unwrap());
        let action = engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
        match (action.result, reason) {
            (Status::Done, None) => {}
            (Status::Failed(why), Some(reason)) => {
                assert_eq!(why.error, reason);
                let is_told = !why.command.is_empty();
                assert_eq!(is_told, answer != "exit 126");
            }
            other => panic!("{other:?}"),
        }
        if has_agent {
            let id = fs::read_to_string(root.join("agent")).unwrap();
            assert!(!PathBuf::from("/proc").join(id.trim()).exists());
        }
    }
}

fn from_pacman() -> Fixture {
    let fixture = Fixture::new().with_apps();
    fixture
        .with_pacman_package("base", &["etc/base"])
        .with_pacman_package("mousepad", &["usr/bin/mousepad"])
        .with_entry("mousepad", "Name=Mousepad\nExec=mousepad %U")
        .with_pacman_package("mousepad-more", &["usr/lib/more"])
        .text("me/.config/mousepad/a", "mine")
}

#[test]
fn pacman_removes_an_app_with_all_that_needs_it_and_nothing_else() {
    let fixture = from_pacman().text(
        "pacman-needs",
        "mousepad mousepad-more\nmousepad-more top\n",
    );
    let fixture = fixture.with_pacman_package("top", &["usr/bin/top"]);
    let engine = engine(&fixture);
    let found = leaving(&engine, &["mousepad"]).unwrap();
    let expected = owned(&[
        (Group::App, "usr/share/applications/mousepad.desktop"),
        (Group::Review, "me/.config/mousepad"),
    ]);
    assert_eq!(rows(&found, &fixture), expected);
    let about = found.apps[0].app.about();
    assert_eq!(
        about,
        "mousepad from pacman, these go too: mousepad-more, top"
    );

    let plan = plan_all(&found);
    let action = engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
    assert_eq!((action.result, action.bytes), (Status::Done, 3 * 310_000));
    let removed = fs::read_to_string(fixture.root().join("removed")).unwrap();
    assert_eq!(removed, "mousepad mousepad-more top\n");
    assert_eq!(common::moved(&engine, &plan).len(), 1);
    assert!(engine.apps(&["base".to_owned()]).is_err());
}

#[test]
fn pacman_keeps_what_the_system_needs() {
    let release = "proc/sys/kernel/osrelease";
    for (path, text, reason) in [
        ("pacman-holds", "", "pacman holds a package that would go."),
        (
            "pacman-needs",
            "mousepad base\n",
            "base would go too, and it is part of your system.",
        ),
        (
            "pacman-needs",
            "mousepad --nodeps\n",
            "pacman can't say what goes with",
        ),
        ("pacman-needs", "mousepad mousepad\n", ""),
        (
            "var/lib/pacman/local/mousepad-1.0-1/files",
            "%FILES%\nusr/share/xsessions/a.desktop\nusr/share/applications/mousepad.desktop\n",
            "it is your desktop.",
        ),
        (
            "var/lib/pacman/local/mousepad-1.0-1/files",
            "%FILES%\nusr/lib/modules/7.1/vmlinuz\nusr/share/applications/mousepad.desktop\n",
            "it is the Linux that runs now.",
        ),
    ] {
        let fixture = from_pacman().text(path, text).text(release, "7.1\n");
        let engine = engine(&fixture);
        let found = leaving(&engine, &["mousepad"]);
        match reason {
            "" => assert!(found.is_ok()),
            _ => {
                let error = found.err().unwrap().error;
                assert!(error.contains(reason), "{error}");
            }
        }
        assert!(!fixture.root().join("removed").exists());
    }
}

#[test]
fn pacman_stops_if_more_would_go_than_was_shown() {
    let fixture = from_pacman();
    let engine = engine(&fixture);
    let found = leaving(&engine, &["mousepad"]).unwrap();
    let plan = plan_all(&found);
    fs::write(
        fixture.root().join("pacman-needs"),
        "mousepad mousepad-more\n",
    )
    .unwrap();
    let action = engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
    let Status::Failed(why) = action.result else {
        panic!("{action:?}");
    };
    assert!(why.error.contains("has changed since it was shown"));
    assert!(!fixture.root().join("removed").exists());
}

/// Like `from_pacman`, but from dnf. One has an epoch in its version.
fn from_dnf(needs: &str) -> Fixture {
    let package = |name: &str, version: &str| {
        format!("{name}\t{name}-{version}-1.fc45.x86_64\t{version}\t310000\t1700000000\n")
    };
    let packages = [
        ("mousepad", "2:0.7"),
        ("libmousepad0", "0.7"),
        ("top", "1"),
        ("sudo", "1"),
    ];
    let packages: String = packages
        .iter()
        .map(|(name, version)| package(name, version))
        .collect();
    let paths = "mousepad-2:0.7-1.fc45.x86_64\t/usr/bin/mousepad
mousepad-2:0.7-1.fc45.x86_64\t/usr/share/applications/mousepad.desktop
sudo-1-1.fc45.x86_64\t/usr/share/applications/sudo.desktop\n";
    let fixture = Fixture::new().with_apps();
    fixture
        .with_entry("mousepad", "Name=Mousepad\nExec=mousepad %U")
        .with_entry("sudo", "Name=Sudo\nExec=sudo")
        .with_entry("own", "Name=Own\nExec=own")
        .text("etc/dnf/protected.d/sudo.conf", "# why\nsudo\n")
        .text("me/.config/mousepad/a", "mine")
        .text("rpm-packages", &packages)
        .text("rpm-paths", paths)
        .text("dnf-needs", needs)
        .with_tool("rpm")
        .with_tool("dnf5")
}

#[test]
fn dnf_removes_an_app_with_all_that_needs_it_and_nothing_else() {
    let fixture = from_dnf("mousepad libmousepad0\nlibmousepad0 top\n");
    let engine = engine(&fixture);
    let found = leaving(&engine, &["mousepad"]).unwrap();
    let expected = owned(&[
        (Group::App, "usr/share/applications/mousepad.desktop"),
        (Group::Review, "me/.config/mousepad"),
    ]);
    assert_eq!(rows(&found, &fixture), expected);
    let about = found.apps[0].app.about();
    assert_eq!(about, "mousepad from dnf, these go too: libmousepad0, top");

    let plan = plan_all(&found);
    let action = engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
    assert_eq!((action.result, action.bytes), (Status::Done, 3 * 310_000));
    let removed = fs::read_to_string(fixture.root().join("removed")).unwrap();
    let names = ["libmousepad0-0.7", "mousepad-2:0.7", "top-1"];
    let expected = names.map(|name| format!("{name}-1.fc45.x86_64\n")).concat();
    assert_eq!(removed, expected);
    assert_eq!(common::moved(&engine, &plan).len(), 1);
}

#[test]
fn dnf_keeps_what_the_system_needs() {
    for (file, name, reason) in [
        ("dnf-refuses", "mousepad", "dnf refuses it."),
        (
            "run/ostree-booted",
            "mousepad",
            "this system only changes as a whole.",
        ),
        ("other", "sudo", "it is part of your system."),
    ] {
        let fixture = from_dnf("").text(file, "");
        let error = leaving(&engine(&fixture), &[name]).err().unwrap().error;
        assert!(error.contains(reason), "{error}");
        assert!(!fixture.root().join("removed").exists());
    }
    // Not a text, so nobody knows what it protects.
    let fixture = from_dnf("");
    fs::write(fixture.root().join("etc/dnf/protected.d/a.conf"), [0xff]).unwrap();
    assert!(leaving(&engine(&fixture), &["mousepad"]).is_err());
    // Something else than dnf looks after these packages.
    let fixture = from_dnf("");
    fs::remove_file(fixture.root().join("usr/bin/dnf5")).unwrap();
    assert!(leaving(&engine(&fixture), &["mousepad"]).is_err());
}

#[test]
fn dnf_stops_if_more_would_go_than_was_shown() {
    let fixture = from_dnf("");
    let engine = engine(&fixture);
    let found = leaving(&engine, &["mousepad"]).unwrap();
    let plan = plan_all(&found);
    fs::write(fixture.root().join("dnf-needs"), "mousepad top\n").unwrap();
    let action = engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
    let Status::Failed(why) = action.result else {
        panic!("{action:?}");
    };
    assert!(why.error.contains("has changed since it was shown"));
    assert!(!fixture.root().join("removed").exists());
}

/// Cider in one file, with two entries in the menu, and an app that isn't one.
fn cider() -> Fixture {
    let fixture = Fixture::new().with_apps();
    let image = home(&fixture).join("Applications/Cider-2.AppImage");
    let (path, menu) = (image.display(), "me/.local/share/applications");
    let entry = |name: &str, lines: &str| {
        format!("[Desktop Entry]\nType=Application\nName={name}\n{lines}\n")
    };
    let main = format!(
        "TryExec={path}\nExec=env A=b \"{path}\" %U\nStartupWMClass=Cider\n
        [Desktop Action Remove]\nExec=/usr/lib/remover \"{path}\""
    );
    let other = format!("Exec={path}\n[Desktop Action Else]\nExec=/usr/bin/else");
    fixture
        .text(
            "me/Applications/Cider-2.AppImage",
            "\x7fELF\x02\x01\x01\0AI\x02 and more",
        )
        .text("me/Applications/notes.AppImage", "only called like one")
        .text(
            &format!("{menu}/a1b2-cider.desktop"),
            &entry("Cider", &main),
        )
        .text(&format!("{menu}/more.desktop"), &entry("More", &other))
        .text("me/.config/Cider/a", "mine")
        .text("me/Applications/Cider-2.AppImage.home/.config/b", "mine")
}

#[test]
fn an_app_image_goes_to_the_trash_with_its_entry() {
    let fixture = cider();
    let engine = engine(&fixture);
    let (image, menu) = (
        "me/Applications/Cider-2.AppImage",
        "me/.local/share/applications/a1b2-cider.desktop",
    );
    for name in ["cider", "cider-2", "Cider-2.AppImage"] {
        let found = leaving(&engine, &[name]).unwrap();
        let mut expected = owned(&[
            (Group::App, image),
            (Group::App, menu),
            (Group::Review, "me/.config/Cider"),
            (Group::Review, "me/Applications/Cider-2.AppImage.home"),
        ]);
        let mut rows = rows(&found, &fixture);
        rows[2..].sort_by(|(_, one), (_, other)| one.cmp(other));
        expected[2..].sort_by(|(_, one), (_, other)| one.cmp(other));
        assert_eq!(rows, expected, "{name}");
    }
    assert!(leaving(&engine, &["notes"]).is_err());

    let found = leaving(&engine, &["cider"]).unwrap();
    // Without a look, its settings stay.
    let items: HashSet<_> = found.apps[0].items.iter().copied().collect();
    let plan = found.plan(&items, false).unwrap();
    let paths = [image, menu].map(|path| fixture.root().join(path));
    assert_eq!(common::moved(&engine, &plan), paths);
    let left = engine.gone().unwrap();
    assert_eq!(left.apps[0].app.app.name, "Cider");
    assert_eq!(left.apps[0].items.len(), 2);

    let trash = engine.trash().unwrap();
    let trash: Vec<_> = trash.iter().collect();
    engine.restore(&trash, &mut |_| {}).unwrap();
    assert!(paths.iter().all(|path| path.exists()));
    assert!(engine.gone().unwrap().apps.is_empty());
    let found = leaving(&engine, &["cider"]).unwrap();
    assert_eq!(common::moved(&engine, &plan_all(&found)).len(), 4);
}

#[test]
fn an_app_image_that_changed_or_has_to_stay_stays() {
    let fixture = cider();
    let engine = engine(&fixture);
    let image = home(&fixture).join("Applications/Cider-2.AppImage");
    let found = leaving(&engine, &["cider"]).unwrap();
    let all: HashSet<_> = found.apps[0].items.iter().copied().collect();

    // Without the app, nothing of it goes.
    let others: HashSet<_> = found.apps[0].items[1..].iter().copied().collect();
    let plan = found.plan(&others, true).unwrap();
    assert_eq!(plan.ready().count(), 0);
    assert_eq!(reasons(&plan)[0], "Cider stays, so this does too.");

    let plan = found.plan(&all, true).unwrap();
    // Also if it is another app now.
    for text in ["something else now", "\x7fELF\x02\x01\x01\0AI\x02 another"] {
        fs::write(&image, text).unwrap();
        assert!(common::moved(&engine, &plan).is_empty(), "{text}");
    }

    let fixture = cider();
    let engine = common::engine(&fixture);
    let plan_before = leaving(&engine, &["cider"]).unwrap();
    let plan = plan_all(&plan_before);
    write_rules(
        &fixture,
        "[[entry]]\npath = \"~/Applications\"\nverdict = \"keep\"\n",
    );
    assert!(common::moved(&engine, &plan).is_empty());
}

/// Moving one name changes when the file was last changed, but that was purgd.
#[test]
fn two_names_of_one_app_image_both_go() {
    let name = "me/Applications/Cider-2.AppImage";
    let fixture = cider().hardlink("me/Applications/Again.AppImage", name);
    let engine = engine(&fixture);
    let found = leaving(&engine, &["cider", "again"]).unwrap();
    let moved = common::moved(&engine, &plan_all(&found));
    for name in ["Again.AppImage", "Cider-2.AppImage"] {
        let path = home(&fixture).join("Applications").join(name);
        assert!(moved.contains(&path), "{name}");
    }
}

#[test]
fn an_app_image_that_runs_stays() {
    let fixture = cider();
    let image = home(&fixture).join("Applications/Cider-2.AppImage");
    // A real program, so that it can run.
    let mut program = fs::read("/bin/sh").unwrap();
    program[8..11].copy_from_slice(b"AI\x02");
    fs::write(&image, program).unwrap();
    fs::set_permissions(&image, PermissionsExt::from_mode(0o755)).unwrap();
    let mut command = Command::new(&image);
    let command = command.args(["-c", "read line"]).stdin(Stdio::piped());
    let running = Running(start(command).unwrap());
    let engine = engine(&fixture);
    let found = leaving(&engine, &["cider"]).unwrap();
    assert!(found.apps[0].app.why_not_now().is_some());
    assert_eq!(plan_all(&found).ready().count(), 0);
    drop(running);
    let found = leaving(&engine, &["cider"]).unwrap();
    assert_eq!(plan_all(&found).ready().count(), 4);
}

/// A browser from apt with its profile and cache, and one from Flatpak.
fn browsers() -> Fixture {
    let now = SystemTime::now();
    Fixture::new()
        .with_apps()
        .with_package("helium-bin", "", &["/usr/bin/helium"])
        .with_entry("helium", "Name=Helium\nExec=/usr/bin/helium")
        .file(
            "me/.config/net.imput.helium/Default/Login Data",
            4_000_000,
            now,
        )
        .file("me/.cache/net.imput.helium/a", 2_000_000, now)
        .file(
            "me/.var/app/org.example.Clock/.mozilla/key4.db",
            3_000_000,
            now,
        )
}

const PROFILE: &str = "me/.config/net.imput.helium";

/// Safety rule 3: only the user takes it along, and it goes to the Trash.
#[test]
fn the_profile_of_a_browser_goes_only_if_it_is_picked() {
    let fixture = browsers();
    let engine = engine(&fixture);
    let found = leaving(&engine, &["helium"]).unwrap();
    let expected = owned(&[
        (Group::App, "usr/share/applications/helium.desktop"),
        (Group::Review, PROFILE),
        (Group::Safe, "me/.cache/net.imput.helium"),
    ]);
    assert_eq!(rows(&found, &fixture), expected);
    let report = found.report();
    let profile = report
        .items
        .iter()
        .find(|item| item.id.starts_with("helium-profile"));
    let profile = profile.unwrap();
    assert!(profile.finding.entry.what.contains("saved passwords"));
    let all = found.apps[0].items.iter().copied().collect();
    let plan = found.plan(&all, false).unwrap();
    assert!(!plan.ready().any(|item| item.path == profile.finding.path));
    // Safety rule 6: only its size, before and after.
    assert!(!found.opens(profile) && found.parts(profile).unwrap().is_empty());
    assert!(found.explain(profile, &|_| {}).unwrap().inside.is_empty());
    assert!(
        !serde_json::to_string(&report)
            .unwrap()
            .contains("Login Data")
    );

    let plan = plan_all(&found);
    engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
    assert_eq!(common::moved(&engine, &plan).len(), 2);
    let path = home(&fixture).join(".config/net.imput.helium");
    assert!(!path.exists());
    let trash = engine.trash().unwrap();
    let profile = trash.iter().find(|item| item.path == path).unwrap();
    assert!(!profile.opens && engine.inside_trashed(profile).unwrap().is_empty());
    engine.restore(&[profile], &mut |_| {}).unwrap();
    assert!(path.join("Default/Login Data").exists());
}

/// With Flatpak it is in the folder that has all of the app.
#[test]
fn a_flatpak_browser_takes_its_profile_and_no_other_private_folder() {
    let fixture = browsers();
    let engine = engine(&fixture);
    let found = leaving(&engine, &["clock"]).unwrap();
    let expected = owned(&[
        (Group::App, "var/lib/flatpak/app/org.example.Clock"),
        (Group::Review, "me/.var/app/org.example.Clock"),
    ]);
    assert_eq!(rows(&found, &fixture), expected);
    let report = found.report();
    let row = &report.items[found.apps[0].items[1]];
    assert_eq!(row.finding.entry.name, "Clock profile");
    assert!(found.explain(row, &|_| {}).unwrap().inside.is_empty());
    let plan = plan_all(&found);
    engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
    assert_eq!(common::moved(&engine, &plan).len(), 1);

    for private in [".ssh/id", ".local/share/keyrings/login", ".gnupg/key"] {
        let fixture = browsers().text(&format!("me/.var/app/org.example.Clock/{private}"), "key");
        let engine = common::engine(&fixture);
        let plan = plan_all(&leaving(&engine, &["clock"]).unwrap());
        assert_eq!(plan.ready().count(), 1, "{private}");
        engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
        assert_eq!(common::moved(&engine, &plan).len(), 0);
    }
    // Also if it is only there after the plan was made.
    let fixture = browsers();
    let engine = common::engine(&fixture);
    let plan = plan_all(&leaving(&engine, &["clock"]).unwrap());
    let fixture = fixture.text("me/.var/app/org.example.Clock/.ssh/id", "key");
    engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
    assert_eq!(common::moved(&engine, &plan).len(), 0);
    drop(fixture);
}

#[test]
fn a_profile_stays_if_it_is_in_use_or_a_rule_keeps_it() {
    let secret = "Default/Login Data";
    let rule = "[[entry]]\nname = 'Mine'\npath = '~/.config/net.imput.helium'\nprotect = true\n";
    let inside = rule.replace(".helium'", ".helium/Default'");
    for (is_open, rules, is_late) in [
        (true, "", true),
        (true, "", false),
        (false, rule, true),
        (false, rule, false),
        (false, &inside, true),
        (false, &inside, false),
    ] {
        let fixture = browsers();
        let path = home(&fixture).join(".config/net.imput.helium").join(secret);
        let engine = |is_now: bool| {
            write_rules(&fixture, if is_now { rules } else { "" });
            common::engine(&fixture)
        };
        let before = (is_open && !is_late).then(|| Running::holding(&path));
        let engine = engine(!is_late);
        let plan = plan_all(&leaving(&engine, &["helium"]).unwrap());
        write_rules(&fixture, rules);
        let after = (is_open && is_late).then(|| Running::holding(&path));
        engine.remove(plan.ready().next().unwrap(), &|| {}).unwrap();
        let moved = common::moved(&engine, &plan);
        assert_eq!(moved, [home(&fixture).join(".cache/net.imput.helium")]);
        assert!(path.exists());
        drop((before, after));
    }
}

/// Safety rules 3 and 11.
#[test]
fn nothing_but_purgd_remove_takes_a_profile() {
    let fixture = browsers();
    let is_profile = |path: &Path| {
        path.starts_with(home(&fixture).join(".config"))
            || path.starts_with(home(&fixture).join(".var"))
    };
    let engine = engine(&fixture);
    let folder = home(&fixture).join(".config");
    for found in [
        engine.scan(&|_| {}).unwrap(),
        engine.scan_folder(&folder, &|_| {}).unwrap(),
        engine.known("~/.config/net.imput.helium").unwrap().unwrap(),
        engine
            .saved(None)
            .unwrap()
            .unwrap_or_else(|| engine.scan(&|_| {}).unwrap()),
    ] {
        let report = found.report();
        let all: HashSet<_> = (0..report.items.len()).collect();
        let parts: Vec<_> = report
            .items
            .iter()
            .flat_map(|item| found.parts(item).unwrap())
            .collect();
        let parts: Vec<_> = parts.iter().map(|part| &part.finding).collect();
        let plan = found.plan_with_parts(&all, &parts, true).unwrap();
        assert!(!plan.ready().any(|item| is_profile(&item.path)));
        common::moved(&engine, &plan);
        assert!(
            fixture
                .root()
                .join(PROFILE)
                .join("Default/Login Data")
                .exists()
        );
    }
    // Of another app, it isn't one of its folders.
    let found = leaving(&engine, &["slack"]).unwrap();
    assert!(
        !rows(&found, &fixture)
            .iter()
            .any(|(_, path)| path.contains("helium"))
    );
    for verdict in ["safe", "review"] {
        let rule =
            format!("[[entry]]\npath = '~/.config/net.imput.helium'\nverdict = '{verdict}'\n");
        write_rules(&fixture, &rule);
        assert!(common::engine(&fixture).rules_error().is_some());
    }
}

/// Their folders don't have their names, so the catalog says whose they are.
#[test]
fn firefox_and_brave_own_their_folders_if_they_are_the_only_ones() {
    let now = SystemTime::now();
    let with = |apps: &[(&str, &str)]| {
        let fixture = Fixture::new()
            .with_apps()
            .file("me/.mozilla/firefox/a/logins.json", 4_000_000, now)
            .file("me/.cache/mozilla/firefox/a", 2_000_000, now)
            .file(
                "me/.config/BraveSoftware/Brave-Browser/Login Data",
                3_000_000,
                now,
            );
        apps.iter().fold(fixture, |fixture, (package, name)| {
            let program = format!("/usr/bin/{name}");
            let entry = format!("Name={name}\nExec={program}");
            let list = format!("/usr/share/applications/{name}.desktop\n{program}\n");
            fixture
                .with_package(package, "", &[&program])
                .text(&format!("var/lib/dpkg/info/{package}.list"), &list)
                .with_entry(name, &entry)
        })
    };
    let folders = |fixture: &Fixture, name: &str| {
        let found = rows(&leaving(&engine(fixture), &[name]).unwrap(), fixture);
        let paths = found.into_iter().map(|(_, path)| path);
        paths
            .filter(|path| path.starts_with("me/"))
            .collect::<Vec<_>>()
    };
    let (firefox, brave) = (("firefox", "firefox"), ("brave-browser", "brave-browser"));
    let fixture = with(&[firefox, brave]);
    assert_eq!(
        folders(&fixture, "firefox"),
        ["me/.mozilla", "me/.cache/mozilla"]
    );
    assert_eq!(
        folders(&fixture, "brave-browser"),
        ["me/.config/BraveSoftware"]
    );
    let plan = plan_all(&leaving(&engine(&fixture), &["firefox"]).unwrap());
    let engine_of = engine(&fixture);
    engine_of
        .remove(plan.ready().next().unwrap(), &|| {})
        .unwrap();
    assert_eq!(common::moved(&engine_of, &plan).len(), 2);
    assert!(!home(&fixture).join(".mozilla").exists());

    // Two that fit have no owner, also if one is only a program.
    let none: [&str; 0] = [];
    let two = with(&[firefox, ("firefox-esr", "firefox-esr")]);
    assert_eq!(folders(&two, "firefox"), none);
    assert_eq!(folders(&two, "firefox-esr"), none);
    let editions = with(&[brave, ("brave-browser-beta", "brave-browser-beta")]);
    assert_eq!(folders(&editions, "brave-browser"), none);
    let program = with(&[("firefox-esr", "firefox-esr")]).text("me/.local/bin/firefox", "");
    assert_eq!(folders(&program, "firefox-esr"), none);
    // A snap has its folder of its own, so it never owns this one.
    let snap = with(&[]).with_snap("firefox", "Firefox", "strict");
    assert_eq!(folders(&snap, "firefox"), none);
    let both = with(&[("firefox-esr", "firefox-esr")]).with_snap("firefox", "Firefox", "strict");
    assert_eq!(
        folders(&both, "firefox-esr"),
        ["me/.mozilla", "me/.cache/mozilla"]
    );
}
