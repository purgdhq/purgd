//! Without mounts only the temp home is scanned. purgd's own files and the Trash are in there too.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs::{self, File, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::SystemTime;

use clap::Parser;
use purgd_core::engine::{Engine, Failure, quote};
use purgd_core::platform::{Home, MountKind, Space, parse_mounts};
use purgd_fixtures::Fixture;
use serde_json::{Value, json};

use crate::keys::Key;
use crate::screen::{Screen, label, plain};
use crate::text::{names, shorten, size, width_of};
use crate::{Cli, fail, help, obey};

const YES: Key = Key::Enter;
const SPACE: Key = Key::Char(' ');

#[derive(Clone, Default)]
pub struct Output(pub Rc<RefCell<Vec<u8>>>);

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct Demo {
    pub fixture: Fixture,
    pub engine: Engine,
}

/// Rules for the folders of `Demo::fill`: "Item 10" and so on. The name of the last one can have
/// more at its `end`.
pub fn rules_for_filled(end: &str) -> String {
    let rule = |i| {
        let end = if i == 29 { end } else { "" };
        format!("[[entry]]\npath = '~/f{i}'\nverdict = 'safe'\nname = 'Item {i}{end}'\n")
    };
    (10..30).map(rule).collect()
}

/// If it failed, the reason comes last.
pub struct Shown {
    pub text: String,
    pub is_done: bool,
}

impl Demo {
    pub fn new() -> Self {
        let now = SystemTime::now();
        let fixture = Fixture::new()
            .file("me/.npm/_cacache/a", 3_000_000, now)
            .file("me/.cache/pip/a", 2_000_000, now)
            .file("me/.cache/yarn/a", 1_100_000, now)
            .file("me/.cache/thumbnails/a", 500_000, now)
            .file("me/dev/old-app/Cargo.toml", 10, now)
            .file("me/dev/old-app/target/a", 4_000_000, now)
            .file("me/Downloads/a.iso", 1_500_000, now)
            .file("me/Documents/a", 9_000_000, now);
        let engine = Self::engine(&fixture);
        Self { fixture, engine }
    }

    pub fn with_rules(rules: &str) -> Self {
        let demo = Self::new();
        fs::create_dir_all(demo.path(".config/purgd")).unwrap();
        fs::write(demo.path(".config/purgd/rules.toml"), rules).unwrap();
        let engine = Self::engine(&demo.fixture);
        Self { engine, ..demo }
    }

    fn engine(fixture: &Fixture) -> Engine {
        Self::engine_in(fixture.root())
    }

    pub fn engine_in(root: PathBuf) -> Engine {
        let home = Home::new(root.join("me"));
        let mut engine = Engine::new(home, Vec::new()).unwrap();
        engine.root = root;
        engine
    }

    /// Adds the folders `f10` to `f29`, with a file of so many `bytes` in each.
    pub fn fill(&self, bytes: impl Fn(usize) -> usize) {
        for i in 10..30 {
            let folder = self.path(&format!("f{i}"));
            fs::create_dir(&folder).unwrap();
            fs::write(folder.join("a"), vec![1; bytes(i)]).unwrap();
        }
    }

    pub fn path(&self, inside: &str) -> PathBuf {
        self.fixture.root().join("me").join(inside)
    }

    /// With keys, there is a terminal.
    fn show(&self, words: &str, columns: Option<usize>, keys: &[Key]) -> Shown {
        let output = Output::default();
        let is_fancy = columns.is_some();
        let mut screen = Screen::new(Box::new(output.clone()), columns.unwrap_or(80), is_fancy);
        screen.can_ask = !keys.is_empty();
        screen.pressed = keys.iter().copied().collect();
        let words = ["purgd"].into_iter().chain(words.split_whitespace());
        let cli = Cli::try_parse_from(words).unwrap();
        screen.options = cli.options;
        let result = obey(&cli.command.unwrap(), &self.engine, &mut screen);
        assert!(screen.pressed.is_empty(), "not all keys were used");
        let is_done = result.unwrap_or_else(|failure| {
            // Plain ones go to stderr.
            screen.is_fancy = true;
            fail(&failure, &mut screen);
            false
        });
        let text = String::from_utf8(output.0.take()).unwrap();
        Shown {
            text: without_codes(&text),
            is_done,
        }
    }

    pub fn plain(&self, words: &str) -> Shown {
        self.show(words, None, &[])
    }

    #[track_caller]
    fn refuses(&self, words: &str, texts: &[&str]) {
        assert!(!self.plain(words).has(texts).is_done, "{words}");
    }

    fn json(&self, words: &str) -> (Value, bool) {
        let shown = self.plain(&format!("{words} --json"));
        (serde_json::from_str(&shown.text).unwrap(), shown.is_done)
    }
}

impl Shown {
    #[track_caller]
    fn has(&self, texts: &[&str]) -> &Self {
        for text in texts {
            assert!(self.text.contains(text), "no {text:?} in:\n{}", self.text);
        }
        self
    }
}

pub fn without_codes(text: &str) -> String {
    let codes = text.split("\x1b[").enumerate().map(|(i, part)| match i {
        0 => part,
        _ => {
            part.trim_start_matches(|c: char| !c.is_ascii_alphabetic())
                .split_at(1)
                .1
        }
    });
    codes.collect()
}

#[test]
fn what_each_command_tells() {
    let demo = Demo::new();
    assert_eq!(demo.plain("scan -q").text.lines().count(), 3);
    // Not empty: how much an empty folder takes depends on the filesystem.
    fs::create_dir(demo.path(".cache/uv")).unwrap();
    fs::write(demo.path(".cache/uv/a"), vec![1; 700_000]).unwrap();
    for (words, texts) in [
        (
            "scan",
            &[
                "    5 items",
                "    2 items",
                "3 MB  npm cache ",
                "          2 more. ",
            ][..],
        ),
        ("scan --all", &["2 small items, ", "~/dev/old-app/target\n"]),
        (
            "explain old-app",
            &[
                "~/dev/old-app/target",
                "Why ask ",
                "If removed ",
                "Comes back ",
                "purgd clean --review old-app",
            ],
        ),
        ("explain old-app -v", &["    4 MB  a "]),
        (
            "explain uv",
            &[
                "●  Safe",
                "Not in use now",
                "Want it gone?  purgd clean uv\n",
            ],
        ),
        (
            "explain downloads",
            &["Never cleaned whole. Want to offer old files?  purgd rules\n"],
        ),
        ("trash", &["The Trash is empty."]),
        ("history", &["Nothing was cleaned yet."]),
        ("clean pip --yes", &["Moved 2 MB, 1 item, "]),
        (
            "trash",
            &["1 item, 2 MB.", "~/.cache/pip ", "purgd trash delete"],
        ),
        ("history", &["Moved to Trash          2 MB  pip cache\n"]),
    ] {
        assert!(demo.plain(words).has(texts).is_done, "{words}");
    }
    // Also with --quiet. JSON has it in one text.
    let next = "\n\n┃ See what it knows.  purgd scan --all\n";
    demo.refuses("explain nothing-like-it", &[next]);
    demo.refuses("explain nothing-like-it -q", &[next]);
    let (error, _) = demo.json("explain nothing-like-it");
    assert_eq!(error["next"], "See what it knows: purgd scan --all");
    assert_eq!(error.as_object().unwrap().len(), 2);
    demo.refuses("trash delete", &["Run it in a terminal to confirm."]);
    demo.plain("trash").has(&["1 item"]);
}

#[test]
fn json_has_exact_bytes() {
    let demo = Demo::new();
    let (scan, _) = demo.json("scan");
    let items = scan["items"].as_array().unwrap().iter();
    let safe = items.filter(|item| item["group"] == "safe");
    let bytes: u64 = safe.map(|item| item["bytes"].as_u64().unwrap()).sum();
    assert!(
        bytes >= 6_600_000 && scan["safe"]["bytes"] == bytes,
        "{scan}"
    );
    let (explained, _) = demo.json("explain pip");
    assert_eq!(explained["path"], demo.path(".cache/pip").to_str().unwrap());

    let (refused, is_done) = demo.json("clean");
    assert_eq!(
        refused["next"],
        "Add --yes to clean Safe items without asking."
    );
    assert!(!is_done && demo.path(".cache/pip/a").exists());
    // Every item that stays, not only the first.
    let (stays, is_done) = demo.json("clean old-app downloads --yes");
    assert!(!is_done && stays["moved_bytes"] == 0);
    let left = stays["left"].as_array().unwrap().iter();
    let left: Vec<_> = left.map(|item| item["path"].as_str().unwrap()).collect();
    let expected = ["dev/old-app/target", "Downloads"].map(|path| demo.path(path));
    assert_eq!(left, expected.each_ref().map(|path| path.to_str().unwrap()));
    let (cleaned, is_done) = demo.json("clean pip --yes");
    assert!(is_done && !demo.path(".cache/pip/a").exists());
    assert_eq!(cleaned["moved_bytes"], explained["bytes"]);
    assert_eq!(cleaned["left"], Value::Array(Vec::new()));

    assert_eq!(demo.json("trash").0[0]["name"], "pip cache");
    let (refused, is_done) = demo.json("trash delete");
    assert_eq!(refused["error"], "Nothing was deleted.");
    assert!(!is_done && demo.json("trash").0[0]["name"] == "pip cache");
    assert_eq!(
        demo.json("history").0["runs"][0]["bytes"],
        explained["bytes"]
    );
    assert_eq!(demo.json("rules").0, Value::Array(Vec::new()));
    assert_eq!(demo.json("rules check").0["error"], Value::Null);
}

#[test]
fn clean_without_a_terminal_only_shows_the_plan() {
    let demo = Demo::new();
    let shown = demo.plain("clean");
    assert!(!shown.is_done && demo.path(".npm/_cacache/a").exists());
    shown.has(&[
        "[✓]     3 MB  npm cache",
        "Needs a look first: purgd explain old-app",
        "Add --yes to clean Safe items without asking.",
    ]);
}

/// Other files can be in it.
#[test]
fn yes_never_takes_a_folder_that_a_setting_chose() {
    let now = SystemTime::now();
    let fixture = Demo::new()
        .fixture
        .file("me/data/pkgs/numpy-2/a", 3_000_000, now)
        .file("me/data/pkgs/thesis.odt", 2_000_000, now)
        .file("me/data/mine/a", 2_000_000, now)
        .file("me/dev/pkgs/my-own-code", 2_000_000, now)
        .file("me/dev/hub/my-own-code", 2_000_000, now)
        .file("me/dev/xet/my-own-code", 2_000_000, now);
    let root = fixture.root();
    let list = format!(
        "{0}/me/data/pkgs,{0}/me/data/mine,{0}/me/data/pkgs",
        root.display()
    );
    let home = Home::with_variables(root.join("me"), |name| match name {
        "CONDA_PKGS_DIRS" => Some(list.clone().into()),
        "MAMBA_ROOT_PREFIX" | "TORCH_HOME" | "HF_HOME" => Some(root.join("me/dev").into()),
        _ => None,
    });
    let mut engine = Engine::new(home, Vec::new()).unwrap();
    engine.root = root;
    let demo = Demo { fixture, engine };
    let scan = demo.plain("scan --all");
    assert_eq!(
        scan.text.matches("conda packages").count(),
        1,
        "{}",
        scan.text
    );
    demo.plain("explain moved-conda")
        .has(&["Needs a look", "a setting chose this folder"]);
    assert!(
        demo.plain("clean moved-conda --yes")
            .text
            .contains("Not moved")
    );
    demo.plain("clean --yes");
    assert!(
        demo.path("data/pkgs/numpy-2/a").exists() && demo.path("data/pkgs/thesis.odt").exists()
    );
    assert!(
        demo.path("dev/pkgs/my-own-code").exists() && demo.path("dev/hub/my-own-code").exists()
    );
    assert!(demo.path("dev/xet/my-own-code").exists());
    assert!(!demo.path(".cache/pip").exists());
}

#[test]
fn yes_never_takes_review_items() {
    let demo = Demo::new();
    // Not even after the user looked at it.
    demo.show("explain old-app", Some(100), &[YES])
        .has(&["\n✓  Added to your next clean.\n"]);
    demo.plain("explain old-app")
        .has(&["\n\nIt's in your next clean already, unticked until you tick it.\n"]);
    demo.refuses(
        "clean old-app --yes",
        &["Not moved", "purgd explain old-app"],
    );
    let all = demo.plain("clean --yes");
    assert!(all.has(&["✓  Moved 7 MB, 4 items, to the Trash\n"]).is_done);
    assert!(demo.path("dev/old-app/target/a").exists() && demo.path("Downloads/a.iso").exists());
    assert!(!demo.path(".npm/_cacache").exists());
    let left = "Nothing was moved.\n\n2 items, 6 MB, need a look first.  purgd explain <item>\n";
    let shown = demo.plain("clean --yes");
    assert!(shown.is_done && shown.text == left, "{}", shown.text);
    assert_eq!(demo.plain("clean --yes -q").text, "Nothing was moved.\n");
    demo.plain("scan")
        .has(&["\n\n2 items, 6 MB, need a look first.  purgd explain <item>\n"]);
    fs::remove_dir_all(demo.path("dev")).unwrap();
    fs::remove_dir_all(demo.path("Downloads")).unwrap();
    assert_eq!(demo.plain("clean --yes").text, "✓  All tidy.\n");
    assert_eq!(demo.plain("clean --yes -q").text, "");
    assert!(Cli::try_parse_from(["purgd", "clean", "--yes", "--review", "old-app"]).is_err());
}

#[test]
fn what_is_in_use_stays() {
    let demo = Demo::new();
    // purgd's own files are never in the way, so another program opens it.
    let file = File::open(demo.path(".cache/pip/a")).unwrap();
    demo.plain("explain pip")
        .has(&["Want it gone?  purgd clean pip\n"]);
    let mut other = Command::new("sleep").arg("60").stdin(file).spawn().unwrap();
    demo.refuses(
        "clean pip --yes",
        &[
            "Not moved: sleep is using it.",
            "run the same command again",
        ],
    );
    demo.plain("clean --yes")
        .has(&["~/.cache/pip left as is. In use by "]);
    assert!(demo.path(".cache/pip/a").exists() && !demo.path(".npm/_cacache").exists());
    // Normal, unless it was named.
    fs::create_dir_all(demo.path(".npm/_cacache")).unwrap();
    fs::write(demo.path(".npm/_cacache/a"), vec![1; 3_000_000]).unwrap();
    for (words, is_done) in [
        ("clean pip npm --yes", false),
        ("clean --yes", true),
        ("clean pip --yes", false),
    ] {
        for words in [words, &format!("{words} --json")] {
            let shown = demo.plain(words);
            assert_eq!(shown.is_done, is_done, "{words}: {}", shown.text);
        }
    }
    other.kill().unwrap();
    other.wait().unwrap();
}

#[test]
fn a_clean_that_could_not_move_everything_fails() {
    let demo = Demo::new();
    let set_mode = |mode| {
        let folder = demo.path(".cache");
        fs::set_permissions(folder, Permissions::from_mode(mode)).unwrap();
    };
    set_mode(0o500);
    if File::create(demo.path(".cache/new")).is_ok() {
        eprintln!("skipped: root may change every folder");
        return;
    }
    let shown = demo.plain("clean --yes");
    set_mode(0o700);
    shown.has(&[
        "✓  Moved 3 MB, 1 item, to the Trash",
        "You may not change it.",
    ]);
    assert!(!shown.is_done, "{}", shown.text);
}

#[test]
fn trash_counts_each_item_once_and_ends_if_stopped() {
    let demo = Demo::new();
    demo.plain("clean --yes");
    let words = "trash delete pip pip-cache ~/.cache/pip";
    demo.show(words, Some(100), &[YES])
        .has(&["Delete 2 MB for good"]);
    demo.engine.stop.store(true, Ordering::Relaxed);
    // Also before a list opens that waits for keys.
    for words in ["trash", "trash restore pip yarn"] {
        let shown = demo.show(words, Some(100), &[]);
        let is_ended = shown.text.ends_with("✕  Stopped. Nothing was changed.\n");
        assert!(!shown.is_done && is_ended, "{}", shown.text);
    }
    demo.engine.stop.store(false, Ordering::Relaxed);
    demo.plain("trash").has(&["4 items, 7 MB."]);
}

#[test]
fn two_items_from_one_path_have_their_own_names() {
    let demo = Demo::new();
    demo.plain("clean pip --yes");
    fs::create_dir_all(demo.path(".cache/pip")).unwrap();
    fs::write(demo.path(".cache/pip/new"), "new").unwrap();
    // The Trash only knows seconds.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    demo.plain("clean pip --yes");
    let path = demo.path(".cache/pip");
    for text in ["pip", "~/.cache/pip"] {
        let words = format!("trash restore {text}");
        let texts = [
            &*format!("{text} can mean 2 things: "),
            "pip-cache-2",
            "Use the name",
        ];
        demo.refuses(&words, &texts);
    }
    assert!(demo.plain("trash restore pip-cache").is_done);
    assert!(path.join("new").exists() && !path.join("a").exists());
    fs::remove_dir_all(&path).unwrap();
    // The older one is the only one now.
    assert!(demo.plain("trash restore pip-cache").is_done);
    assert!(path.join("a").exists());

    demo.plain("clean pip --yes");
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("new"), "new").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    demo.plain("clean pip --yes");
    // Both have the same path.
    let shown = demo.show("trash delete", Some(100), &[Key::Escape]);
    shown.has(&["~/.cache/pip  pip-cache\n", "~/.cache/pip  pip-cache-2\n"]);
    demo.show("trash delete pip-cache-2", Some(100), &[Key::Left, YES])
        .has(&["Delete 2 MB for good"]);
    assert!(demo.plain("trash restore pip-cache").is_done && path.join("new").exists());
}

/// The order in which they move, however they were named.
#[test]
fn named_items_are_listed_with_the_largest_first() {
    let demo = Demo::new();
    let shown = demo.plain("clean yarn pip npm --review old-app");
    let names = ["npm cache", "pip cache", "Yarn cache", "Rust build output"];
    let places = names.map(|name| shown.text.find(name).unwrap());
    assert!(places.is_sorted(), "{}", shown.text);

    // Equal ones by their path.
    let names = ["item-a", "item-b", "item-c", "item-d"];
    let rule = |name| format!("[[entry]]\npath = '~/{name}'\nverdict = 'safe'\nname = '{name}'\n");
    let demo = Demo::with_rules(&names.map(rule).concat());
    for name in ["item-c", "item-a", "item-d", "item-b"] {
        fs::create_dir(demo.path(name)).unwrap();
        fs::write(demo.path(name).join("a"), vec![1; 2_000_000]).unwrap();
    }
    for words in ["clean item-c item-a item-d item-b", "clean", "scan --all"] {
        let shown = demo.plain(words).text;
        let places = names.map(|name| shown.find(&format!("~/{name}")).unwrap());
        assert!(places.is_sorted(), "{words}: {shown}");
    }
}

#[test]
fn a_whole_clean() {
    let demo = Demo::new();
    demo.show("explain old-app", Some(100), &[YES]);
    for keys in [&[Key::Escape][..], &[Key::Right, YES], &[Key::Interrupt]] {
        demo.show("clean", Some(100), keys)
            .has(&["Nothing was moved."]);
        assert!(demo.path(".npm/_cacache/a").exists());
    }
    // Without npm. What was looked at is last, and not ticked.
    let shown = demo.show("clean", Some(100), &[SPACE, YES]);
    shown.has(&[
        "› [ ]",
        "[ ]     4 MB  Rust build output",
        "Move 3 items, 4 MB, to",
        "✓  Moved 4 MB, 3 items, to the Trash",
    ]);
    assert!(demo.path(".npm/_cacache/a").exists() && demo.path("dev/old-app/target/a").exists());
    assert!(!demo.path(".cache/pip").exists() && !demo.path(".cache/yarn").exists());
    // Naming it with --review still asks.
    demo.show("clean --review old-app", Some(100), &[YES])
        .has(&["Move 1 item, 4 MB, to"]);
    assert!(!demo.path("dev/old-app/target").exists());

    let one = [SPACE, Key::Char('r'), Key::Escape];
    demo.show("trash", Some(100), &one)
        .has(&["[✓]", "Restore 1", "✓  Restored "]);
    // The keys are named there already.
    let list = demo.show("trash", Some(100), &[Key::Escape]).text;
    assert!(
        list.contains("d delete for good") && !list.contains('┃'),
        "{list}"
    );
    demo.plain("trash restore pip")
        .has(&["✓  Restored 2 MB, 1 item\n   pip cache\n"]);
    assert!(demo.path(".cache/pip/a").exists());
    // Enter alone keeps them.
    demo.show("trash delete", Some(100), &[YES])
        .has(&["for good? This can't be undone.", "Nothing was deleted."]);
    let shown = demo.show("trash delete", Some(100), &[Key::Left, YES]);
    shown.has(&["✓  Deleted "]);
    assert!(
        shown.text.ends_with(" for good, 2 items\n"),
        "{}",
        shown.text
    );
    for item in ["~/.cache/yarn", "~/.cache/thumbnails"] {
        let has_path = shown.text.contains(&format!("  {item}\n"));
        assert_ne!(has_path, demo.path(&item[2..]).exists(), "{}", shown.text);
    }
    assert_eq!(demo.plain("trash").text, "The Trash is empty.\n");
    let history = demo.json("history").0;
    let runs = history["runs"].as_array().unwrap().iter();
    let all: Vec<_> = runs.map(|run| run["what"].as_str().unwrap()).collect();
    assert_eq!(all, ["delete", "restore", "restore", "clean", "clean"]);
}

#[test]
fn without_rules_there_is_an_example_that_works() {
    let mut demo = Demo::new();
    demo.engine.now = || panic!("a scan, without any rules");
    let shown = demo.plain("rules");
    shown.has(&["You have no rules.", "\n\nAdded one?  purgd rules check\n"]);
    let (_, example) = shown.text.split_once("An example for that file\n").unwrap();
    let (example, _) = example.split_once("\n\n").unwrap();
    let demo = Demo::with_rules(example);
    demo.plain("rules").has(&["protect   ~/dev/my-app"]);
}

#[test]
fn rules() {
    let demo = Demo::with_rules(
        "[[entry]]\npath = '~/.cache/pip'\nprotect = true\n
        [[entry]]\npath = '~/dev/logs'\nverdict = 'safe'\nolder-than-days = 30\n",
    );
    let shown = demo.plain("rules");
    shown.has(&[
        "~/.config/purgd/rules.toml  ✓  no mistakes",
        "  protect   ~/.cache/pip   never",
        "  clean     ~/dev/logs     when",
    ]);
    shown.has(&[
        "never cleaned, covers 1 item, 2 MB",
        "older than 30 days, nothing now",
    ]);
    demo.refuses("clean pip --yes", &[]);
    assert!(demo.path(".cache/pip/a").exists());

    // The item is called "Old-app output".
    let rule = "name = 'App output'\npath = '~/dev/*/target'\nverdict = 'safe'";
    let demo = Demo::with_rules(&format!("[[entry]]\n{rule}\n"));
    demo.plain("rules").has(&["always, 1 item, 4 MB"]);
    let explained = demo.plain("explain old-app").text;
    assert!(explained.contains("~/dev/old-app/target"), "{explained}");
    for unsaid in ["What it is", "If removed"] {
        assert!(!explained.contains(unsaid), "{explained}");
    }

    let demo = Demo::with_rules("[[entry]]\npaht = '~/x'\n");
    let next = "Fix that line, or move the file away.  purgd rules check\n";
    demo.refuses("clean -q", &[next]);
    for words in ["rules", "rules check", "clean", "clean --yes"] {
        demo.refuses(
            words,
            &["rules.toml, line 2", "2  paht = '~/x'", "Fix that line"],
        );
        let (json, is_done) = demo.json(words);
        assert!(!is_done && json["next"].as_str().unwrap().starts_with("Fix that line"));
    }
    assert!(demo.path(".npm/_cacache/a").exists());
    demo.plain("scan")
        .has(&["Your rules have a mistake, so purgd can't clean.  purgd rules check\n"]);
}

#[test]
fn text_on_the_screen() {
    let output = Output::default();
    let mut screen = Screen::new(Box::new(output.clone()), 80, false);
    // File names can't control the terminal.
    screen.print([plain("a\x1b[2Jb\nc\u{202e}d")]);
    assert_eq!(output.0.take(), b"a?[2Jb?c?d\n");
    help(&mut screen);
    let text = String::from_utf8(output.0.take()).unwrap();
    assert!(
        text.contains("\npurgd ") && text.contains("\nFirst time here\n"),
        "{text}"
    );
    let all = ["a", "b", "c", "d", "e"].map(str::to_owned);
    let joined = [1, 2, 3, 5].map(|number| names(&all[..number], 3, " and "));
    assert_eq!(joined, ["a", "a and b", "a, b and c", "a, b, c and 2 more"]);
    assert_eq!(names(&all, 3, ", "), "a, b, c, 2 more");
    for (bytes, text) in [(999_600, "1 MB"), (99_960_000_000, "100 GB")] {
        assert_eq!(size(bytes), text);
    }
    assert_eq!(
        shorten("~/.var/app/org.example/cache", 15),
        "~/.var/…/cache"
    );
    assert_eq!(shorten("/a/long-name", 8), "/a/…name");
    assert_eq!(shorten("日本語日本語", 6), "日…語");
    assert_eq!((width_of("日本e\u{301}"), &*shorten("abc", 0)), (5, ""));
    assert_eq!((width_of("⭐⚡✅❌➕🟢⬛"), width_of("☆☀✓✕➔▪■")), (14, 7));
    assert_eq!((&*quote("~/a-b"), &*quote("it's")), ("~/a-b", r"'it'\''s'"));
}

#[test]
fn hints_have_the_colour_of_what_they_say() {
    let demo = Demo::with_rules("broken");
    for words in ["clean", "rules"] {
        demo.refuses(
            words,
            &["\n\nFix that line, or move the file away.  purgd rules check\n"],
        );
    }
    let codes = |demo: &Demo, words: &str| {
        let output = Output::default();
        let mut screen = Screen::new(Box::new(output.clone()), 100, true);
        let cli = Cli::try_parse_from(["purgd"].into_iter().chain(words.split(' '))).unwrap();
        obey(&cli.command.unwrap(), &demo.engine, &mut screen).unwrap();
        let text = String::from_utf8(output.0.take()).unwrap();
        let bars = text.lines().filter(|line| line.contains('┃'));
        let bars: Vec<_> = bars.collect();
        assert_eq!(bars.len(), 1, "{text}");
        let code = bars[0][..7].to_owned();
        assert!(
            bars[0].starts_with(&format!("{code}┃ \x1b[0m{code}")),
            "{text}"
        );
        assert!(bars[0].contains("\x1b[0m  \x1b[1mpurgd "), "{text}");
        code
    };
    assert_eq!(codes(&demo, "scan"), "\x1b[1;31m");
    let demo = Demo::new();
    assert_eq!(codes(&demo, "scan"), "\x1b[1;32m");
    demo.plain("clean --yes");
    assert_eq!(codes(&demo, "scan"), "\x1b[1;33m");
    assert_eq!(codes(&demo, "trash"), "\x1b[1;31m");
    // The largest first, as all were moved today.
    let sizes = demo.json("trash").0;
    let sizes = sizes.as_array().unwrap().iter();
    let sizes: Vec<_> = sizes.map(|item| item["bytes"].as_u64().unwrap()).collect();
    assert!(
        sizes.len() == 4 && sizes.is_sorted_by(|a, b| a >= b),
        "{sizes:?}"
    );
}

#[test]
fn an_old_installer_needs_a_look() {
    let mut demo = Demo::new();
    let mut deb = b"!<arch>\ndebian-binary".to_vec();
    deb.resize(3_000_000, 0);
    fs::write(demo.path("Downloads/app.deb"), deb).unwrap();
    demo.plain("scan --all").has(&["9 MB    2 items"]);
    demo.engine.now = || {
        let time = SystemTime::UNIX_EPOCH.elapsed().unwrap();
        time.as_secs() as i64 + 31 * 24 * 60 * 60
    };
    demo.plain("scan --all").has(&[
        "9 MB    3 items",
        "3 MB  Old installer       ~/Downloads/app.deb",
        "2 MB  Downloads           ~/Downloads\n",
    ]);
    demo.plain("explain app.deb").has(&[
        "●  Needs a look",
        "Only you know whether you still need it.",
        "purgd clean --review old",
    ]);
    demo.plain("clean --yes");
    demo.refuses("clean --yes old", &["Needs a look first"]);
    assert!(demo.path("Downloads/app.deb").exists());
}

#[test]
fn a_possible_copy_is_only_called_exact_once_it_was_compared() {
    let demo = Demo::new();
    let mut text = vec![1; 3_000_000];
    fs::create_dir_all(demo.path("Videos")).unwrap();
    fs::write(demo.path("Videos/holiday.mp4"), &text).unwrap();
    fs::write(demo.path("Downloads/film.mp4"), &text).unwrap();
    let scan = demo.plain("scan --all");
    scan.has(&["3 MB  Possible copy       ~/Downloads/film.mp4"]);
    assert!(!scan.text.contains("Exact") && !scan.text.contains("same"));
    let explain = demo.show("explain film.mp4", Some(100), &[Key::Escape]);
    explain.has(&[
        "Exact copy",
        "~/Videos/holiday.mp4, every byte compared",
        "The other one stays.",
        "Only you know whether you need both.",
    ]);
    let (json, _) = demo.json("explain film.mp4");
    let other = demo.path("Videos/holiday.mp4").display().to_string();
    assert_eq!(
        (&json["exact_copy_of"], &json["may_be_copy_of"]),
        (&json!(other), &json!(other))
    );

    demo.plain("clean --yes");
    demo.refuses("clean --yes film.mp4", &["Needs a look first"]);
    let plan = demo.show("clean --review film.mp4", Some(100), &[Key::Escape]);
    plan.has(&["Exact copy"]);

    // Between the parts that a scan reads.
    text[700_000] = 2;
    fs::write(demo.path("Videos/holiday.mp4"), &text).unwrap();
    demo.plain("scan --all").has(&["Possible copy"]);
    demo.refuses("explain film.mp4", &["It isn't the same as "]);
    let review = "clean --review film.mp4";
    demo.refuses(review, &["It isn't the same as "]);
    assert!(demo.path("Downloads/film.mp4").exists());
    fs::copy(
        demo.path("Downloads/film.mp4"),
        demo.path("Videos/holiday.mp4"),
    )
    .unwrap();
    demo.show(review, Some(100), &[YES])
        .has(&["Moved 3 MB, 1 item, to the Trash"]);
    assert!(!demo.path("Downloads/film.mp4").exists());
    demo.plain("trash").has(&["Exact copy"]);

    // It has the same size, but can't be read.
    fs::write(demo.path("Downloads/film.mp4"), &text).unwrap();
    let locked = Permissions::from_mode(0o000);
    fs::set_permissions(demo.path("Videos/holiday.mp4"), locked).unwrap();
    demo.plain("scan")
        .has(&["Couldn't check 1 download for copies. To list them: --json"]);
    let (json, _) = demo.json("scan");
    assert_eq!(json["not_compared"].as_array().unwrap().len(), 1);
}

#[test]
fn an_installer_says_why_it_does_not_wait() {
    let program = Path::new("/usr/bin/dpkg-deb");
    if !program.exists() {
        eprintln!("skipped: no dpkg-deb");
        return;
    }
    let demo = Demo::new();
    let root = demo.fixture.root();
    let build = root.join("build");
    for folder in [
        &build.join("DEBIAN"),
        &root.join("usr/bin"),
        &root.join("var/lib/dpkg"),
    ] {
        fs::create_dir_all(folder).unwrap();
    }
    symlink(program, root.join("usr/bin/dpkg-deb")).unwrap();
    let fields = "Package: app\nArchitecture: all\nMaintainer: x\nDescription: x\n";
    fs::write(
        build.join("DEBIAN/control"),
        format!("{fields}Version: 0.18.0\n"),
    )
    .unwrap();
    let status = format!("{fields}Status: install ok installed\nVersion: 0.19.0\n");
    fs::write(root.join("var/lib/dpkg/status"), status).unwrap();
    let mut command = Command::new(program);
    command.args(["--root-owner-group", "--build"]).arg(build);
    command
        .arg(demo.path("Downloads/app.deb"))
        .stdout(Stdio::null());
    assert!(command.status().unwrap().success());
    let explain = demo.plain("explain app.deb");
    explain.has(&["Old installer", "Why ask        0.19.0 is installed.\n"]);
    demo.refuses("clean --yes app.deb", &["Needs a look first"]);
    demo.show("clean --review app.deb", Some(100), &[YES])
        .has(&["1 item, to the Trash"]);
    assert!(!demo.path("Downloads/app.deb").exists());
}

#[test]
fn the_system_list_promises_a_command_only_if_there_is_one() {
    let now = SystemTime::now();
    let mut demo = Demo::new();
    demo.fixture = demo.fixture.file("data/pkgs/a", 3_000_000, now);
    let root = demo.fixture.root();
    let pkgs = root.join("data/pkgs");
    let home = Home::with_variables(root.join("me"), |name| {
        (name == "CONDA_PKGS_DIRS").then(|| pkgs.clone().into())
    });
    // The system drive of this demo, as `data` is not in the home.
    let mut mounts = parse_mounts(b"1 0 8:1 / /x rw - ext4 /dev/x rw\n").unwrap();
    mounts[0].mount_point.clone_from(&root);
    mounts[0].kind = MountKind::Root;
    demo.engine = Engine::new(home, mounts).unwrap();
    demo.engine.root = root;
    let about = "purgd can't clean these itself.";
    let shown = demo.plain("scan --all");
    shown.has(&["Moved conda packages", &format!("{about}\n")]);

    let layer = "me/.local/share/containers/storage/overlay/a/diff/a";
    demo.fixture = demo.fixture.file(layer, 3_000_000, now);
    let some = format!("{about} Some have a command to run.");
    demo.plain("scan --all")
        .has(&["podman system prune", &some]);
}

#[test]
fn what_needs_its_own_command_is_never_moved() {
    let mut demo = Demo::new();
    let now = SystemTime::now();
    let runtime = "me/.local/share/flatpak/runtime/org.gnome.Platform/x86_64/47";
    let layer = "me/.local/share/containers/storage/overlay/a/diff/app";
    demo.fixture = demo
        .fixture
        .file("var/lib/snapd/snaps/firefox_12.snap", 2_000_000, now)
        .symlink("snap/firefox/current", "15")
        .file("me/.local/share/flatpak/repo/config", 0, now)
        .file(&format!("{runtime}/c1/lib"), 3_000_000, now)
        .symlink(&format!("{runtime}/active"), "c1")
        .file(&format!("{layer}/package.json"), 10, now)
        .file(&format!("{layer}/node_modules/a"), 3_000_000, now)
        .dir("var/lib/dpkg")
        .dir("proc/sys/kernel");
    let root = demo.fixture.root();
    fs::write(root.join(runtime).join("c1/metadata"), "[Runtime]\n").unwrap();
    let mut status = String::new();
    for version in [1, 2, 3].map(|i| format!("7.0.0-{i}-generic")) {
        demo.fixture = demo
            .fixture
            .file(&format!("boot/vmlinuz-{version}"), 2_000_000, now)
            .file(&format!("usr/lib/modules/{version}/modules.dep"), 1, now);
        status += &format!("Package: linux-image-{version}\nStatus: install ok installed\n\n");
    }
    fs::write(root.join("var/lib/dpkg/status"), status).unwrap();
    fs::write(root.join("proc/sys/kernel/osrelease"), "7.0.0-3-generic").unwrap();

    let scan = demo.plain("scan --all").text;
    // None of it is in the sums of what purgd can clean, nor is anything inside.
    for sum in ["7 MB    4 items", "6 MB    2 items"] {
        assert!(scan.contains(sum), "{scan}");
    }
    assert!(scan.contains("Run the command shown."), "{scan}");
    let place = |text: &str| {
        let line = scan.lines().find(|line| line.contains(text));
        line.unwrap_or_else(|| panic!("no {text} in {scan}"))
            .find(text)
    };
    for (item, about, command, file) in [
        (
            "older-firefox-snap",
            "An older version of Firefox.",
            "sudo snap remove firefox --revision 12",
            "var/lib/snapd/snaps/firefox_12.snap",
        ),
        (
            "unused-flatpak-runtimes",
            "No app you have uses these: org.gnome.Platform",
            "flatpak uninstall --unused --user",
            &format!("{runtime}/c1/lib"),
        ),
        (
            "old-kernel",
            "Your computer runs 7.0.0-3-generic now.",
            "sudo apt-get purge 'linux-*-7.0.0-1-generic'",
            "boot/vmlinuz-7.0.0-1-generic",
        ),
        (
            "podman-storage",
            "also from Distrobox and Toolbox",
            "podman system prune",
            &format!("{layer}/node_modules/a"),
        ),
    ] {
        // All lists on a screen have the same columns.
        assert_eq!(place(command), place("~/.npm/_cacache"), "{scan}");
        let run = format!("\nWant it gone? Run it yourself.  {command}\n");
        demo.plain(&format!("explain {item}"))
            .has(&["●  System", about, &run]);
        for words in ["clean --yes", "clean --review"] {
            let refusal = ["Run this yourself", command];
            demo.refuses(&format!("{words} {item}"), &refusal);
        }
        assert!(root.join(file).exists(), "{item}");
    }
    assert!(demo.plain("clean --yes").is_done);
    assert!(root.join(layer).join("node_modules/a").exists());
}

#[test]
fn every_screen_is_spaced_the_same_and_has_a_hint_only_where_it_helps() {
    let folder = "a-folder-with-a-name-that-is-much-too-long-for-the-column";
    let rules = format!("[[entry]]\npath = '~/{folder}'\nverdict = 'safe'\nname = 'Long'\n");
    let demo = Demo::with_rules(&rules);
    fs::create_dir_all(demo.path(folder)).unwrap();
    fs::write(demo.path(folder).join("a"), vec![1; 5_000_000]).unwrap();
    // Narrow windows have the path below the name, and only pipes have it whole.
    let short = shorten(&format!("~/{folder}"), 47);
    for (columns, path) in [(None, folder), (Some(90), &*short), (Some(80), "")] {
        let text = demo.show("scan", columns, &[]).text;
        let line = text.lines().find(|line| line.contains("MB  Long"));
        let line = line.unwrap().trim_end();
        assert!(line.ends_with(path), "{text}");
        assert_eq!(line.ends_with("Long"), path.is_empty(), "{text}");
    }
    let keys = &[Key::Escape];
    demo.show("clean", Some(90), keys).has(&[&*short]);
    let screens = [
        ("scan", "purgd clean"),
        ("scan --all", "purgd clean"),
        ("explain pip", "purgd clean pip"),
        ("explain old-app", "purgd clean --review old-app"),
        ("explain documents", ""),
        ("explain downloads", "purgd rules"),
        ("history", ""),
        ("rules", ""),
        ("explain nothing-like-it", "purgd scan --all"),
        ("clean downloads", ""),
        ("clean --yes", "purgd explain <item>"),
        ("clean", "purgd explain <item>"),
        ("scan", "purgd explain <item>"),
        ("trash", "purgd trash delete"),
        ("history", ""),
    ];
    for (words, command) in screens {
        for columns in [100, 80, 50] {
            let text = demo.show(words, Some(columns), &[]).text;
            // Without the moving signs before it.
            let text = text.replace('\r', "");
            let text = text.rsplit('⠋').next().unwrap();
            assert!(
                !text.contains("\n\n\n") && !text.ends_with("\n\n"),
                "{text}"
            );
            let last = text.lines().last().unwrap();
            let mut command = command;
            if words == "clean --yes" && text.contains("✓  Moved ") {
                assert!(last.ends_with(" to the Trash"), "{text}");
                command = "";
            }
            let bars = text.lines().filter(|line| line.starts_with('┃')).count();
            match command {
                "" => assert_eq!(bars, 0, "{words}: {text}"),
                _ => {
                    assert_eq!(text.matches("\n\n┃").count(), 1, "{words}: {text}");
                    assert!(last.starts_with('┃') && last.ends_with(command), "{text}");
                    // Below only if there is no room beside.
                    let label = text.lines().rev().nth(1).unwrap();
                    let is_narrow = width_of(label) + 2 + width_of(command) >= columns;
                    assert!(bars == 1 || bars == 2 && is_narrow, "{words}: {text}");
                }
            }
            let widest = text.lines().map(width_of).max();
            assert!(widest <= Some(columns), "{words} at {columns}: {text}");
            // The column leaves a gap, also after what was too long for it.
            assert!(
                !text.contains("columna-") && !text.contains("column~"),
                "{text}"
            );
        }
    }
    let trash = demo.show("trash", Some(100), &[]).text;
    assert!(trash.contains("column   Long"), "{trash}");
}

/// Made-up numbers for a disk with these files. Programs outside the test can have deleted files
/// on the real one, so the numbers are far above those.
fn with_disk(demo: Demo, fs_type: &str, space: fn(&Path) -> Option<Space>) -> Demo {
    let root = demo.fixture.root();
    let line = format!("1 0 8:1 / {} rw - {fs_type} /dev/a rw\n", root.display());
    let mounts = parse_mounts(line.as_bytes()).unwrap();
    let mut engine = Engine::new(Home::new(root.join("me")), mounts).unwrap();
    (engine.root, engine.space) = (root, space);
    Demo { engine, ..demo }
}

#[test]
fn hidden_space_is_shown_only_if_it_is_much() {
    const GB: u64 = 1_000_000_000;
    fn numbers(used: u64, reserved: u64, available: u64) -> Option<Space> {
        Some(Space {
            used,
            reserved,
            available,
        })
    }
    let demo = with_disk(Demo::new(), "ext4", |_| None);
    assert!(!demo.plain("scan").text.contains("Hidden space"));
    demo.plain("explain hidden")
        .has(&["purgd can't tell on this filesystem."]);

    let mut demo = with_disk(demo, "ext4", |_| numbers(40_000 * GB, 2 * GB, 90_000 * GB));
    let locked = demo.path("locked");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o0)).unwrap();
    let scan = demo.plain("scan");
    scan.has(&[
        "\nHidden space  In no file that purgd can see.\n",
        "40.0 TB  Not visible to purgd ",
        "1 folder needs root\n",
        "To see more: purgd explain hidden\n",
    ]);
    assert!(!scan.text.contains("Kept free") && !scan.text.contains("Snapshots"));
    let du = format!("It only reads.  sudo du -xsh {}\n", locked.display());
    demo.plain("explain hidden").has(&[
        "Used           40.0 TB\n",
        "Not visible    40.0 TB\n",
        "1 folder needs root: ",
        "2.0 GB, for root and the system. It counts as free, but only they can use it.\n",
        &du,
    ]);
    let (hidden, _) = demo.json("explain hidden");
    assert_eq!(hidden["disks"][0]["kept_free_bytes"], 2 * GB);
    let bytes = |name: &str| hidden["disks"][0][name].as_u64().unwrap();
    let sum = bytes("scanned_bytes") + bytes("deleted_bytes") + bytes("not_visible_bytes");
    assert_eq!(sum, 40_000 * GB);
    assert!(demo.json("scan").0["hidden"]["disks"].is_array());
    for words in ["scan", "explain hidden", "explain hidden -v"] {
        for columns in [100, 80, 50, 30, 5] {
            let text = demo.show(words, Some(columns), &[]).text;
            let text = text.rsplit('⠋').next().unwrap();
            let widest = text.lines().map(width_of).max();
            assert!(columns < 50 || widest <= Some(columns), "{columns}: {text}");
            assert_eq!(text.matches("\n\n┃").count(), 1, "{text}");
        }
    }

    // Little is free, but nothing is hidden.
    fs::remove_dir(&locked).unwrap();
    demo.plain("explain hidden")
        .has(&["\n\nThat is all purgd can see.\n"]);
    demo.engine.space = |_| numbers(0, 2 * GB, GB / 100);
    let shown = demo.plain("scan");
    shown.has(&["2.0 GB  Kept free ", "only for root\n"]);
    assert!(!shown.text.contains("Not visible"), "{}", shown.text);
    demo.plain("explain hidden")
        .has(&["\n\nEverything adds up.\n"]);

    // A folder with this name is still found by its path.
    fs::create_dir(demo.path("hidden")).unwrap();
    demo.refuses("explain ~/hidden", &["purgd knows nothing about"]);
}

#[test]
fn tiny_windows_are_no_problem() {
    let demo = Demo::new();
    for columns in 0..6 {
        for words in ["scan", "explain npm", "history", "rules"] {
            assert!(demo.show(words, Some(columns), &[]).is_done, "{words}");
        }
        demo.show("clean", Some(columns), &[Key::Escape]);
    }
    demo.plain("clean pip --yes");
    for columns in 0..6 {
        demo.show("trash", Some(columns), &[Key::Escape]);
    }
}

#[test]
fn a_plan_that_is_too_long_scrolls_in_the_same_columns() {
    let demo = Demo::with_rules(&rules_for_filled(" with a longer name"));
    demo.fill(|i| 6_000_000 - i * 100_000);
    // Paths that stay are where the names are.
    for (columns, places) in [(100, vec![18, 47]), (80, vec![18])] {
        for downs in [0, 12, 23] {
            let keys = [&vec![Key::Down; downs][..], &[Key::Escape]].concat();
            let shown = demo.show("clean", Some(columns), &keys).text;
            let shown = shown.replace('\r', "");
            // The last picture with a question.
            let (before, _) = shown.rsplit_once("?  Move").unwrap();
            let picture = &before[before.rfind("Plan").unwrap()..];
            assert!(picture.lines().count() + 3 <= 24, "{picture}");
            assert!(picture.contains(" of 24, ↑↓ for more"), "{picture}");
            assert!(picture.contains("› [✓]"), "{picture}");
            let at = |line: &str| line.chars().position(|c| c == '~');
            let columns: BTreeSet<_> = picture.lines().filter_map(at).collect();
            assert_eq!(columns.into_iter().collect::<Vec<_>>(), places, "{picture}");
        }
    }
}

#[test]
fn history_never_says_not_moved_when_it_is_not_known() {
    let demo = Demo::new();
    demo.plain("clean pip --yes");
    let mut history = demo.engine.history().unwrap();
    let mut run = history.runs.remove(0);
    run.error = Some(Failure::new("the log doesn't say how it ended", ""));
    let screen = Screen::new(Box::new(Output::default()), 100, false);
    for (is_known, what) in [(false, "!  Not known"), (true, "!  Not moved")] {
        run.is_known = is_known;
        let lines = crate::history::row(&run, &history, &screen);
        let text: String = lines.iter().flatten().map(|span| &*span.1).collect();
        assert!(text.contains(what), "{text}");
        assert!(text.ends_with("pip cache, the log doesn't say how it ended"));
    }
    // What to do next only helped at the time.
    run.error = Some(Failure::new(
        "In use by a, b.",
        "Close them, then run again.",
    ));
    let lines = crate::history::row(&run, &history, &screen);
    assert!(
        lines[0]
            .last()
            .unwrap()
            .1
            .ends_with("pip cache, in use by a, b")
    );
}

#[test]
fn a_path_with_a_full_stop_comes_out_whole() {
    let fixture = Fixture::new().file("a. b/me/.local", 1, SystemTime::now());
    let engine = Demo::engine_in(fixture.root().join("a. b"));
    let demo = Demo { fixture, engine };
    let (json, is_done) = demo.json("history");
    let path = demo.engine.home.path.join(".local/share/purgd/purgd.db");
    let expected = format!(
        "Can't create {}: Not a directory (os error 20).",
        path.display()
    );
    assert!(!is_done);
    assert_eq!(json["error"], expected);
    assert_eq!(json["next"], "Check that you may write there.");
}

#[test]
fn at_most_three_reasons_are_listed() {
    let rule = |i| format!("[[entry]]\npath = '~/f{i}'\nverdict = 'keep'\nname = 'Item {i}'\n");
    let demo = Demo::with_rules(&(1..=5).map(rule).collect::<String>());
    for i in 1..=5 {
        fs::create_dir(demo.path(&format!("f{i}"))).unwrap();
    }
    let shown = demo.plain("clean f1 f2 f3 f4 f5 --yes");
    assert_eq!(
        shown.text.matches("Not moved:").count(),
        3,
        "{}",
        shown.text
    );
    shown.has(&["2 more were not moved."]);

    demo.plain("clean --yes");
    for path in [
        ".npm/_cacache",
        ".cache/pip",
        ".cache/yarn",
        ".cache/thumbnails",
    ] {
        fs::create_dir_all(demo.path(path)).unwrap();
    }
    let shown = demo.plain("trash restore npm pip yarn thumbnails");
    assert_eq!(shown.text.matches("✕  ~/").count(), 3, "{}", shown.text);
    shown.has(&["1 more stay in the Trash."]);
}

#[test]
fn buttons_are_never_shortened() {
    let demo = Demo::new();
    for columns in [100, 80, 50, 30] {
        let shown = demo.show("clean", Some(columns), &[Key::Right, Key::Escape]);
        shown.has(&["[ Move to Trash ]", "[ Cancel ]"]);
        let shown = demo.show("explain old-app", Some(columns), &[Key::Escape]);
        shown.has(&["[ Yes, I've looked ]", "  Keep it  "]);
    }
}

#[test]
fn nothing_ticked_says_so_and_enter_does_nothing() {
    let demo = Demo::new();
    let one = "clean pip";
    let shown = demo.show(one, Some(100), &[SPACE, YES, Key::Char('n')]);
    shown.has(&["Tick something first.", "Nothing was moved."]);
    assert!(demo.path(".cache/pip/a").exists());
}

#[test]
fn the_title_of_the_plan_is_true_for_every_mix() {
    let demo = Demo::new();
    let clean = |keys: &[Key]| demo.show("clean", Some(100), &[keys, &[Key::Escape]].concat());
    clean(&[SPACE]).has(&["Safe items, 4 of 4 ticked.", "Safe items, 3 of 4 ticked."]);
    let none = [SPACE, Key::Down].repeat(4);
    clean(&none).has(&["Safe items, 0 of 4 ticked."]);
    demo.show("explain old-app", Some(100), &[YES]);
    clean(&[]).has(&["Safe items and 1 you looked at, 4 of 5 ticked."]);
    demo.plain("clean --yes");
    clean(&[SPACE]).has(&["1 item you looked at, 0 of 1 ticked.", ", 1 of 1 ticked."]);
}

#[test]
fn every_result_and_error_starts_at_the_very_left() {
    let demo = Demo::new();
    let check = |demo: &Demo, words: &str, keys: &[Key], first: &str| {
        for columns in [100, 50] {
            let text = demo.show(words, Some(columns), keys).text;
            let text = format!("\n{}", text.replace('\r', ""));
            let signs = ["✓  ", "✕  ", "!  ", "?  "];
            for line in text.lines() {
                let inside = line.trim_start();
                let indent = width_of(line) - width_of(inside);
                // Signs in a table are further in.
                let is_table = indent >= 4 || !signs.iter().any(|sign| inside.starts_with(sign));
                assert!(is_table || indent == 0, "{words}: {text}");
            }
            assert!(text.contains(&format!("\n{first}")), "{words}: {text}");
        }
    };
    check(&demo, "scan", &[], "✓  Scanned ");
    check(&demo, "clean", &[Key::Escape], "?  Move ");
    check(&demo, "explain old-app", &[Key::Escape], "?  Add ");
    check(
        &demo,
        "explain nothing-like-it",
        &[],
        "✕  purgd knows nothing",
    );
    check(&demo, "clean downloads", &[], "!  Not moved");
    check(&demo, "rules check", &[], "✓  No mistakes");
    demo.engine.stop.store(true, Ordering::Relaxed);
    check(&demo, "scan", &[], "✕  Stopped. Nothing was changed.\n");
    demo.engine.stop.store(false, Ordering::Relaxed);
    let moved = demo.show("clean --yes", Some(100), &[]).text;
    assert!(moved.contains("\n✓  Moved "), "{moved}");
    check(&demo, "trash delete", &[Key::Escape], "?  Delete ");
    let broken = Demo::with_rules("broken");
    for words in ["rules", "rules check", "clean"] {
        check(&broken, words, &[], "✕  ");
    }
}

#[test]
fn text_that_wraps_lines_up_with_its_first_line() {
    let mut screen = Screen::new(Box::new(Output::default()), 50, true);
    // Below the rest if there is too little room beside it, without an empty line.
    let below = screen.fold(vec![plain(" ".repeat(16)), plain("some more words")], 30);
    assert_eq!(below.len(), 1);
    let text = "  some words that are too long for a window of this width";
    for (is_fancy, start) in [(true, 12), (false, 10)] {
        screen.is_fancy = is_fancy;
        let lines = screen.fold(vec![label("A label "), plain(text)], 50);
        assert_eq!(lines.len(), 2);
        // The label has two more cells around it, but only with colours.
        assert_eq!(lines[1][0].1.len(), start);
    }
}

#[test]
fn the_chart_of_the_history_fits_the_window() {
    let demo = Demo::new();
    let mut history = demo.engine.history().unwrap();
    let mut chart = |bytes: [u64; 6], columns: usize| {
        let months = ["07", "08", "09", "10", "11", "12"].iter().zip(bytes);
        history.months = months
            .map(|(month, bytes)| (format!("2026-{month}"), bytes))
            .collect();
        let screen = Screen::new(Box::new(Output::default()), columns, true);
        let lines = crate::history::chart(&history, &screen).into_iter();
        let lines = lines.map(|line| line.iter().map(|span| &*span.1).collect::<String>());
        lines
            .map(|line| line.trim_end().to_owned())
            .collect::<Vec<_>>()
    };
    let some = [
        0,
        2_100_000_000,
        1_400_000_000,
        3_700_000_000,
        1_000,
        880_000_000,
    ];
    let wide = [
        "                          ███████",
        "          ▆▆▆▆▆▆▆ ▂▂▂▂▂▂▂ ███████",
        "  ▁▁▁▁▁▁▁ ███████ ███████ ███████ ▁▁▁▁▁▁▁ ▆▆▆▆▆▆▆   per month, Jul to now",
    ];
    assert_eq!(chart(some, 100), wide);
    assert_eq!(chart(some, 80), wide);
    assert_eq!(
        chart(some, 60)[2],
        "  ▁▁▁▁ ████ ████ ████ ▁▁▁▁ ▆▆▆▆   per month, Jul to now"
    );
    let narrow = "  ▁▁▁ ███ ███ ███ ▁▁▁ ▆▆▆   Jul to now";
    assert_eq!(chart(some, 50)[2], narrow);
    assert!(chart(some, 20)[2].contains("  ███ ▁▁▁ ▆▆▆   Oct to now"));
    for columns in 10..100 {
        for line in chart(some, columns) {
            let bars = line.trim_end_matches(|c: char| c.is_ascii());
            assert!(width_of(bars) <= columns - 4, "{columns}: {line}");
        }
    }
    let none = ["  ▁▁▁▁▁▁▁ ▁▁▁▁▁▁▁ ▁▁▁▁▁▁▁ ▁▁▁▁▁▁▁ ▁▁▁▁▁▁▁ ▁▁▁▁▁▁▁   per month, Jul to now"];
    assert_eq!(chart([0; 6], 80), none);
}

#[test]
fn long_names_are_shortened_in_what_stays() {
    let long = "a name of a rule ".repeat(8);
    let long = long.trim_end();
    let folder = "folder-".repeat(9);
    let entry = |path: &str, name: &str| {
        format!("[[entry]]\npath = '~/{path}'\nverdict = 'safe'\nname = '{name}'\n")
    };
    let rules = [
        entry("x", long),
        entry(&format!("{folder}/a"), "Twice"),
        entry(&format!("{folder}/b"), "Twice"),
    ];
    let demo = Demo::with_rules(&rules.concat());
    let paths = ["x".to_owned(), format!("{folder}/a"), format!("{folder}/b")];
    for path in &paths {
        fs::create_dir_all(demo.path(path)).unwrap();
        fs::write(demo.path(path).join("a"), vec![1; 2_000_000]).unwrap();
    }
    let words = paths.each_ref().map(|path| format!("~/{path}")).join(" ");
    let (clean, restore) = (format!("clean {words}"), format!("trash restore {words}"));
    demo.show(&clean, Some(60), &[YES]).has(&["✓  Moved "]);
    let shown = demo.show(&restore, Some(60), &[]).text;
    let (_, names) = shown.split_once(", 3 items\n").unwrap();
    let all = names.split_whitespace().collect::<Vec<_>>().join(" ");
    let all: Vec<_> = all
        .split([','])
        .flat_map(|part| part.split(" and "))
        .collect();
    assert_eq!(all.len(), 3, "{shown}");
    for name in all {
        assert!(name.contains('…') && width_of(name.trim()) <= 40, "{shown}");
    }
    // The same name twice says nothing, so these have their paths.
    assert!(!names.contains("Twice"), "{shown}");
    // Whole for a script.
    assert!(demo.plain(&format!("{clean} --yes")).is_done);
    demo.plain(&restore).has(&[long, &folder]);
}
