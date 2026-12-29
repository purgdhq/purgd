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
use purgd_core::platform::{Home, Space, parse_mounts};
use purgd_fixtures::Fixture;
use serde_json::{Value, json};

use crate::keys::Key;
use crate::screen::picture::SPINNER;
use crate::screen::{Screen, label, plain};
use crate::text::{names, shorten, size, width_of};
use crate::{Cli, explain, fail, obey};

const YES: Key = Key::Enter;
const SPACE: Key = Key::Char(' ');
const CLEAN: Key = Key::Char('c');
const LEAVE: Key = Key::Char('q');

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

    /// With keys, somebody is there to press them.
    fn show(&self, words: &str, columns: Option<usize>, keys: &[Key]) -> Shown {
        self.run(words, columns, keys, !keys.is_empty())
    }

    /// Somebody sees it, but has nothing to press.
    fn seen(&self, words: &str) -> Shown {
        self.run(words, Some(100), &[], true)
    }

    fn run(&self, words: &str, columns: Option<usize>, keys: &[Key], can_ask: bool) -> Shown {
        let output = Output::default();
        let is_fancy = columns.is_some();
        let mut screen = Screen::new(Box::new(output.clone()), columns.unwrap_or(80), is_fancy);
        screen.can_ask = can_ask;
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
fn each_command_shows_its_items() {
    let demo = Demo::new();
    assert_eq!(demo.plain("scan -q").text.lines().count(), 2);
    // Not empty: how much an empty folder takes depends on the filesystem.
    fs::create_dir(demo.path(".cache/uv")).unwrap();
    fs::write(demo.path(".cache/uv/a"), vec![1; 700_000]).unwrap();
    for (words, texts) in [
        (
            "scan",
            &[
                "    5 items",
                "     1 item\n",
                "3 MB  npm cache ",
                "[!]    4 MB  Rust build output ",
                "~/dev/old-app/target\n",
                "You can free 7 MB with purgd clean\n",
            ][..],
        ),
        (
            "explain old-app",
            &["~/dev/old-app/target", "4 MB with purgd clean old-app\n"],
        ),
        ("explain old-app -v", &["    4 MB  a "]),
        ("explain uv", &["●  Safe", "purgd clean uv\n"]),
        ("clean pip --yes", &["Moved 2 MB, 1 item to"]),
        ("trash", &["1 item, 2 MB.", "~/.cache/pip "]),
        ("history", &["Moved to Trash          2 MB  pip cache\n"]),
    ] {
        assert!(demo.plain(words).has(texts).is_done, "{words}");
    }
    // Also with --quiet. JSON has it in one text.
    let next = "purgd scan";
    demo.refuses("explain nothing-like-it -q", &[next]);
    let (error, _) = demo.json("explain nothing-like-it");
    assert!(error["next"].as_str().unwrap().ends_with(next), "{error}");
    assert_eq!(error.as_object().unwrap().len(), 2);
    demo.refuses("trash delete", &[]);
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
    assert!(refused["next"].is_string(), "{refused}");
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
    assert!(refused["error"].is_string(), "{refused}");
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
    shown.has(&["[✓]    3 MB  npm cache", "[!]    4 MB  Rust build output"]);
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
    let scan = demo.plain("scan");
    assert_eq!(
        scan.text.matches("conda packages").count(),
        1,
        "{}",
        scan.text
    );
    demo.plain("explain moved-conda").has(&["Needs a look"]);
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
    demo.seen("explain old-app");
    demo.refuses("clean old-app -y", &["Not moved", "purgd explain old-app"]);
    let all = demo.plain("clean --yes");
    assert!(all.has(&["✓  Moved 7 MB, 4 items to the Trash\n"]).is_done);
    assert!(demo.path("dev/old-app/target/a").exists() && demo.path("Downloads/a.iso").exists());
    assert!(!demo.path(".npm/_cacache").exists());
    let shown = demo.plain("clean --yes");
    assert!(shown.has(&["You can free 4 MB with purgd clean\n"]).is_done);
    assert!(!shown.text.contains('✓'), "{}", shown.text);
    assert_eq!(demo.plain("clean --yes -q").text.lines().count(), 1);
    demo.plain("scan")
        .has(&["You can free 4 MB with purgd clean\n"]);
    fs::remove_dir_all(demo.path("dev")).unwrap();
    fs::remove_dir_all(demo.path("Downloads")).unwrap();
    assert!(demo.plain("clean --yes").text.starts_with("✓  "));
    assert_eq!(demo.plain("clean --yes -q").text, "");
}

#[test]
fn what_is_in_use_stays() {
    let demo = Demo::new();
    // purgd's own files are never in the way, so another program opens it.
    let file = File::open(demo.path(".cache/pip/a")).unwrap();
    demo.plain("explain pip").has(&["purgd clean pip\n"]);
    let mut other = Command::new("sleep").arg("60").stdin(file).spawn().unwrap();
    demo.refuses("clean pip --yes", &["sleep is using it"]);
    let note = "   pip cache stays, because it is in use.\n";
    demo.plain("scan").has(&["    3 items", note]);
    demo.show("clean", Some(100), &[LEAVE]).has(&[note]);
    demo.plain("explain")
        .has(&["In use  Close the program", "2 MB  pip cache   sleep\n"]);
    demo.plain("explain pip").has(&["!  In use by sleep"]);
    assert!(demo.plain("clean --yes").is_done);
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
        "✓  Moved 3 MB, 1 item to the Trash",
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
    // Both have the same path.
    let shown = demo.show("trash delete", Some(100), &[Key::Escape]);
    shown.has(&["~/.cache/pip  pip-cache\n", "~/.cache/pip  pip-cache-2\n"]);
    assert!(demo.plain("trash restore pip-cache").is_done);
    assert!(path.join("new").exists() && !path.join("a").exists());
    fs::remove_dir_all(&path).unwrap();
    // The older one is the only one now.
    assert!(demo.plain("trash restore pip-cache").is_done);
    assert!(path.join("a").exists());
}

#[test]
fn a_whole_clean() {
    let demo = Demo::new();
    let cancel = [Key::Right, YES, LEAVE];
    for keys in [&[LEAVE][..], &[Key::Escape; 2], &cancel, &[Key::Interrupt]] {
        demo.show("clean", Some(100), keys)
            .has(&["Nothing was moved."]);
        assert!(demo.path(".npm/_cacache/a").exists());
    }
    // Without npm. What needs a look is last, and not ticked.
    let shown = demo.show("clean", Some(100), &[Key::Escape, SPACE, CLEAN, YES]);
    shown.has(&[
        " › [ ]",
        "[!]    4 MB  Rust build output",
        "Move 3 items, 4 MB to",
        "✓  Moved 4 MB, 3 items to the Trash",
    ]);
    assert!(demo.path(".npm/_cacache/a").exists() && demo.path("dev/old-app/target/a").exists());
    assert!(!demo.path(".cache/pip").exists() && !demo.path(".cache/yarn").exists());
    // Also right after a scan, and also if it is named: it starts unticked.
    demo.show("clean old-app", Some(100), &[SPACE, CLEAN, YES])
        .has(&["Tick what can go, then c", "Move 1 item, 4 MB to"]);
    assert!(!demo.path("dev/old-app/target").exists());
    demo.show("scan", Some(100), &[CLEAN, LEAVE]).has(&[
        "Move 1 item, 3 MB to",
        "You can free 3 MB with purgd clean\n",
    ]);

    let one = [SPACE, Key::Char('r'), Key::Escape];
    demo.show("trash", Some(100), &one)
        .has(&["[✓]", "Restore 1", "✓  Restored "]);
    // The keys are named there already.
    let list = demo.show("trash", Some(100), &[Key::Escape]).text;
    assert!(
        list.contains("d deletes for good") && !list.contains('┃'),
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
    for unsaid in ["What it is", "If it goes"] {
        assert!(!explained.contains(unsaid), "{explained}");
    }

    let demo = Demo::with_rules("[[entry]]\npaht = '~/x'\n");
    demo.refuses("clean -q", &["purgd rules check\n"]);
    for words in ["rules", "rules check", "clean", "clean --yes"] {
        demo.refuses(words, &["rules.toml, line 2", "2  paht = '~/x'"]);
        let (json, is_done) = demo.json(words);
        assert!(!is_done && json["next"].is_string());
    }
    assert!(demo.path(".npm/_cacache/a").exists());
    demo.plain("scan").has(&["purgd rules check\n"]);
}

#[test]
fn text_on_the_screen() {
    let output = Output::default();
    let mut screen = Screen::new(Box::new(output.clone()), 80, false);
    // File names can't control the terminal.
    screen.print([plain("a\x1b[2Jb\nc\u{202e}d")]);
    assert_eq!(output.0.take(), b"a?[2Jb?c?d\n");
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
        assert!(bars[0].starts_with(&format!("{code}┃ \x1b[0m")), "{text}");
        assert!(bars[0].contains(" \x1b[1mpurgd "), "{text}");
        code
    };
    assert_eq!(codes(&demo, "scan"), "\x1b[1;31m");
    let demo = Demo::new();
    assert_eq!(codes(&demo, "scan"), "\x1b[1;32m");
    demo.plain("clean --yes");
    assert_eq!(codes(&demo, "scan"), "\x1b[1;33m");
    assert_eq!(codes(&demo, "trash"), "\x1b[1;31m");
}

#[test]
fn an_old_installer_needs_a_look() {
    let mut demo = Demo::new();
    let mut deb = b"!<arch>\ndebian-binary".to_vec();
    deb.resize(3_000_000, 0);
    fs::write(demo.path("Downloads/app.deb"), deb).unwrap();
    demo.plain("scan").has(&["4 MB     1 item"]);
    demo.engine.now = || {
        let time = SystemTime::UNIX_EPOCH.elapsed().unwrap();
        time.as_secs() as i64 + 31 * 24 * 60 * 60
    };
    demo.plain("scan").has(&[
        "7 MB    2 items",
        "[!]    3 MB  Old installer ",
        "~/Downloads/app.deb\n",
    ]);
    demo.plain("explain app.deb")
        .has(&["●  Needs a look", "with purgd clean ~/Downloads/app.deb\n"]);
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
    let scan = demo.plain("scan");
    scan.has(&["3 MB  Possible copy ", "~/Downloads/film.mp4\n"]);
    assert!(!scan.text.contains("Exact") && !scan.text.contains("same"));
    let explain = demo.plain("explain film.mp4");
    explain.has(&[
        "Exact copy",
        "~/Videos/holiday.mp4, every byte compared",
        "with purgd clean ~/Downloads/film.mp4\n",
    ]);
    let (json, _) = demo.json("explain film.mp4");
    let other = demo.path("Videos/holiday.mp4").display().to_string();
    assert_eq!(
        (&json["exact_copy_of"], &json["may_be_copy_of"]),
        (&json!(other), &json!(other))
    );

    demo.plain("clean --yes");
    demo.refuses("clean --yes film.mp4", &["Needs a look first"]);
    // A tick opens it, as nobody has seen it.
    let words = "clean film.mp4";
    demo.show(words, Some(100), &[SPACE, Key::Escape, LEAVE])
        .has(&["Possible copy", "Exact copy", "Space ticks it"]);

    // Between the parts that a scan reads.
    text[700_000] = 2;
    fs::write(demo.path("Videos/holiday.mp4"), &text).unwrap();
    demo.plain("scan").has(&["Possible copy"]);
    demo.refuses("explain film.mp4", &["It isn't the same as "]);
    let keys = [YES, SPACE, Key::Escape, LEAVE];
    let shown = demo.show(words, Some(100), &keys);
    shown.has(&["It isn't the same as ", "Nothing was moved."]);
    assert!(!shown.text.contains("Space ticks it"), "{}", shown.text);
    // It was opened before, but is compared once more before it moves.
    demo.show(words, Some(100), &[SPACE, CLEAN, YES])
        .has(&["It isn't the same as ", "Nothing was moved."]);
    assert!(demo.path("Downloads/film.mp4").exists());
    fs::copy(
        demo.path("Downloads/film.mp4"),
        demo.path("Videos/holiday.mp4"),
    )
    .unwrap();
    demo.show(words, Some(100), &[SPACE, CLEAN, YES])
        .has(&["Moved 3 MB, 1 item to the Trash"]);
    assert!(!demo.path("Downloads/film.mp4").exists());
    demo.plain("trash").has(&["Exact copy"]);

    // It has the same size, but can't be read.
    fs::write(demo.path("Downloads/film.mp4"), &text).unwrap();
    let locked = Permissions::from_mode(0o000);
    fs::set_permissions(demo.path("Videos/holiday.mp4"), locked).unwrap();
    demo.plain("scan").has(&["1 download "]);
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
    explain.has(&["Old installer", "0.19.0 is installed"]);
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

    let scan = demo.plain("scan").text;
    // None of it is in the sums of what purgd can clean, nor is anything inside.
    for sum in ["7 MB    4 items", "4 MB     1 item"] {
        assert!(scan.contains(sum), "{scan}");
    }
    for (item, command, file) in [
        (
            "older-firefox-snap",
            "sudo snap remove firefox --revision 12",
            "var/lib/snapd/snaps/firefox_12.snap",
        ),
        (
            "unused-flatpak-runtimes",
            "flatpak uninstall --unused --user",
            &format!("{runtime}/c1/lib"),
        ),
        (
            "old-kernel",
            "sudo apt-get purge 'linux-*-7.0.0-1-generic'",
            "boot/vmlinuz-7.0.0-1-generic",
        ),
        (
            "podman-storage",
            "podman system prune",
            &format!("{layer}/node_modules/a"),
        ),
    ] {
        assert!(scan.contains(&format!("  {command}\n")), "{scan}");
        demo.plain(&format!("explain {item}"))
            .has(&["●  System", &format!("  {command}\n")]);
        demo.refuses(&format!("clean --yes {item}"), &[command]);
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
    // Only pipes have the path whole.
    assert!(demo.plain("scan").text.contains(&format!("~/{folder}\n")));
    let screens = [
        ("scan", "purgd clean"),
        ("explain pip", "purgd clean pip"),
        ("explain old-app", "purgd clean old-app"),
        ("explain documents", ""),
        ("explain downloads", "purgd rules"),
        ("explain", ""),
        ("history", ""),
        ("rules", ""),
        ("explain nothing-like-it", "purgd scan"),
        ("clean downloads", ""),
        ("clean --yes", "purgd clean"),
        ("clean", "purgd clean"),
        ("scan", "purgd clean"),
        ("trash", "purgd trash delete"),
        ("history", ""),
    ];
    for (words, command) in screens {
        for columns in [100, 80, 50] {
            let text = demo.show(words, Some(columns), &[]).text;
            let text = text.replace('\r', "");
            let text = last_picture(&text);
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

/// Without the moving signs before it.
fn last_picture(text: &str) -> &str {
    let is_sign = |c: char| SPINNER.iter().any(|sign| sign.starts_with(c));
    text.rsplit(is_sign).next().unwrap()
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
    assert!(!demo.plain("explain").text.contains("Hidden"));
    let explained = demo.plain("explain hidden -v").text;
    assert!(!explained.contains("Not visible"), "{explained}");

    let mut demo = with_disk(demo, "ext4", |_| numbers(40_000 * GB, 2 * GB, 90_000 * GB));
    let locked = demo.path("locked");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o0)).unwrap();
    // As the numbers of the last scan are kept.
    demo.plain("scan");
    let stays = demo.plain("explain");
    stays.has(&[
        "40.0 TB  Only root can look ",
        "1 folder needs root\n",
        "purgd explain hidden\n",
    ]);
    assert!(!stays.text.contains("Kept free") && !stays.text.contains("Snapshots"));
    let du = format!("  sudo du -xsh {}\n", locked.display());
    let why = format!("1 folder only open for root, such as {}.", locked.display());
    demo.plain("explain hidden").has(&["40.0 TB\n", &why, &du]);
    demo.plain("explain hidden -v").has(&[
        "Used           40.0 TB\n",
        "Not visible    40.0 TB\n",
        "1 folder needs root: ",
        "2.0 GB, ",
        &du,
    ]);
    let (hidden, _) = demo.json("explain hidden");
    assert_eq!(hidden["disks"][0]["kept_free_bytes"], 2 * GB);
    let bytes = |name: &str| hidden["disks"][0][name].as_u64().unwrap();
    let sum = bytes("scanned_bytes") + bytes("deleted_bytes") + bytes("not_visible_bytes");
    assert_eq!(sum, 40_000 * GB);
    assert!(demo.json("scan").0["hidden"]["disks"].is_array());
    for words in ["explain", "explain hidden", "explain hidden -v"] {
        for columns in [100, 80, 50, 30, 5] {
            let text = demo.show(words, Some(columns), &[]).text;
            let text = last_picture(&text);
            let widest = text.lines().map(width_of).max();
            assert!(columns < 50 || widest <= Some(columns), "{columns}: {text}");
            assert_eq!(text.matches("\n\n┃").count(), 1, "{text}");
        }
    }

    // Little is free, but nothing is hidden.
    fs::remove_dir(&locked).unwrap();
    demo.engine.space = |_| numbers(0, 2 * GB, GB / 100);
    demo.plain("scan");
    let shown = demo.plain("explain");
    shown.has(&["2.0 GB  Kept free ", "only for root\n"]);
    assert!(!shown.text.contains("Only root"), "{}", shown.text);

    // A folder with this name is still found by its path.
    fs::create_dir(demo.path("hidden")).unwrap();
    demo.refuses("explain ~/hidden", &["~/hidden"]);
}

#[test]
fn tiny_windows_are_no_problem() {
    let demo = Demo::new();
    for columns in 0..6 {
        for words in ["scan", "explain npm", "history", "rules"] {
            assert!(demo.show(words, Some(columns), &[]).is_done, "{words}");
        }
        demo.show("clean", Some(columns), &[Key::Escape, YES, LEAVE]);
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
    for columns in [100, 80, 40] {
        let mut places = BTreeSet::new();
        for downs in [0, 12, 25] {
            let keys = [&vec![Key::Down; downs][..], &[LEAVE]].concat();
            let shown = demo.show("clean", Some(columns), &keys).text;
            // The last picture.
            let picture = &shown[shown.rfind("Plan").unwrap()..];
            assert!(picture.lines().count() < 24, "{picture}");
            assert!(picture.contains(" of 26, ↑↓ for more"), "{picture}");
            assert!(picture.contains("\n › "), "{picture}");
            let titles = picture.lines().find(|line| line.contains("Size"));
            places.insert(titles.unwrap().trim_end().to_owned());
            let rows = picture.matches(" kB  ").count() + picture.matches(" MB  ").count();
            places.insert(format!("{rows} rows"));
        }
        // With the question they are the same too.
        assert_eq!(places.len(), 2, "{places:?}");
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
    }
}

#[test]
fn what_is_in_use_is_named_if_there_is_room() {
    let demo = Demo::new();
    let mut held = Vec::new();
    let mut hold = |path: &str| {
        let file = File::open(demo.path(path)).unwrap();
        held.push(Command::new("sleep").arg("60").stdin(file).spawn().unwrap());
    };
    hold(".cache/pip/a");
    hold(".npm/_cacache/a");
    hold(".cache/yarn/a");
    let named = "   npm cache, pip cache and Yarn cache stay, because they are in use.\n";
    let counted = " because they are in use.  See which: purgd explain";
    demo.plain("scan").has(&[named]);
    demo.show("clean", Some(100), &[LEAVE]).has(&[named]);
    let narrow = demo.show("clean", Some(60), &[LEAVE]);
    let words: Vec<_> = narrow.text.split_whitespace().collect();
    let words = words.join(" ");
    assert!(
        words.contains("3 items, 6 MB, stay because they are in use."),
        "{words}"
    );
    hold("dev/old-app/target/a");
    demo.plain("scan")
        .has(&["   4 items, 10 MB, stay", counted]);
    for mut other in held {
        other.kill().unwrap();
        other.wait().unwrap();
    }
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
    shown.has(&["2 more items were not moved."]);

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
    shown.has(&["1 more item left in the Trash."]);
}

#[test]
fn buttons_are_never_shortened() {
    let demo = Demo::new();
    for columns in [100, 80, 50, 30] {
        let shown = demo.show("clean", Some(columns), &[Key::Right, LEAVE]);
        shown.has(&["[ Move to Trash ]", "[ Cancel ]"]);
    }
}

#[test]
fn nothing_ticked_says_so_and_asks_nothing() {
    let demo = Demo::new();
    // Enter explains it.
    let keys = [Key::Escape, SPACE, CLEAN, YES, LEAVE];
    let shown = demo.show("clean pip", Some(100), &keys);
    shown.has(&[
        "Tick what can go, then c cleans it",
        "●  Safe",
        "Nothing was moved.",
    ]);
    assert!(demo.path(".cache/pip/a").exists());
}

/// Safety rule 3, in the list.
#[test]
fn what_needs_a_look_has_to_be_opened_before_its_tick() {
    let demo = Demo::new();
    fs::create_dir_all(demo.path("dev/api/.venv")).unwrap();
    fs::write(demo.path("dev/api/pyproject.toml"), "").unwrap();
    fs::write(demo.path("dev/api/.venv/pyvenv.cfg"), "").unwrap();
    fs::write(demo.path("dev/api/.venv/a"), vec![1; 2_000_000]).unwrap();
    let words = "clean ~/dev/api/.venv";
    // The first tick only opens it.
    let shown = demo.show(words, Some(100), &[SPACE, Key::Escape, CLEAN, LEAVE]);
    shown.has(&["[!]    2 MB", "Why ask", "Nothing was moved."]);
    assert!(!shown.text.contains("Move 1 item"), "{}", shown.text);
    // It was opened, so now a tick is enough.
    demo.show(words, Some(100), &[SPACE, CLEAN, LEAVE])
        .has(&["Move 1 item, 2 MB to"]);
    // In a pipe nobody saw it.
    let demo = Demo::new();
    let is_reviewed = |demo: &Demo| {
        let scan = demo.json("scan").0;
        let mut items = scan["items"].as_array().unwrap().clone().into_iter();
        items.any(|item| item["reviewed"] == true)
    };
    demo.plain("explain old-app");
    assert!(!is_reviewed(&demo));
    demo.seen("explain old-app");
    assert!(is_reviewed(&demo));
}

/// Safety rule 4.
#[test]
fn programs_that_cannot_be_checked_are_named() {
    let demo = Demo::new();
    let found = demo.engine.scan(&|_| {}).unwrap();
    let mut report = found.report();
    let names = ["(sd-pam)", "ssh-agent", "systemd"]
        .map(str::to_owned)
        .into();
    report.unchecked = &names;
    let mut screen = Screen::new(Box::new(Output::default()), 100, true);
    let line = |report: &_, screen: &Screen| explain::unchecked(report, screen)[0][0].1.clone();
    let start = "purgd can't see which files 3 background programs have open";
    let text = format!("{start}, such as ssh-agent.  Names: -v");
    assert_eq!(line(&report, &screen), text);
    let one = ["systemd".to_owned()].into();
    report.unchecked = &one;
    let text = "purgd can't see which files systemd has open.";
    assert_eq!(line(&report, &screen), text);
    report.unchecked = &names;
    screen.options.verbose = true;
    let text = format!("{start}: (sd-pam), ssh-agent and systemd.");
    assert_eq!(line(&report, &screen), text);
}

#[test]
fn an_item_opens_into_its_parts() {
    let folder = ".var/app/org.telegram.desktop/data/TelegramDesktop/tdata/temp_data";
    let demo = Demo::new();
    fs::create_dir_all(demo.path(folder)).unwrap();
    let small = (1..=3).map(|i| (format!("{i}.png"), 20_000));
    let large = [("film.mkv", 9_000_000), ("talk.mp4", 5_000_000)];
    let large = large.map(|(name, bytes)| (name.to_owned(), bytes));
    for (name, bytes) in large.into_iter().chain(small) {
        fs::write(demo.path(folder).join(name), vec![1; bytes]).unwrap();
    }
    // Without the film.
    let keys = [Key::Right, Key::Down, SPACE, CLEAN, YES];
    let shown = demo.show("scan", Some(100), &keys);
    shown.has(&[
        "[✓]   14 MB  Telegram media ",
        "→ 5 files",
        "[✓]    9 MB    film.mkv ",
        "[✓]    5 MB    talk.mp4 ",
        "3 smaller files",
        "[-]   14 MB  Telegram media ",
        "9 MB stays",
        "Move 5 items, 12 MB to",
        "✓  Moved 12 MB, 5 items to the Trash",
    ]);
    let left = fs::read_dir(demo.path(folder)).unwrap();
    let left: Vec<_> = left.map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(left, ["film.mkv"]);
    demo.plain("trash")
        .has(&["  talk.mp4 ", "ram media  today\n"]);
}

/// The list and its sums only have what purgd can move.
#[test]
fn what_cannot_be_moved_is_only_in_explain() {
    let kept = "[[entry]]\npath = '~/.npm/_cacache/mine'\nprotect = true\n";
    let demo = Demo::with_rules(kept);
    fs::create_dir_all(demo.path(".npm/_cacache/mine")).unwrap();
    fs::write(demo.path(".npm/_cacache/mine/a"), "").unwrap();
    let locked = demo.path(".cache/yarn/locked");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, Permissions::from_mode(0o000)).unwrap();

    let scan = demo.plain("scan");
    scan.has(&["3 MB    2 items", "[✓]    2 MB  pip cache"]);
    assert!(!scan.text.contains("npm") && !scan.text.contains("Yarn"));
    let json = demo.json("scan").0;
    assert_eq!(json["safe"]["items"], 2);
    demo.plain("explain").has(&[
        "Can't be moved",
        "3 MB  npm cache    something in it has to stay\n",
        "1 MB  Yarn cache   purgd can't read all of it\n",
    ]);
    let immovable = &demo.json("explain").0["immovable"];
    assert_eq!(immovable.as_array().unwrap().len(), 2, "{immovable}");
    let ends = "purgd leaves this alone.";
    demo.plain("explain npm")
        .has(&["Why not", "this has to stay: ", ends]);
    demo.plain("explain yarn")
        .has(&["Why not", "whether it is in use.", ends]);

    let all = demo.plain("clean --yes");
    assert!(all.has(&["✓  Moved 3 MB, 2 items to the Trash\n"]).is_done);
    assert!(demo.path(".npm/_cacache/a").exists() && demo.path(".cache/yarn/a").exists());
    // Named, it is still refused by the checks.
    demo.refuses("clean yarn --yes", &["can't read all of it"]);
    demo.refuses("clean npm --yes", &["this has to stay: "]);
    fs::set_permissions(&locked, Permissions::from_mode(0o700)).unwrap();
}

/// Safety rule 3, for the user's own files.
#[test]
fn downloads_opens_and_only_ticked_files_go() {
    let demo = Demo::new();
    fs::write(demo.path("Downloads/letter"), "x").unwrap();
    // As the last item. No key ticks it, also not from its card.
    let last = vec![Key::Down; 9];
    for keys in [
        vec![SPACE, SPACE, SPACE],
        vec![YES, SPACE, Key::Escape],
        vec![Key::Right, SPACE, Key::Left, SPACE],
        vec![SPACE, YES, SPACE, Key::Escape],
    ] {
        let keys = [last.clone(), keys, vec![CLEAN, LEAVE]].concat();
        let shown = demo.show("scan", Some(100), &keys);
        shown.has(&["2 MB  Downloads ", "→ 2 inside", "Move 4 items, 7 MB to"]);
        assert!(!shown.text.contains("[-]"), "{}", shown.text);
    }
    // It is in no sum, and nothing takes it without a tick.
    let scan = demo.plain("scan");
    scan.has(&["4 MB     1 item", "         2 MB  Downloads "]);
    assert_eq!(demo.json("scan").0["review"]["items"], 1);
    for words in ["clean --yes", "clean ~/Downloads --yes"] {
        assert!(demo.plain(words).is_done, "{words}");
    }
    assert!(!demo.json("clean downloads --yes").1);
    assert!(demo.path("Downloads/a.iso").exists() && demo.path("Downloads/letter").exists());

    // One file, by its name alone. The row of the folder never claims more than that.
    fs::write(demo.path("Downloads/letter"), vec![1; 1_500_000]).unwrap();
    let keys = [SPACE, Key::Down, SPACE, CLEAN, YES];
    demo.show("clean downloads", Some(100), &keys).has(&[
        "[ ]    2 MB    a.iso ",
        "[-]    3 MB  Downloads ",
        "[✓]    2 MB    a.iso ",
        "Move 1 item, 2 MB to",
        "✓     2 MB  Downloads ",
        "✓  Moved 2 MB, 1 item to the Trash",
    ]);
    assert!(!demo.path("Downloads/a.iso").exists() && demo.path("Downloads/letter").exists());
    demo.plain("trash")
        .has(&["~/Downloads/a.iso", "a.iso from Downloads"]);
    // With every file ticked, the folder itself still stays.
    let keys = [SPACE, Key::Down, SPACE, CLEAN, YES];
    demo.show("clean ~/Downloads", Some(100), &keys)
        .has(&["Move 1 item", "1 item to the Trash"]);
    assert_eq!(fs::read_dir(demo.path("Downloads")).unwrap().count(), 0);
}

#[test]
fn one_folder_has_its_own_list() {
    let demo = Demo::new();
    let shown = demo.plain("scan ~/dev");
    shown.has(&[
        "✓  Scanned ~/dev, 4 MB in ",
        "What it is",
        "[!]    4 MB  old-app/target    Rust build output ",
        "purgd clean ~/dev\n",
    ]);
    assert!(!shown.text.contains("npm") && !shown.text.contains("Safe to clean"));
    // An item is itself, and a folder around it is a list.
    for (words, name) in [
        (
            "clean ~/dev/old-app/target",
            "[!]    4 MB  Rust build output ",
        ),
        (
            "clean ~/dev/old-app",
            "[!]    4 MB  target    Rust build output ",
        ),
    ] {
        demo.show(words, Some(100), &[LEAVE]).has(&[name]);
    }
    // purgd doesn't know what is in there, so it doesn't call that tidy.
    fs::create_dir(demo.path("Games")).unwrap();
    fs::write(demo.path("Games/world"), vec![1; 2_000_000]).unwrap();
    let nothing = "✓  Nothing here that purgd can clean.\n";
    for words in ["scan ~/Games", "clean ~/Games --yes"] {
        demo.plain(words).has(&[nothing]);
    }
    for words in ["scan ~/Downloads", "clean ~/Downloads --yes"] {
        demo.plain(words)
            .has(&["✓  Nothing here that purgd can clean by itself.\n"]);
    }
    demo.refuses("scan ~/nothing", &["Can't look at "]);
    demo.refuses(
        "explain ~/dev",
        &["~/dev is a folder with 1 item in it.", "purgd scan ~/dev"],
    );
    demo.refuses("explain ~/Documents/nothing", &["Can't look at "]);
}

#[test]
fn a_clean_says_how_old_its_scan_is() {
    fn later(seconds: u64) -> i64 {
        let now = SystemTime::UNIX_EPOCH.elapsed().unwrap();
        (now.as_secs() + seconds) as i64
    }
    let mut demo = Demo::new();
    let head = |demo: &Demo, words: &str| {
        let shown = demo.show(words, Some(100), &[LEAVE]).text;
        shown
            .lines()
            .rfind(|line| line.contains("Plan"))
            .unwrap()
            .trim()
            .to_owned()
    };
    // Without one it scans.
    let again = "  r scans again";
    assert_eq!(
        head(&demo, "clean"),
        format!("Plan   From your scan just now.{again}")
    );
    demo.engine.now = || later(2 * 60 + 5);
    let text = format!("Plan   From your scan 2 minutes ago.{again}");
    assert_eq!(head(&demo, "clean"), text);
    demo.engine.now = || later(5 * 60 * 60 + 5);
    let text = format!("Plan   !  From your scan 5 hours ago.{again}");
    assert_eq!(head(&demo, "clean"), text);
    demo.show("clean", Some(100), &[Key::Char('r'), LEAVE])
        .has(&["From your scan 5 hours ago.", "From your scan just now."]);
    demo.engine.now = || later(10 * 60 * 60 + 5);
    assert!(head(&demo, "clean -s").contains("just now"));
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
    check(&demo, "clean", &[LEAVE], "?  Move ");
    check(
        &demo,
        "explain nothing-like-it",
        &[],
        "✕  purgd does not recognise",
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
