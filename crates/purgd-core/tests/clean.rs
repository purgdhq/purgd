mod common;

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use common::{Mounted, disk, run, walk};
use purgd_core::assess::{Rows, assess};
use purgd_core::catalog::Catalog;
use purgd_core::clean::{Checks, Plan, Step, Watch, apply, plan};
use purgd_core::engine::{Failure, Reason};
use purgd_core::platform::{Family, Home, OpenFiles};
use purgd_core::store::{Action, Status, Store};
use purgd_core::trash::Trash;
use purgd_core::walker::{Folder, Scan, Totals};
use purgd_fixtures::Fixture;

static RUN: AtomicBool = AtomicBool::new(false);

/// A home in `me`, with its Trash in `me/data` and its cache in `cache`.
struct Setup {
    fixture: Fixture,
    home: Home,
    catalog: Catalog,
}

impl Setup {
    fn new(files: &str, rules: &str) -> Self {
        Self::with(Fixture::new(), files, rules)
    }

    fn with(fixture: Fixture, files: &str, rules: &str) -> Self {
        let add = |fixture: Fixture, file| fixture.file(file, 5000, SystemTime::UNIX_EPOCH);
        let fixture = files.split_whitespace().fold(fixture, add);
        let root = fixture.root();
        let home = Home::with_variables(root.join("me"), |name| match name {
            "XDG_DATA_HOME" => Some(root.join("me/data").into()),
            "XDG_CACHE_HOME" => Some(root.join("cache").into()),
            _ => None,
        });
        let mut catalog = Catalog::new(&home, Family::Apt);
        fs::write(root.join("rules.toml"), rules).unwrap();
        catalog.load_rules(&root.join("rules.toml"));
        Self {
            fixture,
            home,
            catalog,
        }
    }

    fn path(&self, path: &str) -> PathBuf {
        self.fixture.root().join(path)
    }

    fn checks<'c>(&'c self, open: &'c OpenFiles) -> Checks<'c> {
        Checks {
            catalog: &self.catalog,
            open,
            watch: Watch {
                stop: &RUN,
                on_file: &|| {},
            },
        }
    }

    /// Confirms those that come after a `!`.
    fn plan(&self, paths: &str) -> Plan {
        let homes = std::slice::from_ref(&self.home);
        let scan = walk(&[self.fixture.root()], homes, &[]);
        let assessment = assess(
            &Rows::default(),
            &scan,
            &self.catalog,
            &OpenFiles::default(),
        );
        let (mut selection, mut confirmed) = (HashSet::new(), HashSet::new());
        for path in paths.split(' ') {
            let full = self.path(path.trim_start_matches('!'));
            let i = assessment.findings.iter().position(|f| f.path == full);
            selection.insert(i.unwrap_or_else(|| panic!("no finding: {path}")));
            confirmed.extend(i.filter(|_| path.starts_with('!')));
        }
        let open = OpenFiles::default();
        plan(&assessment, self.checks(&open), &selection, &confirmed)
    }

    fn apply(&self, plan: &Plan) -> Vec<Result<Action, Failure>> {
        let store = Store::open(&self.path("log/purgd.db")).unwrap();
        let mut seen = Vec::new();
        let trash = Trash::new(&self.home, &[]);
        let mut on_item = |action: &Action| {
            let is_failed = matches!(action.result, Status::Failed(_));
            assert_eq!(action.path.exists(), is_failed);
            seen.push(action.path.clone());
        };
        let actions = apply(plan, &self.catalog, &trash, &store, &RUN, &mut on_item);
        let paths: Vec<_> = actions.iter().map(|action| action.path.clone()).collect();
        assert_eq!(seen, paths);
        actions.into_iter().map(result).collect()
    }
}

fn result(action: Action) -> Result<Action, Failure> {
    match action.result {
        Status::Failed(why) => Err(why),
        _ => Ok(action),
    }
}

fn protect(path: &str) -> String {
    format!(
        "[[entry]]\nname = 'Mine'\npath = '{path}'\nwhat = 'x'\nif-removed = 'x'\nprotect = true\n"
    )
}

#[test]
fn only_what_may_go_is_ready() {
    let files = "me/.claude/a me/Documents/a me/.ssh/id me/.npm/_npx/mine/a me/.cache/pip/a \
        cache/pip/a me/env/pyvenv.cfg me/.cargo/registry/a";
    let setup = Setup::new(files, &protect("~/.npm/_npx/mine"));
    for (path, reason) in [
        ("me/.claude", "It has to stay"),
        ("me/Documents", "It has to stay"),
        ("me/.ssh", "It has to stay"),
        ("me/.npm/_npx", "Can't be cleaned as a whole"),
        ("me/env", "Look at it first"),
        ("cache/pip", "It's outside your home folder"),
    ] {
        let plan = setup.plan(path);
        let Step::Refused(given) = &plan.items[0].step else {
            panic!("{path}: {:?}", plan.items[0].step);
        };
        assert!(given.to_string().starts_with(reason), "{path}: {given}");
        assert!(setup.apply(&plan).is_empty());
        assert!(setup.path(path).exists());
    }
    for path in ["!me/.claude", "!me/Documents", "!me/.ssh", "!me/.npm/_npx"] {
        assert_ne!(setup.plan(path).items[0].step, Step::Ready, "{path}");
    }
    let plan = setup.plan("me/.cache/pip !me/env");
    assert!(plan.items.iter().all(|item| item.step == Step::Ready));
    let sizes = [
        "me/.cache/pip",
        "me/.cache/pip/a",
        "me/env",
        "me/env/pyvenv.cfg",
    ];
    let sizes = sizes.map(|path| disk(&setup.path(path)));
    let bytes = plan.items.iter().map(|item| item.bytes);
    assert_eq!(bytes.sum::<u64>(), sizes.iter().sum::<u64>());

    let broken = Setup::new(files, "[[entry]]\nnam = 1\n").plan("me/.cache/pip !me/env");
    for item in broken.items {
        let is_error = |reason: &Reason| reason.to_string().starts_with("Your rules can't be used");
        assert!(matches!(&item.step, Step::Refused(reason) if is_error(reason)));
    }
}

#[test]
fn what_a_tool_cleans_is_left_to_the_user() {
    let setup = Setup::new("", "");
    let mut scan = Scan::default();
    scan.folders.push(Folder {
        name: OsStr::new("/var/cache/apt/archives").into(),
        id: (1, 1),
        parent: None,
        totals: Totals::default(),
        sensitive: false,
    });
    let open = OpenFiles::default();
    let found = assess(&Rows::default(), &scan, &setup.catalog, &open);
    let all = HashSet::from([0]);
    let plan = plan(&found, setup.checks(&open), &all, &all);
    assert_eq!(plan.items[0].step, Step::Run("sudo apt-get clean".into()));
    assert!(setup.apply(&plan).is_empty());
}

fn hold(path: &Path) -> Child {
    let file = File::open(path).unwrap();
    let mut program = Command::new("sleep");
    program.arg("60").stdin(file).spawn().unwrap()
}

fn stop(program: &mut Child) {
    program.kill().unwrap();
    program.wait().unwrap();
}

#[test]
fn an_inner_finding_is_not_taken_along() {
    let rules = "[[entry]]\nname = 'Inner'\npath = '~/.npm/_npx/mine'\nwhat = 'x'\nif-removed = 'x'\n\
        verdict = 'review'\n";
    let setup = Setup::new("me/.npm/_npx/mine/a me/.npm/_npx/b", rules);
    let inner = setup.path("me/.npm/_npx/mine");
    let steps = |paths: &str| {
        let plan = setup.plan(paths);
        plan.items
            .into_iter()
            .map(|item| item.step)
            .collect::<Vec<_>>()
    };
    let names_inner = |step: &Step| match step {
        Step::Refused(reason) => reason.to_string().starts_with(inner.to_str().unwrap()),
        _ => false,
    };
    assert!(names_inner(&steps("me/.npm/_npx")[0]));
    // Selected, but not confirmed.
    assert!(names_inner(&steps("me/.npm/_npx me/.npm/_npx/mine")[1]));

    let both = setup.plan("me/.npm/_npx !me/.npm/_npx/mine");
    assert!(both.items.iter().all(|item| item.step == Step::Ready));
    // The inner one is in use, so the outer one stays as well.
    let mut program = hold(&inner.join("a"));
    let results = setup.apply(&both);
    assert!(
        results[0]
            .as_ref()
            .unwrap_err()
            .error
            .starts_with("In use by sleep.")
    );
    let error = results[1].as_ref().unwrap_err();
    assert!(
        error.error.ends_with("is inside and has to stay."),
        "{error}"
    );
    stop(&mut program);
    assert!(setup.apply(&both).iter().all(Result::is_ok));
    assert!(!setup.path("me/.npm/_npx").exists());
}

/// Like the list, so that people see it go down.
#[test]
fn the_largest_moves_first_but_never_before_what_is_inside() {
    // Three deep, each larger than what is inside, and one that is smaller than what is inside.
    let sizes = [
        ("a", 6),
        ("a/b", 4),
        ("a/b/c", 2),
        ("d", 5),
        ("e", 1),
        ("e/f", 3),
        ("asks", 7),
    ];
    let files = sizes.map(|(path, count)| {
        let files = (0..count).map(|i| format!("me/{path}/file-{i} "));
        files.collect::<String>()
    });
    let rules = sizes.map(|(path, _)| {
        let verdict = if path == "asks" { "review" } else { "safe" };
        format!("[[entry]]\nname = 'x'\npath = '~/{path}'\nverdict = '{verdict}'\n")
    });
    let new = || Setup::new(&files.concat(), &rules.concat());
    let names = |setup: &Setup, plan: &Plan| {
        assert!(plan.items.iter().all(|item| item.step == Step::Ready));
        let home = setup.path("me");
        let paths = plan.items.iter().map(|item| &item.path);
        let names = paths.map(|path| path.strip_prefix(&home).unwrap().to_str().unwrap());
        names.collect::<Vec<_>>().join(" ")
    };
    let all = "me/a me/a/b me/a/b/c me/d me/e me/e/f !me/asks";
    let setup = new();
    let plan = setup.plan(all);
    assert_eq!(names(&setup, &plan), "a/b/c a/b asks a d e/f e");
    assert!(setup.apply(&plan).iter().all(Result::is_ok));

    // What stays inside keeps all of those around it, and nothing else. Only the inner one
    // notices that it is another folder now.
    let setup = new();
    let plan = setup.plan(all);
    fs::rename(setup.path("me/a/b/c"), setup.path("me/away")).unwrap();
    fs::create_dir(setup.path("me/a/b/c")).unwrap();
    fs::write(setup.path("me/a/b/c/new"), "mine").unwrap();
    let results = setup.apply(&plan);
    let stayed = plan.items.iter().zip(&results);
    let stayed = stayed.filter(|(_, result)| result.is_err());
    let stayed: Vec<_> = stayed.map(|(item, _)| item.path.clone()).collect();
    assert_eq!(
        stayed,
        ["me/a/b/c", "me/a/b", "me/a"].map(|path| setup.path(path))
    );
    for path in ["a/b/c/new", "a/b/file-0", "a/file-0"] {
        assert!(setup.path("me").join(path).exists(), "{path}");
    }
    for path in ["d", "e", "asks"] {
        assert!(!setup.path("me").join(path).exists(), "{path}");
    }
}

/// A scan has them in the order of the disk, which differs from one filesystem to the next.
#[test]
fn equal_ones_move_in_the_order_of_their_paths() {
    let folders = ["b", "a", "a/in", "d", "c", "big"];
    let rule =
        |path: &&str| format!("[[entry]]\nname = 'x'\npath = '~/{path}'\nverdict = 'safe'\n");
    let files = "me/b/x me/a/in/x me/d/x me/c/x me/big/x";
    let setup = Setup::new(files, &folders.iter().map(rule).collect::<String>());
    let me = setup.path("me");
    let folder = |i: usize, name: &OsStr, parent, disk| Folder {
        name: name.into(),
        id: (1, i as u64),
        parent,
        totals: Totals {
            disk,
            ..Totals::default()
        },
        sensitive: false,
    };
    for order in [
        ["b", "a", "d", "big", "c"],
        ["c", "d", "big", "a", "b"],
        ["a", "b", "big", "c", "d"],
    ] {
        let mut scan = Scan::default();
        scan.folders.push(folder(1, me.as_os_str(), None, 100));
        for name in order {
            // Without what is inside, `a` is as large as the others.
            let disk = match name {
                "a" => 20,
                "big" => 30,
                _ => 10,
            };
            let i = scan.folders.len();
            scan.folders
                .push(folder(i + 1, name.as_ref(), Some(0), disk));
            if name == "a" {
                let inner = folder(i + 2, "in".as_ref(), Some(i as u32), 10);
                scan.folders.push(inner);
            }
        }
        let open = OpenFiles::default();
        let found = assess(&Rows::default(), &scan, &setup.catalog, &open);
        assert_eq!(found.findings.len(), folders.len());
        let mut list: Vec<_> = found.findings.iter().collect();
        list.sort_by_key(|finding| finding.place());
        let list: Vec<_> = list.iter().map(|finding| finding.path.clone()).collect();
        assert_eq!(
            list,
            ["big", "a", "a/in", "b", "c", "d"].map(|name| me.join(name))
        );

        let all = (0..folders.len()).collect();
        let plan = plan(&found, setup.checks(&open), &all, &HashSet::new());
        let paths: Vec<_> = plan.items.into_iter().map(|item| item.path).collect();
        assert_eq!(
            paths,
            ["a/in", "big", "a", "b", "c", "d"].map(|name| me.join(name))
        );
    }
}

#[test]
fn everything_is_checked_again_before_it_moves() {
    type Change = fn(&Setup, &Path);
    let changes: [(&str, Change); 7] = [
        ("It's something else now. Scan again.", |setup, path| {
            fs::rename(path, setup.path("me/away")).unwrap();
            fs::create_dir(path).unwrap();
        }),
        ("It is or goes through a symlink", |setup, _| {
            fs::rename(setup.path("me/.cache"), setup.path("me/real")).unwrap();
            symlink("real", setup.path("me/.cache")).unwrap();
        }),
        ("It has to stay: Mine", |setup, _| {
            fs::write(setup.path("rules.toml"), protect("~/.cache")).unwrap();
        }),
        ("It has to stay: Mine", |setup, _| {
            fs::write(setup.path("rules.toml"), protect("~/.cache/pip/a/b")).unwrap();
        }),
        ("Your rules can't be used", |setup, _| {
            fs::write(setup.path("rules.toml"), "broken").unwrap();
        }),
        ("It can't be checked", |_, path| {
            set_mode(&path.join("a"), 0o000);
        }),
        ("It no longer exists", |_, path| {
            fs::remove_dir_all(path).unwrap();
        }),
    ];
    for (reason, change) in changes {
        let setup = Setup::new("me/.cache/pip/a/b", "");
        let path = setup.path("me/.cache/pip");
        let plan = setup.plan("me/.cache/pip");
        change(&setup, &path);
        let store = Store::open(&setup.path("log/purgd.db")).unwrap();
        let trash = Trash::new(&setup.home, &[]);
        let mut actions = apply(&plan, &setup.catalog, &trash, &store, &RUN, &mut |_| {});
        let logged = store.actions().unwrap().remove(0);
        let of = |action: &Action| {
            (
                action.path.clone(),
                action.item.clone(),
                action.result.clone(),
            )
        };
        assert_eq!(of(&logged), of(&actions[0]));
        let error = result(actions.remove(0)).unwrap_err();
        assert!(error.to_string().starts_with(reason), "{error}");
        assert!(trash.list().unwrap().is_empty());
        if path.join("a").exists() {
            set_mode(&path.join("a"), 0o700);
        }
    }
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn what_is_in_use_stays_and_the_rest_moves() {
    let setup = Setup::new("me/.cache/pip/a/b me/.npm/_cacache/a me/env/pyvenv.cfg", "");
    let plan = setup.plan("me/.cache/pip me/.npm/_cacache !me/env");
    let mut other = hold(&setup.path("me/.cache/pip/a/b"));
    let mut program = Command::new("sleep");
    let folder = setup.path("me/env");
    let mut program = program.arg("60").current_dir(folder).spawn().unwrap();
    let results = setup.apply(&plan);
    stop(&mut program);
    stop(&mut other);
    let errors: Vec<_> = results.iter().filter_map(|r| r.as_ref().err()).collect();
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(errors.contains(&&Failure::new(
        "In use by sleep.",
        "Close it, then run again."
    )));

    let moved: Vec<_> = results.into_iter().flatten().collect();
    assert_eq!(
        (moved.len(), &moved[0].path),
        (1, &setup.path("me/.npm/_cacache"))
    );
    let item = plan.items.iter().find(|item| item.path == moved[0].path);
    assert_eq!(moved[0].bytes, item.unwrap().bytes);
    let trash = Trash::new(&setup.home, &[]);
    let store = Store::open(&setup.path("log/purgd.db")).unwrap();
    trash.restore(&store, &trash.list().unwrap()[0]).unwrap();
    assert!(setup.path("me/.npm/_cacache/a").exists());
}

/// What is in use has its place in the plan like the others, and doesn't stop those next to it.
#[test]
fn a_plan_refuses_what_is_in_use_in_its_place() {
    let rule = |name| format!("[[entry]]\nname = 'x'\npath = '~/{name}'\nverdict = 'safe'\n");
    let rules: String = ["a", "b", "c", "c/in"].map(rule).concat();
    let setup = Setup::new("me/a/x me/b/x me/c/x me/c/in/x", &rules);
    let homes = std::slice::from_ref(&setup.home);
    let scan = walk(&[setup.fixture.root()], homes, &[]);
    let id = |path: &str| {
        let meta = fs::metadata(setup.path(path)).unwrap();
        (meta.dev(), meta.ino())
    };
    let open = OpenFiles {
        in_use: ["me/b/x", "me/c/in/x"]
            .map(|path| (id(path), ["vlc".into()].into()))
            .into(),
        ..OpenFiles::default()
    };
    let found = assess(&Rows::default(), &scan, &setup.catalog, &open);
    let all = (0..found.findings.len()).filter(|i| found.findings[*i].freed > 0);
    let all = all
        .filter(|i| found.findings[*i].entry.name == "x")
        .collect();
    let plan = plan(&found, setup.checks(&open), &all, &HashSet::new());
    let is_used =
        |step: &Step| matches!(step, Step::Refused(Reason::InUse(by)) if by[..] == ["vlc"]);
    let steps = plan.items.iter().map(|item| {
        let path = item.path.strip_prefix(setup.path("me")).unwrap();
        (
            path.to_str().unwrap(),
            item.step == Step::Ready,
            is_used(&item.step),
        )
    });
    let mut steps: Vec<_> = steps.collect();
    // Folders have other sizes on other filesystems.
    let at = |name| steps.iter().position(|step| step.0 == name);
    assert!(at("a") < at("b") && at("c/in") < at("c"), "{steps:?}");
    steps.sort_unstable();
    let expected = [
        ("a", true, false),
        ("b", false, true),
        ("c", false, true),
        ("c/in", false, true),
    ];
    assert_eq!(steps, expected);
}

/// CI runs this as root.
#[test]
fn a_drive_mounted_inside_since_the_scan_is_not_taken_along() {
    if fs::metadata("/proc/self").unwrap().uid() != 0 {
        eprintln!("skipped: mounting needs root");
        return;
    }
    let setup = Setup::new("me/.cache/pip/a me/.cache/pip/drive/below", "");
    let plan = setup.plan("me/.cache/pip");
    let drive = setup.path("me/.cache/pip/drive");
    run("mount -t tmpfs tmpfs", &[&drive]);
    let _mounted = Mounted(drive.clone());
    fs::write(drive.join("mine"), "text").unwrap();
    let [result] = &setup.apply(&plan)[..] else {
        panic!("one item");
    };
    let error = result.as_ref().unwrap_err().to_string();
    let reason = "another drive or subvolume is inside it";
    assert!(error.contains(reason), "{error}");
    assert_eq!(fs::read_to_string(drive.join("mine")).unwrap(), "text");
}

/// CI runs this as root.
#[test]
fn space_shared_with_copies_is_not_counted() {
    if fs::metadata("/proc/self").unwrap().uid() != 0 {
        eprintln!("skipped: mounting needs root");
        return;
    }
    for fs_type in ["btrfs", "xfs"] {
        let disk = Fixture::new()
            .dir("mount")
            .sparse_file("image", 1 << 30, SystemTime::now());
        let (image, mount) = (disk.root().join("image"), disk.root().join("mount"));
        run(&format!("mkfs.{fs_type} -q"), &[&image]);
        run("mount -o loop", &[&image, &mount]);
        let _mounted = Mounted(mount.clone());
        let files = "me/.cache/pip/copied me/.cache/pip/alone me/.cache/pip/twice";
        let setup = Setup::with(Fixture::new_in(&mount).unwrap(), files, "");
        // Small files can be inside the metadata, which is never shared.
        for name in ["copied", "alone", "twice"] {
            fs::write(setup.path("me/.cache/pip").join(name), [1; 1 << 20]).unwrap();
        }
        run("sync -f", &[&mount]);
        let before = setup.plan("me/.cache/pip");
        assert!(!before.may_free_more, "{fs_type}");

        let copy = |from: &str, to: &str| {
            run("cp --reflink=always", &[&setup.path(from), &setup.path(to)]);
        };
        copy("me/.cache/pip/copied", "me/copy");
        // One with a second name elsewhere isn't counted, so it can't be taken off.
        copy("me/.cache/pip/twice", "me/twice-copy");
        fs::hard_link(setup.path("me/.cache/pip/twice"), setup.path("me/twice")).unwrap();
        run("sync -f", &[&mount]);
        let after = setup.plan("me/.cache/pip");
        assert!(after.may_free_more, "{fs_type}");
        let bytes = [before, after].map(|plan| plan.items[0].bytes);
        assert_eq!(bytes[1], bytes[0] - (2 << 20), "{fs_type}");
    }
}

#[test]
fn moved_folders_count_once_and_links_lead_nowhere() {
    let files = "me/ai/hub/models--a/x me/ai/hub/mine/x me/ai/token me/.ssh/blobs/x \
        me/torch/hub/x me/torch/x me/link2/x";
    let mut setup = Setup::new(files, "");
    symlink(setup.path("me/.ssh"), setup.path("me/link")).unwrap();
    let root = setup.fixture.root();
    let home = Home::with_variables(root.join("me"), |name| match name {
        "HF_HOME" => Some(root.join("me/ai").into()),
        "HF_HUB_CACHE" | "HUGGINGFACE_HUB_CACHE" => Some(root.join("me/ai/hub").into()),
        "OLLAMA_MODELS" => Some(root.join("me/link").into()),
        "TORCH_HOME" => Some(root.join("me/torch").into()),
        "MAMBA_ROOT_PREFIX" => Some(root.join("me/not-there").into()),
        _ => None,
    });
    setup.catalog = Catalog::new(&home, Family::Apt);
    setup.home = home;
    let scan = walk(&[root], std::slice::from_ref(&setup.home), &[]);
    let assessment = assess(
        &Rows::default(),
        &scan,
        &setup.catalog,
        &OpenFiles::default(),
    );
    let found = assessment.findings.iter().map(|found| {
        let path = found.path.strip_prefix(setup.path("me")).unwrap();
        (path.to_str().unwrap(), found.clean.is_some())
    });
    let mut found: Vec<_> = found.collect();
    found.sort_unstable();
    let expected = [(".ssh", false), ("ai/hub", true), ("torch/hub", true)];
    assert_eq!(found, expected);
}
