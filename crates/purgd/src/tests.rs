//! Without mounts only the temp home is scanned. purgd's own files and the Trash are in there too.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::collections::HashSet;
use std::fs::{self, File, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::SystemTime;

use clap::Parser;
use purgd_core::catalog::Clean;
use purgd_core::engine::{Engine, Failure, quote};
use purgd_core::platform::{Home, OpenFiles};
use purgd_fixtures::{Fixture, Running, once_started, start};
use serde_json::{Value, json};

use crate::keys::Key;
use crate::screen::picture::SPINNER;
use crate::screen::{Screen, Span, label, plain};
use crate::text::{names, shorten, size, width_of};
use crate::{Cli, fail, obey, update};

const YES: Key = Key::Enter;
const SPACE: Key = Key::Char(' ');
/// From safest first to largest first.
const SORT: Key = Key::Char('s');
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
        Self::of(fixture)
    }

    pub fn of(fixture: Fixture) -> Self {
        let engine = Self::engine_in(fixture.root());
        Self { fixture, engine }
    }

    pub fn with_rules(rules: &str) -> Self {
        let demo = Self::new();
        fs::create_dir_all(demo.path(".config/purgd")).unwrap();
        fs::write(demo.path(".config/purgd/rules.toml"), rules).unwrap();
        Self::of(demo.fixture)
    }

    pub fn with_apps() -> Self {
        Self::of(Fixture::new().with_apps())
    }

    pub fn engine_in(root: PathBuf) -> Engine {
        let home = Home::new(root.join("me"));
        let mut engine = Engine::new(home, Vec::new()).unwrap();
        engine.program = root.join("me/.local/bin/purgd");
        engine.is_release = true;
        engine.root = root;
        engine.open_files = || once_started(OpenFiles::current);
        engine
    }

    /// Adds a file, or replaces it.
    pub fn add(&self, path: &str, bytes: usize) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![1; bytes]).unwrap();
    }

    /// Adds the folders `f10` to `f29`, with a file of so many `bytes` in each.
    pub fn fill(&self, bytes: impl Fn(usize) -> usize) {
        for i in 10..30 {
            self.add(&format!("f{i}/a"), bytes(i));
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
        let is_done = result.unwrap_or_else(|failure| {
            // Plain ones go to stderr.
            screen.is_fancy = true;
            fail(&failure, &mut screen);
            false
        });
        let text = without_codes(&String::from_utf8(output.0.take()).unwrap());
        assert!(screen.pressed.is_empty(), "keys are left:\n{text}");
        Shown { text, is_done }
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

pub fn text_of(line: &[Span]) -> String {
    line.iter().map(|span| &*span.1).collect()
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

/// A row around others opens and explains like all others, but never goes itself.
#[test]
fn a_group_says_what_is_in_it() {
    let demo = Demo::new();
    let keys = [Key::Enter, Key::Escape, SPACE, SPACE, CLEAN, LEAVE];
    let shown = demo.show("clean", Some(100), &[&[Key::Escape], &keys[..]].concat());
    shown.has(&[
        "   npm cache, pip cache and Yarn cache\n",
        "    Package caches   ●  Safe ",
        "What it is     Packages and tools that were downloaded",
        " › [ ]    6 MB ▶ Package caches ",
        "Move 4 items, 7 MB to",
    ]);
    // All after the last picture of the list.
    let question = &shown.text[shown.text.rfind("c cleans ").unwrap()..];
    assert!(!question.contains("Package caches"), "{question}");
}

#[test]
fn each_command_shows_its_items() {
    let demo = Demo::new();
    assert_eq!(demo.plain("scan -q").text.lines().count(), 1);
    // Not empty: how much an empty folder takes depends on the filesystem.
    demo.add(".cache/uv/a", 700_000);
    for (words, texts) in [
        (
            "scan",
            &[
                "   Safe 7 MB   Needs a look 4 MB   Unknown 11 MB\n",
                "[✓]    7 MB   Package caches ",
                "[✓]    3 MB   │ npm cache ",
                "[!]    4 MB   Rust build output (old-app) ",
                "          9 MB   Documents ",
                "~/dev/old-app/target\n",
                "You can free 7 MB with purgd clean\n",
            ][..],
        ),
        (
            "explain old-app",
            &["~/dev/old-app/target", "4 MB with purgd clean old-app\n"],
        ),
        ("explain old-app -v", &["    4 MB   a "]),
        ("explain uv", &["●  Safe", "purgd clean uv\n"]),
        ("clean pip --yes", &["Moved 2 MB, 1 item to"]),
        ("trash", &["Trash  2 MB  It still", "  ~/.cache/pip\n"]),
        ("history", &["2 MB   Moved pip cache to Trash "]),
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
    demo.plain("trash").has(&["pip cache"]);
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
    shown.has(&[
        "[✓]    6 MB   Package caches ",
        "[✓]    3 MB   │ npm cache",
        "[!]    4 MB   Rust build output (old-app)",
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
    demo.plain("explain pip").has(&["purgd clean pip\n"]);
    let _other = Running::holding(&demo.path(".cache/pip/a"));
    demo.refuses("clean pip --yes", &["sleep is using it"]);
    let clean = demo.show("clean", Some(100), &[Key::Escape, LEAVE]);
    assert!(!clean.text.contains("in use") && !clean.text.contains("pip"));
    demo.plain("explain pip").has(&["!  In use by sleep"]);
    assert!(demo.plain("clean --yes").is_done);
    assert!(demo.path(".cache/pip/a").exists() && !demo.path(".npm/_cacache").exists());
    // Normal, unless it was named.
    demo.add(".npm/_cacache/a", 3_000_000);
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
    demo.plain("trash").has(&["Trash  7 MB  It still"]);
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
    let cancel = [Key::Right, YES];
    for keys in [&[LEAVE][..], &[Key::Escape; 2], &cancel, &[Key::Interrupt]] {
        demo.show("clean", Some(100), keys)
            .has(&["Nothing was moved."]);
        assert!(demo.path(".npm/_cacache/a").exists());
    }
    // Without npm. What needs a look isn't ticked, and only what goes is in the question.
    let keys = [Key::Escape, Key::Right, Key::Down, SPACE, CLEAN, YES];
    let shown = demo.show("clean", Some(100), &keys);
    let last = shown.text.rfind("Enter confirms").unwrap();
    let question = &shown.text[shown.text[..last].rfind("c cleans ").unwrap()..last];
    assert!(
        question.contains("          2 MB   pip cache\n"),
        "{question}"
    );
    for stays in ["npm", "Rust", "Size", "Documents"] {
        assert!(!question.contains(stays), "{question}");
    }
    shown.has(&[
        "[-]    6 MB ▼ Package caches",
        " › [ ]    3 MB   │ npm cache",
        "[!]    4 MB   Rust build output (old-app)",
        "Move 3 items, 4 MB to",
        "✓  Moved 3 items, 4 MB, to the Trash",
    ]);
    assert!(demo.path(".npm/_cacache/a").exists() && demo.path("dev/old-app/target/a").exists());
    assert!(!demo.path(".cache/pip").exists() && !demo.path(".cache/yarn").exists());
    // Also right after a scan, and also if it is named: it starts unticked.
    demo.show("clean old-app", Some(100), &[SPACE, CLEAN, YES])
        .has(&[
            "[!]    4 MB   Rust build output (old-app)",
            "Move 1 item, 4 MB to",
        ]);
    assert!(!demo.path("dev/old-app/target").exists());
    demo.show("scan", Some(100), &[CLEAN, LEAVE]).has(&[
        "Move 1 item, 3 MB to",
        "You can free 3 MB with purgd clean\n",
    ]);

    let one = [SPACE, Key::Char('r')];
    demo.show("trash", Some(100), &one).has(&[
        "[✓]",
        "┃ r restores or d deletes 1 item, 4 MB",
        "✓  Restored ",
    ]);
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
    let joined = [1, 2, 3, 5].map(|number| names(&all[..number], 3));
    assert_eq!(joined, ["a", "a and b", "a, b and c", "a, b, c and 2 more"]);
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
    demo.plain("scan").has(&["Needs a look 4 MB"]);
    demo.engine.now = || {
        let time = SystemTime::UNIX_EPOCH.elapsed().unwrap();
        time.as_secs() as i64 + 31 * 24 * 60 * 60
    };
    demo.plain("scan").has(&[
        "Needs a look 7 MB",
        "[!]    3 MB   app.deb ",
        "~/Downloads/app.deb\n",
    ]);
    demo.plain("explain app.deb")
        .has(&["●  Needs a look", "with purgd clean app.deb\n"]);
    demo.plain("clean --yes");
    demo.refuses("clean --yes app.deb", &["Needs a look first"]);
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
    scan.has(&["3 MB   Duplicates  "]);
    assert!(!scan.text.contains("Exact") && !scan.text.contains("same"));
    let explain = demo.plain("explain film.mp4");
    explain.has(&[
        "What it is     The same file as ~/Videos/holiday.mp4.\n",
        "If it goes     You still have the other one.\n",
        "with purgd clean film.mp4\n",
    ]);
    let (json, _) = demo.json("explain film.mp4");
    let other = demo.path("Videos/holiday.mp4").display().to_string();
    assert_eq!(
        (&json["exact_duplicate_of"], &json["may_be_duplicate_of"]),
        (&json!(other), &json!(other))
    );

    demo.plain("clean --yes");
    demo.refuses("clean --yes film.mp4", &["Needs a look first"]);
    let words = "clean film.mp4";
    demo.show(words, Some(100), &[YES, Key::Escape, LEAVE])
        .has(&["Looks the same as ~/Videos/holiday.mp4", "Space ticks it"]);

    // Between the parts that a scan reads.
    text[700_000] = 2;
    fs::write(demo.path("Videos/holiday.mp4"), &text).unwrap();
    demo.plain("scan").has(&["3 MB   Duplicates  "]);
    demo.refuses("explain film.mp4", &["It isn't the same as "]);
    let keys = [YES, SPACE, Key::Escape, LEAVE];
    let shown = demo.show(words, Some(100), &keys);
    shown.has(&["It isn't the same as ", "Nothing was moved."]);
    assert!(!shown.text.contains("Space ticks it"), "{}", shown.text);
    // It is compared once more before it moves.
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
    demo.plain("trash").has(&["3 MB   film.mp4 "]);

    // It has the same size, but can't be read.
    fs::write(demo.path("Downloads/film.mp4"), &text).unwrap();
    let locked = Permissions::from_mode(0o000);
    fs::set_permissions(demo.path("Videos/holiday.mp4"), locked).unwrap();
    demo.plain("scan").has(&["Didn't compare 1 file,"]);
    let (json, _) = demo.json("scan");
    assert_eq!(json["not_compared"], 1);
}

/// Three of one file and two of another, which has two names.
fn with_duplicates() -> Demo {
    let demo = Demo::new();
    for folder in ["Videos", "Music", "Desktop"] {
        demo.add(&format!("{folder}/holiday.mp4"), 3_000_000);
    }
    demo.add("Pictures/passport.jpg", 2_000_000);
    demo.add("Desktop/scan.jpg", 2_000_000);
    demo
}

#[test]
fn all_tidy_is_only_said_if_nothing_is_in_use() {
    let demo = Demo::new();
    let fill = || demo.add(".cache/pip/a", 2_000_000);
    demo.plain("clean --yes");
    for folder in ["dev", "Documents", "Downloads"] {
        fs::remove_dir_all(demo.path(folder)).unwrap();
    }
    fill();
    let program = Running::holding(&demo.path(".cache/pip/a"));
    demo.plain("scan");
    for words in ["clean", "clean --yes"] {
        let clean = demo.seen(words);
        let text = "✓  Nothing to clean right now\n\n┃ Run purgd scan\n";
        assert!(
            clean.is_done && clean.text.ends_with(text),
            "{}",
            clean.text
        );
        assert!(!clean.text.contains("in use") && !clean.text.contains("MB"));
    }
    assert_eq!(demo.plain("clean --yes -q").text, "");
    let folder = demo.plain("clean ~/.cache --yes");
    folder.has(&["Nothing to clean right now", "Run purgd scan ~/.cache\n"]);
    let scan = demo.plain("scan");
    assert!(
        !scan.has(&["2 MB   In use "]).text.contains("tidy"),
        "{}",
        scan.text
    );
    let scan = demo.show("scan", Some(100), &[LEAVE]);
    assert!(!scan.text.contains("tidy"), "{}", scan.text);

    drop(program);
    fs::remove_dir_all(demo.path(".cache/pip")).unwrap();
    demo.plain("scan").has(&["✓  All tidy.\n"]);
    demo.plain("clean --yes").has(&["✓  All tidy.\n"]);
}

/// Safety rule 3: a word for all of them never chooses for the user.
#[test]
fn duplicates_only_go_if_the_user_ticks_them() {
    let demo = Demo::new();
    for words in ["explain duplicates", "clean duplicates"] {
        let shown = demo.plain(words);
        assert!(shown.has(&["✓  No duplicates found.\n"]).is_done);
    }
    assert_eq!(demo.json("explain duplicates"), (json!([]), true));
    assert_eq!(demo.json("clean duplicates").0["moved"], json!([]));

    let demo = with_duplicates();
    demo.plain("scan");
    let rows = [
        "6 MB ▼ holiday.mp4                   3 copies\n",
        "3 MB   │ holiday.mp4                 Music\n",
        "2 MB   │ scan.jpg                    Desktop\n",
    ];
    let explain = demo.plain("explain duplicates");
    explain
        .has(&rows)
        .has(&["You can free 8 MB with purgd clean duplicates"]);
    assert!(!explain.text.contains('['), "{}", explain.text);
    assert_eq!(
        demo.json("explain duplicates").0.as_array().unwrap().len(),
        3
    );
    let all = ["only you can say which duplicates go"];
    demo.refuses("clean duplicates --yes", &all);
    demo.refuses("clean duplicates", &["Nothing was moved."]);
    demo.plain("clean duplicates").has(&rows);
    demo.plain("clean --yes");
    demo.refuses("clean --yes ~/Desktop/scan.jpg", &["Needs a look first"]);
    let shown = demo.show("clean duplicates", Some(100), &[LEAVE]);
    assert!(
        !shown.has(&["6 MB ▼ holiday.mp4 "]).text.contains("[✓]"),
        "{}",
        shown.text
    );
    for path in [
        "Videos/holiday.mp4",
        "Music/holiday.mp4",
        "Desktop/scan.jpg",
    ] {
        assert!(demo.path(path).exists(), "{path}");
    }
    // A folder with this name.
    demo.add("duplicates/a", 9_000_000);
    demo.plain("explain ~/duplicates")
        .has(&["A folder that purgd doesn't know."]);
}

#[test]
fn a_copy_in_the_same_folder_only_has_another_name() {
    let demo = Demo::new();
    demo.add("Music/song.flac", 3_000_000);
    demo.add("Music/song(1).flac", 3_000_000);
    demo.plain("explain ~/Music/song(1).flac")
        .has(&["The same file as ~/Music/song.flac. Only the name is different.\n"]);
}

#[test]
fn the_folder_tells_duplicates_apart_at_every_width() {
    let demo = Demo::new();
    let long = "Music/A folder with a name that is long/Concerts";
    for folder in ["Videos", "Desktop", long] {
        demo.add(&format!("{folder}/holiday on the island.mp4"), 3_000_000);
    }
    demo.plain("scan");
    for columns in 40..=120 {
        let shown = demo.show("explain duplicates", Some(columns), &[]).text;
        for folder in ["Videos", "Desktop", "certs"] {
            let mut lines = shown.lines();
            let is_there =
                lines.any(|line| line.contains(" 3 MB ") && line.trim_end().ends_with(folder));
            assert!(is_there, "{folder} at {columns}: {shown}");
        }
    }
}

/// Safety rule 3.
#[test]
fn the_last_copy_without_a_tick_has_no_box() {
    let demo = with_duplicates();
    demo.plain("scan");
    let words = "clean duplicates";
    // All but the one in the best place, and none again.
    let shown = demo.show(words, Some(100), &[SPACE, SPACE, LEAVE]);
    shown.has(&[
        "[✓]    6 MB ▼ holiday.mp4                   3 copies",
        "          3 MB   │ holiday.mp4                 Videos, kept",
        "   3 files that look the same\n",
    ]);
    let last = &shown.text[shown.text.rfind("Size").unwrap()..];
    assert!(!last.contains("[✓]") && !last.contains(", kept"), "{last}");
    // The title and the folders are in the same place all the time.
    let column = |line: &str, text: &str| line.split_once(text).map(|(start, _)| width_of(start));
    let places = |text: &str| -> HashSet<_> {
        let lines = shown.text.lines();
        lines.filter_map(|line| column(line, text)).collect()
    };
    assert_eq!(places("Folder").len(), 1);
    assert_eq!(
        [places("Music"), places("Videos")],
        [places("Folder"), places("Folder")]
    );

    // The one in the best place can go too, but then another one stays.
    let keys = [
        SPACE,
        Key::Down,
        SPACE,
        Key::Down,
        SPACE,
        Key::Up,
        SPACE,
        CLEAN,
        YES,
    ];
    demo.show(words, Some(100), &keys).has(&[
        "!  One has to stay.",
        "[-]    6 MB ▼ holiday.mp4",
        "   ~/Videos/holiday.mp4, last changed today\n",
        "3 MB   Videos/holiday.mp4   kept in Music\n",
        "3 MB   Desktop/holiday.mp4  kept in Music\n",
        "Moved 2 items, 6 MB, to the Trash",
    ]);
    let is_there = |path: &str| demo.path(path).exists();
    assert!(is_there("Music/holiday.mp4") && is_there("Desktop/scan.jpg"));
    assert!(!is_there("Videos/holiday.mp4") && !is_there("Desktop/holiday.mp4"));
}

/// Safety rule 3, also over several rounds.
#[test]
fn one_duplicate_stays_after_every_round() {
    let demo = with_duplicates();
    let places = ["Videos", "Music", "Desktop"].map(|name| demo.path(name).join("holiday.mp4"));
    let left = || places.iter().filter(|path| path.exists()).count();
    // The one in the best place goes first. Then the user is on the next one.
    let round = [SPACE, CLEAN, YES];
    let one = [&[Key::Down][..], &round].concat();
    let again = "clean duplicates --scan";
    let shown = demo.show(again, Some(100), &[&one[..], &[LEAVE]].concat());
    shown.has(&[
        "✓  Moved Videos/holiday.mp4, 3 MB, to the Trash",
        "2 copies",
    ]);
    assert_eq!(left(), 2);
    demo.show("trash", Some(100), &[SPACE, Key::Char('r')]);
    assert_eq!(left(), 3);
    // Two rounds, and in the third there is nothing to tick in it. The other file is there still.
    let two = [&one[..], &round, &[SPACE, CLEAN, LEAVE]].concat();
    let shown = demo.show(again, Some(100), &two);
    shown.has(&["✓  Moved 2 items, 6 MB, to the Trash.\n"]);
    let last = &shown.text[shown.text.rfind("Size").unwrap()..];
    assert!(last.contains("Move 1 item, 2 MB to"), "{last}");
    assert_eq!(left(), 1);
    // Also the next time, which only has the saved scan.
    let shown = demo.show("clean duplicates", Some(100), &[SPACE, CLEAN, YES]);
    assert!(!shown.text.contains("holiday"), "{}", shown.text);
    let end = "to the Trash.\nNo duplicates are left.\n";
    assert!(shown.text.ends_with(end), "{}", shown.text);
    assert_eq!(left(), 1);
}

#[test]
fn a_scan_stays_open_with_what_is_left() {
    let demo = games();
    let (down, right) = (Key::Down, Key::Right);
    // Only World in Games, then Games itself, although it is another one than in the scan now.
    let one = [SORT, right, down, SPACE, CLEAN, YES];
    let pip = [SPACE, CLEAN, YES];
    let two = [&one[..], &pip, &[Key::Escape]].concat();
    demo.plain("clean --yes");
    let shown = demo.show("scan", Some(100), &two);
    shown.has(&[
        "✓  Moved ~/Games/World, 30 MB, to the Trash\n",
        "[!]    8 MB   ▶ Maze",
        "37 MB is in the Trash: purgd trash\n",
    ]);
    let end = "✓  Moved 2 items, 38 MB, to the Trash.\n\n\
        ┃ To free the space, empty the Trash with purgd trash\n";
    assert!(shown.text.ends_with(end), "{}", shown.text);
    assert!(!demo.path("Games/World").exists() && !demo.path("Games/Maze").exists());
    // From the saved scan, with the size that it has now.
    let shown = demo.show("clean", Some(100), &[LEAVE]).text;
    assert!(!shown.contains("Games"), "{shown}");
}

#[test]
fn a_clean_stays_open_until_nothing_is_left() {
    let now = SystemTime::now();
    let fixture = Fixture::new().file("me/.cache/pip/a", 2_000_000, now).file(
        "me/.npm/_cacache/a",
        3_000_000,
        now,
    );
    let demo = Demo::of(fixture);
    let c = CLEAN;
    // npm first. A key for what is ticked says so if nothing is.
    let keys = [Key::Escape, Key::Right, Key::Down, Key::Down, SPACE, c, YES];
    let keys = [&keys[..], &[c, SPACE, c, YES]].concat();
    let shown = demo.show("clean", Some(100), &keys);
    shown.has(&[
        "✓  Moved npm cache, 3 MB, to the Trash\n",
        "!  Tick something first, with Space.\n",
    ]);
    let end = "✓  Moved 2 items, 5 MB, to the Trash.\n✓  All tidy.\n";
    assert!(shown.is_done && shown.text.ends_with(end), "{}", shown.text);
    // What is named ends with its clean.
    demo.plain("trash restore pip-cache npm-cache");
    let shown = demo.show("clean pip-cache", Some(100), &[YES]);
    shown.has(&["✓  Moved 2 MB, 1 item to the Trash\n"]);
}

#[test]
fn a_scan_says_where_the_duplicates_are() {
    let demo = with_duplicates();
    let scan = demo.plain("scan");
    scan.has(&["Needs a look 4 MB ", "8 MB   Duplicates "]);
    assert!(!scan.text.contains("holiday") && !scan.text.contains("[!]    8 MB"));
    let (json, _) = demo.json("scan");
    assert_eq!(json["duplicates"]["items"], 3);
    let command = "purgd clean duplicates";
    for columns in [50, 56, 57, 80, 100] {
        let last = [Key::Down; 12];
        let keys = [&last[..], &[Key::Right, YES, SPACE, LEAVE]].concat();
        let shown = demo.show("scan", Some(columns), &keys);
        shown.has(&[&format!("!  Choose them with {command}\n")]);
        let rows = shown
            .text
            .lines()
            .filter(|line| line.contains(" Duplicates ") && !line.contains('●'));
        for row in rows {
            let is_whole = row.trim_end().ends_with(command);
            assert!(!row.contains('…') && !row.contains('['), "{row}");
            assert_eq!(is_whole, columns >= 57, "{columns}: {row}");
        }
    }
    // The only hint, and only where all was cleaned.
    let hint = format!("You also have 8 MB in duplicates. Check them with {command}\n");
    assert!(!demo.plain("clean --yes npm").text.contains(command));
    let clean = demo.plain("clean --yes");
    assert!(clean.text.ends_with(&hint), "{}", clean.text);
    demo.plain("clean --yes").has(&["You can free 4 MB"]);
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
    assert!(start(&mut command).unwrap().wait().unwrap().success());
    let explain = demo.plain("explain app.deb");
    explain.has(&["   app.deb  ●", "0.19.0 is installed"]);
}

#[test]
fn what_belongs_to_the_system_is_only_ticked_by_hand() {
    let mut demo = Demo::new();
    let now = SystemTime::now();
    let runtime = "me/.local/share/flatpak/runtime/org.gnome.Platform/x86_64/47";
    let layer = "me/.local/share/containers/storage/overlay/a/diff/app";
    demo.fixture = demo
        .fixture
        .with_tool("pkexec")
        .with_tool("dpkg")
        .with_tool("flatpak")
        .dir("run/snapd.socket")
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

    let scan = demo.show("scan", Some(100), &[LEAVE]);
    scan.has(&[
        "          3 MB   Podman storage ",
        "[!]    2 MB   Old kernel ",
        "[!]    3 MB   Unused Flatpak runtimes ",
    ]);
    let last = |name: &str| {
        let line = scan.text.lines().rfind(|line| line.contains(name)).unwrap();
        line.trim_end().ends_with(" password")
    };
    assert!(last("Old kernel") && last("Older Firefox snap"));
    assert!(!last("Unused Flatpak runtimes") && !last("Podman storage"));
    // What purgd can clean is in the sums, but nothing inside of Podman's.
    scan.has(&["Safe 7 MB   Needs a look 11 MB"]);
    for (item, file) in [
        ("older-firefox-snap", "var/lib/snapd/snaps/firefox_12.snap"),
        ("unused-flatpak-runtimes", &format!("{runtime}/c1/lib")),
        ("old-kernel", "boot/vmlinuz-7.0.0-1-generic"),
    ] {
        demo.plain(&format!("explain {item}")).has(&[
            "●  System",
            "It goes for good, and not to the Trash.",
            " with purgd clean ",
        ]);
        demo.refuses(&format!("clean --yes {item}"), &[]);
        assert!(root.join(file).exists(), "{item}");
    }
    // People paste it, so it is whole in every window.
    let command = "podman system prune";
    for columns in [100, 80, 50] {
        let shown = demo.show("explain podman-storage", Some(columns), &[]);
        let words: Vec<_> = shown.text.split_whitespace().collect();
        assert!(words.join(" ").contains(command), "{}", shown.text);
    }
    demo.refuses("clean --yes podman-storage", &[command]);
    assert!(demo.plain("clean --yes").is_done);
    assert!(root.join(layer).join("node_modules/a").exists());
}

/// Package files, two old kernels, crash reports and something for the Trash.
fn with_system() -> Demo {
    use std::os::unix::fs::PermissionsExt;
    let mut demo = Demo::with_apps();
    demo.add(".npm/_cacache/a", 3_000_000);
    let now = SystemTime::now();
    let mut fixture = demo.fixture.with_tool("rm");
    for version in ["7.0.0-1", "7.0.0-2", "7.0.0-3", "7.0.0-4"] {
        fixture = fixture
            .file(&format!("boot/vmlinuz-{version}"), 2_000_000, now)
            .file(&format!("usr/lib/modules/{version}/modules.dep"), 1, now)
            .with_package(&format!("linux-image-{version}"), "", &[]);
    }
    demo.fixture = fixture
        .text("proc/sys/kernel/osrelease", "7.0.0-4")
        .file("var/cache/apt/archives/a_1_all.deb", 30_000_000, now)
        .file("var/crash/a.crash", 20_000_000, now);
    for path in ["", "var", "var/crash"] {
        let path = demo.fixture.root().join(path);
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    demo
}

/// Safety rules 2 and 3: what can't be undone is named, with the number of passwords.
#[test]
fn the_question_says_what_goes_for_good() {
    let demo = with_system();
    let root = demo.fixture.root();
    let all = "clean npm-cache apt-package-files crash-reports";
    let ticks = [Key::Escape, Key::Down, SPACE, Key::Down, SPACE];
    let shown = demo.show(all, Some(100), &[&ticks[..], &[CLEAN, LEAVE]].concat());
    shown.has(&[
        "          3 MB   npm cache\n",
        "    !    30 MB   APT package files  for good\n",
        "    !    20 MB   Crash reports      for good\n",
        "?  Clean 3 items, 53 MB?\n",
        "   2 of them need your password, one after the other, and can't be undone.\n",
        "  [ Clean ]    Cancel",
    ]);
    assert!(root.join("var/crash/a.crash").exists());

    let shown = demo.show(all, Some(100), &[&ticks[..], &[CLEAN, YES]].concat());
    shown.has(&[
        "·  apt-get deletes APT package files for good. purgd never sees your password.\n",
        "    ✓    30 MB   APT package files  for good\n",
        "✓  Cleaned 3 items, 53 MB\n",
    ]);
    assert!(shown.is_done && !root.join("var/crash/a.crash").exists());
    assert!(!root.join("var/cache/apt/archives/a_1_all.deb").exists());
    demo.plain("history").has(&[
        "Freed 50 MB in total",
        "Deleted APT package files for good",
        "npm cache",
    ]);

    // Two kernels are one command, so one password.
    let keys = [SPACE, Key::Down, SPACE, CLEAN, YES];
    let kernels =
        ["1", "2"].map(|i| format!("old-kernel:{}/boot/vmlinuz-7.0.0-{i}", root.display()));
    let shown = demo.show(&format!("clean {}", kernels.join(" ")), Some(200), &keys);
    shown.has(&[
        "?  Clean 2 items, 4 MB?\n   This needs your password and can't be undone.\n",
        "·  dpkg deletes Old kernel",
    ]);
    demo.plain("history").has(&["Deleted 2 items for good"]);
}

/// The rest is done, and purgd says it in one line.
#[test]
fn a_no_to_the_password_is_one_line() {
    let demo = with_system();
    let root = demo.fixture.root();
    fs::write(root.join("password"), "echo >> \"$root/asked\"; exit 126").unwrap();
    let keys = [Key::Escape, Key::Down, SPACE, Key::Down, SPACE, CLEAN, YES];
    let shown = demo.show(
        "clean npm-cache apt-package-files crash-reports",
        Some(100),
        &keys,
    );
    shown.has(&[
        "✓  Cleaned 1 item, 3 MB\n",
        "!  The question for the password was cancelled, so 2 items stay.\n",
    ]);
    assert!(
        !shown.is_done && !shown.text.contains('✕'),
        "{}",
        shown.text
    );
    assert_eq!(fs::read_to_string(root.join("asked")).unwrap().len(), 1);
    assert!(root.join("var/crash/a.crash").exists() && !demo.path(".npm/_cacache").exists());

    let keys = [SPACE, CLEAN, YES];
    let shown = demo.show("clean crash-reports", Some(100), &keys);
    shown.has(&["Nothing was cleaned.", "cancelled, so 1 item stays.\n"]);
}

#[test]
fn for_good_is_never_without_a_yes_and_the_card_names_the_item() {
    let demo = with_system();
    let root = demo.fixture.root();
    demo.plain("clean --yes");
    demo.refuses(
        "clean --yes crash-reports",
        &["Needs a look first: purgd explain crash-reports"],
    );
    demo.refuses("clean apt-package-files", &["Needs a look first"]);
    assert!(root.join("var/crash/a.crash").exists());
    assert!(root.join("var/cache/apt/archives/a_1_all.deb").exists());
    demo.plain("explain crash-reports")
        .has(&["purgd clean crash-reports"]);
    demo.plain("explain apt-package-files")
        .has(&["purgd clean apt-package-files"]);
}

#[test]
fn every_screen_is_spaced_the_same_and_has_a_hint_only_where_it_helps() {
    let folder = "a-folder-with-a-name-that-is-much-too-long-for-the-column";
    let rules = format!("[[entry]]\npath = '~/{folder}'\nverdict = 'safe'\nname = 'Long'\n");
    let demo = Demo::with_rules(&rules);
    demo.add(&format!("{folder}/a"), 5_000_000);
    // Only pipes have the path whole.
    assert!(demo.plain("scan").text.contains(&format!("~/{folder}\n")));
    let screens = [
        ("scan", "purgd clean"),
        ("explain pip", "purgd clean pip"),
        ("explain old-app", "purgd clean old-app"),
        ("explain documents", "purgd scan ~/Documents"),
        ("explain downloads", "purgd scan ~/Downloads"),
        ("history", ""),
        ("rules", ""),
        ("explain nothing-like-it", "purgd scan"),
        ("clean downloads", ""),
        ("clean --yes", "purgd clean"),
        ("clean", "purgd clean"),
        ("scan", "purgd clean"),
        ("trash", "purgd trash delete"),
        ("history", "purgd trash"),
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
    assert!(trash.contains("  Long "), "{trash}");
}

/// Without the moving signs before it.
fn last_picture(text: &str) -> &str {
    let is_sign = |c: char| SPINNER.iter().any(|sign| sign.starts_with(c));
    text.rsplit(is_sign).next().unwrap()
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
fn history_says_what_was_done_and_when() {
    let mut demo = Demo::with_apps();
    demo.add(".cache/pip/a", 2_000_000);
    demo.add(".npm/_cacache/a", 3_000_000);
    demo.plain("history").has(&["Nothing was cleaned yet.\n"]);
    demo.plain("clean pip npm --yes");
    demo.plain("trash restore npm");
    // Nothing is free yet.
    assert!(!demo.plain("history").text.contains("in total"));
    demo.show("trash delete", Some(100), &[Key::Left, YES]);
    demo.plain("remove clock --yes");
    demo.plain("clean npm --yes");
    let in_total = size(demo.engine.history().unwrap().freed_bytes);
    let shown = demo.plain("history");
    shown.has(&[
        &format!("   Freed {in_total} in total\n"),
        "          Size   What                          When\n",
        "Moved 2 items to Trash        today ",
        "Restored npm cache            today ",
        "Deleted pip cache for good    today ",
        "Removed Clock                 today ",
        "\n3 MB is still in the Trash. Free it with purgd trash\n",
    ]);
    // What was before midnight isn't from today, however short ago it is.
    demo.engine.now = || {
        let now = SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs() as i64;
        now + 23 * 60 * 60
    };
    let age = demo.engine.history().unwrap().runs[0].age;
    assert!(age <= purgd_core::age::Age::Yesterday);
    demo.engine.now = || {
        let now = SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs() as i64;
        now + 9 * 24 * 60 * 60
    };
    assert_eq!(
        demo.plain("history").text.matches("  last week\n").count(),
        5
    );

    let mut history = demo.engine.history().unwrap();
    let run = &mut history.runs[0];
    run.error = Some(Failure::new("The log doesn't say how it ended.", ""));
    let screen = Screen::new(Box::new(Output::default()), 60, true);
    for (is_known, what) in [
        (false, "Not known: npm cache"),
        (true, "Not moved: npm cache"),
    ] {
        history.runs[0].is_known = is_known;
        let lines = crate::history::table(&history.runs[..1], &screen);
        let texts: Vec<_> = lines.iter().map(|line| text_of(line)).collect();
        assert!(texts[1].contains(" last week"), "{texts:?}");
        assert!(
            texts[1].starts_with("    ! ") && texts[1].contains(what),
            "{texts:?}"
        );
        assert_eq!(texts[2].trim_start(), "The log doesn't say how it ended.");
    }
}

#[test]
fn a_scan_has_a_row_for_what_is_in_use() {
    let demo = with_duplicates();
    let hold = |path: &str| Running::holding(&demo.path(path));
    let paths = [".cache/pip/a", ".npm/_cacache/a", "dev/old-app/target/a"];
    let _programs = [paths.map(hold), paths.map(hold)];
    let scan = demo.plain("scan");
    scan.has(&[
        "Safe 2 MB",
        "          9 MB   In use                         Used by\n",
        "          4 MB   │ Rust build output (old-app)  sleep ",
        "~/.npm/_cacache\n",
    ]);
    let at = |text: &str| scan.text.find(text).unwrap();
    assert!(at("Unknown") < at("In use") && at("In use") < at("Duplicates "));

    let quit = "   Quit the program, then press r to scan again\n";
    for columns in [50, 80, 100] {
        let to_it = [Key::Up, Key::Down].map(|key| [key; 20]).concat();
        let to_it = [&to_it[..], &[Key::Up]].concat();
        let keys = [
            SPACE,
            YES,
            Key::Escape,
            Key::Right,
            Key::Down,
            SPACE,
            YES,
            SPACE,
            Key::Escape,
        ];
        let shown = demo.show(
            "scan",
            Some(columns),
            &[&to_it[..], &keys, &[LEAVE]].concat(),
        );
        shown.has(&[
            " ›        9 MB ▶ In use ",
            "!  This can't be ticked. Enter says why.\n",
            "What it is     Things that can go",
            "          9 MB ▼ In use ",
            " ›        4 MB   │ Rust build output (old-app) ",
            quit,
            "In use by sleep",
        ]);
        let last = &shown.text[shown.text.rfind("Size").unwrap()..];
        let ticks = last.matches("[✓]").count();
        assert_eq!(ticks, 2, "{last}");
        assert_eq!(last.contains("Used by"), columns > 62, "{last}");
    }
    // Nothing of it goes, and it is not lost where it was named.
    demo.plain("clean --yes");
    assert!(paths.iter().all(|path| demo.path(path).exists()));
    demo.refuses("clean pip --yes", &["sleep is using it"]);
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
    shown.has(&["●  Safe", "Nothing was moved."]);
    // The line for what c does is empty then.
    let list = &shown.text[shown.text.rfind("q leaves").unwrap()..];
    assert!(!list.contains('┃'), "{}", shown.text);
    assert!(demo.path(".cache/pip/a").exists());
}

/// Safety rule 3, in the list.
#[test]
fn what_needs_a_look_only_goes_with_a_tick() {
    let demo = Demo::new();
    demo.add("dev/api/pyproject.toml", 0);
    demo.add("dev/api/.venv/pyvenv.cfg", 0);
    demo.add("dev/api/.venv/a", 2_000_000);
    // Nothing ticks it but the user, and then without its card.
    demo.refuses("clean ~/dev/api/.venv --yes", &["Needs a look first"]);
    demo.plain("clean --yes");
    assert!(demo.path("dev/api/.venv/a").exists());
    let shown = demo.show("clean ~/dev/api/.venv", Some(100), &[SPACE, CLEAN, YES]);
    shown.has(&["[!]    2 MB", "[✓]    2 MB", "Move 1 item, 2 MB to"]);
    assert!(!shown.text.contains("Why not safe"), "{}", shown.text);
    assert!(!demo.path("dev/api/.venv").exists());
}

/// Safety rule 4.
#[test]
fn programs_that_cannot_be_checked_are_named() {
    let mut demo = Demo::new();
    let said = "purgd can't see which files ";
    demo.engine.open_files = || Ok(OpenFiles::default());
    assert!(!demo.plain("scan -v").text.contains(said));
    demo.engine.open_files = || {
        let mut open = OpenFiles::default();
        open.unchecked.insert("systemd".to_owned());
        Ok(open)
    };
    assert!(!demo.plain("scan").text.contains(said));
    demo.plain("scan -v")
        .has(&[&format!("\n\n   {said}systemd has open.\n")]);
    demo.engine.open_files = || {
        let unchecked = ["(sd-pam)", "ssh-agent", "systemd"]
            .map(str::to_owned)
            .into();
        Ok(OpenFiles {
            unchecked,
            ..OpenFiles::default()
        })
    };
    let all = format!("{said}3 background programs have open: (sd-pam), ssh-agent and systemd.");
    demo.plain("scan -v").has(&[&all]);
    let shown = demo.show("scan -v", Some(100), &[LEAVE]).text;
    assert!(shown.contains(&all), "{shown}");
}

#[test]
fn explain_needs_a_name() {
    let demo = Demo::new();
    let shown = demo.plain("explain");
    assert_eq!(shown.text, "✕  Name an item: purgd explain npm-cache\n");
    assert!(!shown.is_done);
}

#[test]
fn one_folder_has_its_own_list() {
    let demo = Demo::new();
    let shown = demo.plain("scan ~/dev");
    shown.has(&[
        "✓  Scanned ~/dev, 4 MB in ",
        "[!]    4 MB   old-app/target ",
        "purgd clean ~/dev\n",
    ]);
    assert!(!shown.text.contains("npm") && !shown.text.contains("Safe to clean"));
    // An item is itself, and a folder around it is a list.
    demo.show("scan ~/dev", Some(100), &[LEAVE])
        .has(&["   Rust build output, ~/dev/old-app/target\n"]);
    for (words, name) in [
        (
            "clean ~/dev/old-app/target",
            "[!]    4 MB   Rust build output (old-app) ",
        ),
        ("clean ~/dev/old-app", "[!]    4 MB   target "),
    ] {
        demo.show(words, Some(100), &[LEAVE]).has(&[name]);
    }
    // purgd doesn't know what is in there, so it doesn't call that tidy.
    demo.add("Games/world", 2_000_000);
    fs::create_dir(demo.path("Empty")).unwrap();
    let nothing = "✓  Nothing here that purgd can clean.\n";
    demo.plain("scan ~/Empty").has(&[nothing]);
    for words in [
        "scan ~/Games",
        "clean ~/Games --yes",
        "scan ~/Downloads",
        "clean ~/Downloads --yes",
    ] {
        demo.plain(words)
            .has(&["✓  Nothing here that purgd can clean by itself.\n"]);
    }
    demo.refuses("scan ~/nothing", &["Can't look at "]);
    let folder = demo.plain("explain ~/dev");
    folder.has(&["●  Unknown", "A folder that purgd doesn't know."]);
    assert!(
        !folder.text.contains("leaves this alone"),
        "{}",
        folder.text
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
    let old = "\n   From your scan 5 hours ago. r scans again";
    demo.show("clean", Some(100), &[LEAVE]);
    demo.engine.now = || later(59 * 60);
    for words in ["clean", "clean duplicates", "explain pip"] {
        let shown = demo.plain(words);
        assert!(!shown.text.contains("From your scan"), "{}", shown.text);
    }
    demo.engine.now = || later(5 * 60 * 60 + 5);
    demo.plain("clean")
        .has(&["   From your scan 5 hours ago.\n"]);
    let shown = demo.show("clean", Some(100), &[Key::Escape, Key::Char('r'), LEAVE]);
    let (before, after) = shown.text.split_once("⠋  Scanning").unwrap();
    let (question, list) = before.split_once("?  Move ").unwrap();
    assert!(question.contains(old) && list.contains(old), "{before}");
    assert!(!after.contains("From your scan"), "{after}");
    demo.engine.now = || later(10 * 60 * 60 + 5);
    let shown = demo.show("clean -s", Some(100), &[LEAVE]);
    assert!(!shown.text.contains("From your scan"), "{}", shown.text);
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
        demo.add(&format!("{path}/a"), 2_000_000);
    }
    let words = paths.each_ref().map(|path| format!("~/{path}")).join(" ");
    let (clean, restore) = (format!("clean {words}"), format!("trash restore {words}"));
    demo.show(&clean, Some(60), &[YES]).has(&["✓  Moved "]);
    let shown = demo.show(&restore, Some(60), &[]).text;
    let (_, names) = shown.split_once(", 3 items\n").unwrap();
    let all = names.split_whitespace().collect::<Vec<_>>().join(" ");
    let all = all.replace(" and ", ", ");
    // In the order of the seconds that they were moved in.
    let mut names: Vec<_> = all.split(", ").collect();
    names.sort_unstable();
    let [twice @ .., long_one] = &names[..] else {
        panic!("{shown}");
    };
    assert_eq!(twice, ["Twice (a)", "Twice (b)"]);
    assert!(
        long_one.contains('…') && width_of(long_one) <= 40,
        "{shown}"
    );
    // Whole for a script.
    assert!(demo.plain(&format!("{clean} --yes")).is_done);
    demo.plain(&restore).has(&[long]);
}

#[test]
fn what_is_known_but_not_there_is_told_in_one_line() {
    let demo = Demo::new();
    // Also right after it was cleaned.
    assert!(demo.plain("clean npm --yes").is_done);
    for (text, name) in [
        ("npm", "npm cache"),
        ("npm-cache", "npm cache"),
        ("firefox-cache", "Firefox cache"),
        // Several things have this name.
        ("codex", "codex"),
    ] {
        for command in ["explain", "clean"] {
            let shown = demo.plain(&format!("{command} {text}"));
            assert!(!shown.is_done, "{}", shown.text);
            let line = format!("✕  {name}: there is nothing here now.");
            assert_eq!(shown.text.trim(), line, "{command} {text}");
        }
    }
}

/// The last picture of a list, from its titles on.
fn last_list(shown: &Shown) -> &str {
    let titles = shown.text.rfind("  Size").unwrap();
    &shown.text[shown.text[..titles].rfind('\n').unwrap() + 1..]
}

#[test]
fn a_long_list_scrolls_in_the_same_columns() {
    let demo = Demo::with_rules(&rules_for_filled(" with a longer name"));
    demo.fill(|i| 6_000_000 - i * 100_000);
    for columns in [100, 80, 40] {
        let mut titles = BTreeSet::new();
        for downs in [0, 12, 25] {
            let keys = [&vec![Key::Down; downs][..], &[Key::Char('x'); 1]].concat();
            let keys = [&[Key::Escape][..], &keys, &[Key::Interrupt]].concat();
            let shown = demo.show("clean", Some(columns), &keys);
            let picture = last_list(&shown);
            assert!(picture.lines().count() < 24, "{picture}");
            let rows = picture.lines().skip_while(|line| !line.contains("Size"));
            let rows: Vec<_> = rows.skip(1).take_while(|line| line.contains('B')).collect();
            let ends = [rows[0], rows[rows.len() - 1]].map(|row| row.trim_end().chars().last());
            let has_arrow = [ends[0] == Some('↑'), ends[1] == Some('↓')];
            assert_eq!(has_arrow, [downs > 0, downs < 25], "{picture}");
            let arrows = rows.iter().flat_map(|row| row.chars());
            let arrows = arrows.filter(|c| matches!(c, '↑' | '↓')).count();
            assert_eq!(arrows, if downs == 12 { 2 } else { 1 }, "{picture}");
            assert!(picture.contains("\n › "), "{picture}");
            let title = picture.lines().find(|line| line.contains("Size"));
            titles.insert(title.unwrap().trim_end().to_owned());
        }
        assert_eq!(titles.len(), 1, "{titles:?}");
    }
    // All that goes can be seen before the yes.
    let keys = [&[Key::Down; 25][..], &[Key::Interrupt]].concat();
    let shown = demo.show("clean", Some(80), &keys);
    for i in 10..30 {
        shown.has(&[&format!("MB   Item {i}")]);
    }
    let last = shown.text.rsplit("Enter confirms").nth(1).unwrap();
    assert!(last.contains(" ↑\n") && !last.contains(" ↓\n"), "{last}");
    // Where all of it fits, there is no arrow.
    let shown = Demo::new().show("scan", Some(100), &[LEAVE]).text;
    let list = &shown[shown.rfind("Last changed").unwrap()..];
    let rows = &list[..list.find("↑↓ move").unwrap()];
    assert!(!rows.contains(['↑', '↓']), "{shown}");
}

#[test]
fn the_arrows_stay_beside_a_duplicate_in_a_long_path() {
    let demo = Demo::with_rules(&rules_for_filled(""));
    demo.fill(|i| 6_000_000 - i * 100_000);
    let place = "Documents/Projects/University/Second year/Statistics/Homework";
    demo.add(&format!("{place}/film.mp4"), 7_000_000);
    demo.add("Desktop/film.mp4", 7_000_000);
    let keys = [&[Key::Escape][..], &[Key::Down; 12], &[LEAVE]].concat();
    for columns in [61, 80, 100] {
        let shown = demo.show("clean", Some(columns), &keys);
        let picture = last_list(&shown);
        let rows = picture.lines().skip_while(|line| !line.contains("Size"));
        let rows: Vec<_> = rows.skip(1).take_while(|line| line.contains('B')).collect();
        let (first, last) = (rows[0].trim_end(), rows[rows.len() - 1].trim_end());
        assert!(first.ends_with('↑') && last.ends_with('↓'), "{picture}");
        assert_eq!(width_of(first), width_of(last), "{picture}");
    }
}

/// Extensions of VS Code, with two large files and three small ones.
const EXTENSIONS: &str = ".config/Code/CachedExtensionVSIXs";

#[test]
fn an_item_opens_into_all_of_its_parts() {
    let demo = Demo::new();
    for (name, bytes) in [
        ("film.mkv", 9_000_000),
        ("talk.mp4", 5_000_000),
        ("1.png", 20_000),
        ("2.png", 20_000),
        ("3.png", 20_000),
    ] {
        demo.add(&format!("{EXTENSIONS}/{name}"), bytes);
    }
    // Without the film.
    let keys = [Key::Right, Key::Down, SPACE, Key::Up, CLEAN, YES];
    demo.show("scan", Some(100), &keys).has(&[
        "[✓]   14 MB ▶ VS Code downloads ",
        "CachedExtensionVSIXs\n",
        "[✓]    9 MB   │ film.mkv ",
        "[✓]   20 kB   │ 3.png ",
        "[-]   14 MB ▼ VS Code downloads ",
        "CachedExtensionVSIXs, 9 MB stays\n",
        // As one, since purgd knows all of it.
        "         5 MB   VS Code downloads\n",
        "Move 5 items, 12 MB to",
        "✓  Moved 5 items, 12 MB, to the Trash",
    ]);
    let left = fs::read_dir(demo.path(EXTENSIONS)).unwrap();
    let left: Vec<_> = left.map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(left, ["film.mkv"]);
}

/// The sums only have what purgd can move. In one folder the rest has a row without a box.
#[test]
fn what_cannot_be_moved_has_no_box() {
    let kept = "[[entry]]\npath = '~/.npm/_cacache/mine'\nprotect = true\n";
    let demo = Demo::with_rules(kept);
    fs::create_dir_all(demo.path(".npm/_cacache/mine")).unwrap();
    fs::write(demo.path(".npm/_cacache/mine/a"), "").unwrap();
    let locked = demo.path(".cache/yarn/locked");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, Permissions::from_mode(0o000)).unwrap();

    let scan = demo.plain("scan");
    scan.has(&["Safe 3 MB", "[✓]    2 MB   pip cache"]);
    assert!(!scan.text.contains("npm cache") && !scan.text.contains("Yarn cache"));
    // Its card says why, and nothing ticks it.
    let keys = [SPACE, YES, SPACE, Key::Escape, CLEAN, LEAVE];
    let npm = demo.show("scan ~/.npm", Some(100), &keys);
    npm.has(&[
        " ›        3 MB   _cacache ",
        "~/.npm/_cacache, something in it has to stay\n",
        "!  This can't be ticked. Enter says why.\n",
        "Why not",
    ]);
    assert!(!npm.text.contains("Space ticks it") && !npm.text.contains("Move "));
    assert_eq!(demo.json("scan").0["safe"]["items"], 2);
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

/// Safety rule 11: without the rules, what they protect would be shown as Safe.
#[test]
fn a_mistake_in_the_rules_stops_every_look() {
    let demo = Demo::with_rules("[[entry]]\npath = '~/.npm'\nprotect = true\ncolour = 'red'\n");
    for (words, title) in [
        ("scan", "Nothing was looked at"),
        ("scan ~/.npm", "Nothing was looked at"),
        ("explain pip", "Nothing was looked at"),
        ("explain npm", "Nothing was looked at"),
        ("clean --yes", "Nothing was cleaned"),
        ("remove", "Nothing was removed"),
    ] {
        let title = format!("✕  {title}: your rules file has a mistake.\n");
        demo.refuses(words, &[&title, "line 4", "colour = 'red'"]);
        assert!(!demo.plain(words).text.contains("3 MB"), "{words}");
        let (json, is_done) = demo.json(words);
        assert!(!is_done && json["error"].is_string(), "{words}: {json}");
    }
    assert!(demo.path(".npm/_cacache/a").exists());
}

/// Safety rule 3, for the user's own files.
#[test]
fn downloads_opens_and_only_ticked_files_go() {
    let demo = Demo::new();
    fs::write(demo.path("Downloads/letter"), "x").unwrap();
    // No key ticks it, also not from its card.
    for keys in [
        vec![SPACE, SPACE, SPACE],
        vec![YES, SPACE, Key::Escape, SPACE],
        vec![Key::Right, SPACE, Key::Left, SPACE],
    ] {
        // It is the only item, so that nothing else is ticked.
        let keys = [keys, vec![CLEAN, LEAVE]].concat();
        let shown = demo.show("clean downloads", Some(100), &keys);
        shown.has(&[
            "       2 MB ▶ Downloads ",
            "!  This can't be ticked. Enter says why.\n",
            "Nothing was moved.",
        ]);
        assert!(
            !shown.text.contains("[-]") && !shown.text.contains("Move "),
            "{}",
            shown.text
        );
    }
    // What is ticked in it stays ticked.
    let keys = [Key::Right, Key::Down, SPACE, Key::Up, SPACE, CLEAN, LEAVE];
    demo.show("clean downloads", Some(100), &keys).has(&[
        "[-]    2 MB ▼ Downloads",
        "!  This can't be ticked. Enter says why.\n",
        "Move 1 item, 2 MB to",
    ]);
    demo.add("Videos/film", 50_000_000);
    let shown = demo.show("scan", Some(100), &[SORT, SPACE, YES, LEAVE]);
    shown.has(&[
        " ›       50 MB ▶ Videos",
        "!  This can't be ticked. Enter says why.\n",
        "It is one of your main folders, so it always stays.",
    ]);
    assert!(!shown.text.contains("c cleans 5"), "{}", shown.text);
    // Nothing takes it without a tick.
    assert_eq!(demo.json("scan").0["review"]["items"], 1);
    for words in ["clean --yes", "clean ~/Downloads --yes"] {
        assert!(demo.plain(words).is_done, "{words}");
    }
    assert!(!demo.json("clean downloads --yes").1);
    assert!(demo.path("Downloads/a.iso").exists() && demo.path("Downloads/letter").exists());

    // One file, by its name alone. The row of the folder never claims more than that.
    demo.add("Downloads/letter", 1_400_000);
    let keys = [Key::Right, Key::Down, SPACE, CLEAN, YES];
    demo.show("clean downloads", Some(100), &keys).has(&[
        "[!]    2 MB   │ a.iso ",
        "[-]    3 MB ▼ Downloads ",
        "[✓]    2 MB   │ a.iso ",
        "   purgd doesn't know this one, so make sure you check it:\n",
        "\n    !     2 MB   ~/Downloads/a.iso\n\n?  ",
        "Move 1 item, 2 MB to",
        "✓     2 MB   ~/Downloads/a.iso\n",
        "✓  Moved 2 MB, 1 item to the Trash",
        "┃ To free the space, empty the Trash with purgd trash\n",
    ]);
    assert!(!demo.path("Downloads/a.iso").exists() && demo.path("Downloads/letter").exists());
    demo.plain("trash")
        .has(&["~/Downloads/a.iso", "a.iso from Downloads"]);
    // With every file ticked, the folder itself still stays.
    let keys = [Key::Right, Key::Down, SPACE, CLEAN, YES];
    demo.show("clean downloads", Some(100), &keys)
        .has(&["Move 1 item", "1 item to the Trash"]);
    assert_eq!(fs::read_dir(demo.path("Downloads")).unwrap().count(), 0);
}

/// `Games` with two folders and what a file manager hides, next to the caches.
fn games() -> Demo {
    let demo = Demo::new();
    demo.add("Games/World/data/a", 30_000_000);
    demo.add("Games/World/.git/a", 1_000);
    demo.add("Games/Maze/a", 8_000_000);
    demo
}

/// It is for good, so this is about files that nothing brings back.
#[test]
fn deleting_without_names_spares_what_others_put_in_the_trash() {
    let demo = Demo::new();
    let trash = demo.path(".local/share/Trash");
    fs::create_dir_all(trash.join("files")).unwrap();
    fs::create_dir_all(trash.join("info")).unwrap();
    let theirs = trash.join("files/photo");
    fs::write(&theirs, "photo").unwrap();
    let info = "[Trash Info]\nPath=/photos/photo\nDeletionDate=2026-01-01T10:00:00\n";
    fs::write(trash.join("info/photo.trashinfo"), info).unwrap();
    let refused = demo.plain("trash delete");
    let reason = "Nothing that purgd moved is in the Trash.";
    assert!(
        !refused.is_done && refused.text.contains(reason),
        "{}",
        refused.text
    );
    assert!(demo.plain("clean --yes").is_done);
    let listed = demo.plain("trash").text;
    let row = listed.lines().find(|line| line.contains("/photos/photo"));
    assert!(row.unwrap().contains("not moved by purgd"), "{listed}");

    let shown = demo.show("trash delete", Some(100), &[Key::Left, YES]);
    assert!(shown.has(&["Delete 4 items, "]).is_done && !shown.text.contains("photo"));
    assert_eq!(fs::read_to_string(&theirs).unwrap(), "photo");
    assert_eq!(fs::read_dir(trash.join("files")).unwrap().count(), 1);
}

#[test]
fn enter_in_the_trash_shows_a_card_for_each_kind_of_row() {
    let demo = Demo::new();
    demo.add(".config/Code/CachedExtensionVSIXs/large", 9_000_000);
    demo.add("Games/a", 6_000_000);
    let trash = demo.path(".local/share/Trash");
    fs::create_dir_all(trash.join("files")).unwrap();
    fs::create_dir_all(trash.join("info")).unwrap();
    fs::write(trash.join("files/photo"), "photo").unwrap();
    let info = "[Trash Info]\nPath=/photos/photo\nDeletionDate=2020-01-01T10:00:00\n";
    fs::write(trash.join("info/photo.trashinfo"), info).unwrap();
    assert!(demo.plain("clean vs-code-downloads --yes").is_done);
    for words in ["clean old-app", "clean ~/Games"] {
        demo.show(words, Some(100), &[SPACE, CLEAN, YES])
            .has(&["✓  Moved "]);
    }
    let card = |keys: &[Key]| {
        let keys = [&[SORT], keys, &[YES, LEAVE]].concat();
        let shown = demo.show("trash", Some(100), &keys).text;
        shown[shown.rfind("In the Trash").unwrap()..].to_owned()
    };
    let goes = "   r restores it, d deletes it for good, Esc goes back\n";
    let vs_code = card(&[]);
    for text in [
        "\n   What it is     ",
        "\n   Path           ~/.config/Code/CachedExtensionVSIXs\n",
        "\n   Moved          today, by purgd\n",
        goes,
    ] {
        assert!(vs_code.contains(text), "no {text:?} in {vs_code}");
    }
    // Nothing can be done with a part of it alone.
    let inside = card(&[Key::Right, Key::Down]);
    assert!(inside.contains("CachedExtensionVSIXs/large\n"), "{inside}");
    assert!(inside.contains("\n   Esc goes back\n"), "{inside}");
    assert!(
        !inside.contains("restores") && !inside.contains("Moved"),
        "{inside}"
    );
    // purgd only knows its name.
    let unknown = card(&[Key::Down]);
    assert!(
        unknown.contains("~/Games/a\n") && unknown.contains(goes),
        "{unknown}"
    );
    assert!(!unknown.contains("What it is"), "{unknown}");
    // Also known by its name, as the project isn't there any more.
    let build = card(&[Key::Down, Key::Down]);
    assert!(
        build.contains("What Cargo built for this project.\n"),
        "{build}"
    );
    let theirs = card(&[Key::Down, Key::Down, Key::Down]);
    assert!(
        theirs.contains("Path           /photos/photo\n"),
        "{theirs}"
    );
    assert!(theirs.contains(" years ago, not by purgd\n"), "{theirs}");
    assert!(!theirs.contains("What it is"), "{theirs}");
}

#[test]
fn the_card_in_the_trash_is_only_about_its_row_and_asks_before_it_deletes() {
    let demo = Demo::new();
    demo.plain("clean pip npm --yes");
    let (delete, restore) = (Key::Char('d'), Key::Char('r'));
    // npm is ticked, and the card is about pip.
    let to_pip = [SORT, SPACE, Key::Down, YES];
    let keys = [&to_pip[..], &[delete, YES, LEAVE]].concat();
    let shown = demo.show("trash", Some(100), &keys);
    shown.has(&["Delete 1 item, 2 MB for good?", "~/.cache/pip\n"]);
    let last = &shown.text[shown.text.rfind("Moved").unwrap()..];
    // A no goes back to the list, with its tick.
    assert!(last.contains("[✓]    3 MB   npm cache"), "{last}");
    assert_eq!(demo.json("trash").0.as_array().unwrap().len(), 2);
    // Enter goes back too.
    let keys = [&to_pip[..], &[YES, YES, restore]].concat();
    assert!(demo.show("trash", Some(100), &keys).is_done);
    assert!(demo.path(".cache/pip").exists() && !demo.path(".npm/_cacache").exists());
    demo.show("trash", Some(100), &[YES, delete, Key::Left, YES]);
    assert_eq!(demo.json("trash").0, json!([]));
}

/// Each can have work that is nowhere else. It is said before the question is answered, also from
/// a saved scan.
#[test]
fn git_projects_in_build_output_are_named() {
    let demo = Demo::of(Fixture::new());
    demo.add("dev/app/target/.rustc_info.json", 0);
    demo.add("dev/app/target/debug/a", 0);
    demo.add("dev/other/target/.rustc_info.json", 0);
    demo.add("dev/other/target/debug/a", 0);
    let is_silent = |shown: Shown| assert!(!shown.text.contains("git project"), "{}", shown.text);
    is_silent(demo.show("explain ~/dev/app/target", Some(90), &[]));
    is_silent(demo.show(
        "clean ~/dev/app/target",
        Some(90),
        &[SPACE, CLEAN, Key::Escape, LEAVE],
    ));

    demo.add("dev/app/target/checkout/.git/HEAD", 0);
    demo.plain("scan");
    let one = "There is a git project in it: checkout.";
    demo.show("explain ~/dev/app/target", Some(90), &[])
        .has(&[one]);
    demo.show(
        "clean ~/dev/app/target",
        Some(90),
        &[SPACE, CLEAN, Key::Escape, LEAVE],
    )
    .has(&["Trash?", one]);

    demo.add("dev/app/target/deps/b/.git", 0);
    demo.add("dev/app/target/deps/a/.git", 0);
    demo.plain("scan");
    let three = "There are git projects in it: checkout and 2 more.";
    demo.show("explain ~/dev/app/target", Some(90), &[])
        .has(&[three]);
    let both = "clean ~/dev/app/target ~/dev/other/target";
    let three = "There are git projects in them: ~/dev/app/target/checkout and 2 more.";
    demo.show(both, Some(90), &[SPACE, CLEAN, Key::Escape, LEAVE])
        .has(&["Trash?", three]);
}

/// Safety rule 3, for what purgd doesn't know.
#[test]
fn an_unknown_folder_only_goes_with_a_tick_and_ends_the_question() {
    let demo = games();
    for words in [
        "clean --yes",
        "clean ~/Games --yes",
        "clean ~/Games",
        "clean ~/Games --yes --json",
    ] {
        demo.plain(words);
        for part in ["World/data/a", "World/.git/a", "Maze/a"] {
            assert!(demo.path(&format!("Games/{part}")).exists(), "{words}");
        }
    }
    demo.add(".cache/pip/a", 2_000_000);
    demo.plain("scan").has(&["[?]   38 MB   Games"]);
    // Neither a look nor a tick that was taken back.
    for keys in [&[YES, Key::Escape][..], &[SPACE, SPACE]] {
        let keys = [&[SORT], keys, &[CLEAN, LEAVE]].concat();
        let shown = demo.show("scan", Some(100), &keys);
        shown.has(&["[!]   38 MB ▶ Games", "Move 1 item, 2 MB to"]);
    }
    let shown = demo.show("scan", Some(100), &[SORT, SPACE, CLEAN, LEAVE]);
    let text = "          2 MB   pip cache\n\n   \
        purgd doesn't know this one, so make sure you check it:\n    !    38 MB   ~/Games\n\n?  ";
    shown.has(&[text]);
    assert!(!shown.text.contains("▼"), "{}", shown.text);
    let keys = [YES, Key::Escape, SPACE, CLEAN, YES];
    let shown = demo.show("clean ~/Games", Some(100), &keys);
    shown.has(&[
        "What it is     A folder that purgd doesn't know.\n",
        "Hidden inside  .git\n",
        "Work that was never pushed is only here.\n",
        "\n   ~/Games/World\n",
        "Move 1 item, 30 MB to",
        "✓  Moved ~/Games/World, 30 MB, to the Trash",
    ]);
    assert!(demo.path("Games/Maze/a").exists() && !demo.path("Games/World").exists());
}

#[test]
fn a_tick_on_a_folder_is_only_about_the_folder() {
    let demo = games();
    let (down, right) = (Key::Down, Key::Right);
    // What is inside goes along. Without one of them, no other keeps a tick.
    let keys = [SORT, SPACE, right, down, SPACE, CLEAN, LEAVE];
    let shown = demo.show("scan", Some(100), &keys);
    shown.has(&[
        "[✓]   38 MB ▶ Games ",
        "[✓]   30 MB   ▶ World ",
        "c cleans 5 items, 45 MB",
        "Move 4 items, 7 MB to",
    ]);
    let after = &shown.text[shown.text.rfind("[!]   30 MB   ▶ World ").unwrap()..];
    assert!(!after.contains("[✓]    8 MB"), "{after}");
    // Ticked alone and then as a whole, it counts once.
    let keys = [SORT, right, down, SPACE, Key::Up, SPACE];
    let keys = [&keys[..], &[CLEAN, YES]].concat();
    demo.show("scan", Some(100), &keys).has(&[
        "[-]   38 MB ▼ Games ",
        "~/Games, 8 MB stays\n",
        "c cleans 5 items, 45 MB",
        "Move 5 items, 45 MB to",
        "✓  Moved 5 items, 45 MB, to the Trash",
    ]);
    assert!(!demo.path("Games").exists());
}

#[test]
fn s_sorts_and_ticks_stay_and_a_new_list_starts_with_what_is_safe() {
    let demo = games();
    let (largest, safest) = ("Size ↓ Item ", "Item, safest first ");
    // The row that the user is on, below these titles.
    let first = |shown: &Shown, titles: &str| {
        let text = &shown.text[shown.text.rfind(titles).unwrap()..];
        let row = text.lines().find(|line| line.starts_with(" › "));
        row.unwrap()[5..].trim_end().to_owned()
    };
    let keys = [SORT, SPACE, Key::Down, SORT, SORT, SORT, LEAVE];
    let shown = demo.show("scan", Some(100), &keys);
    assert!(first(&shown, safest).contains("[✓]    6 MB ▶ Package caches"));
    // Back at the largest, which is still ticked.
    assert!(first(&shown, largest).contains("[✓]   38 MB ▶ Games"));
    shown.has(&["Last changed ↓"]);

    for (words, keys) in [("scan", &[LEAVE][..]), ("clean", &[Key::Escape, LEAVE])] {
        let shown = demo.show(words, Some(100), keys);
        assert!(first(&shown, safest).contains("Package caches"), "{words}");
        assert!(!shown.text.contains(largest), "{}", shown.text);
    }
    demo.show("scan", Some(40), &[SORT, SORT, LEAVE])
        .has(&["Item, oldest first"]);
}

#[test]
fn a_folder_in_the_trash_opens_only_to_look_and_s_sorts_it() {
    let mut demo = Demo::with_rules(&rules_for_filled(""));
    demo.add(".config/Code/CachedExtensionVSIXs/large", 3_000_000);
    demo.add(".config/Code/CachedExtensionVSIXs/small", 5_000);
    assert!(demo.plain("clean --yes vs-code-downloads").is_done);
    demo.add("f11/a", 1_000_000);
    demo.engine.now = || SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs() as i64;
    assert!(demo.plain("clean --yes f11").is_done);
    // VS Code is the largest, so it is the first after s.
    let shown = demo.show(
        "trash",
        Some(100),
        &[SORT, Key::Right, Key::Down, SPACE, LEAVE],
    );
    shown.has(&["Moved ↓", "Size ↓", "[ ]    3 MB ▶ VS Code downloads "]);
    let last = &shown.text[shown.text.rfind("Size ↓").unwrap()..];
    for part in [
        "   [ ]    3 MB ▼ VS Code downloads ",
        " ›        3 MB   │ large ",
        "          8 kB   │ small ",
        "   ~/.config/Code/CachedExtensionVSIXs/large\n",
        "→ opens, Space ticks, Enter explains, r restores, d deletes for good, s sorts, q leaves",
    ] {
        assert!(last.contains(part), "no {part:?} in {last}");
    }
    // A scan doesn't open this one, so the Trash doesn't either.
    assert!(last.contains("  Item 11 ") && !last.contains("▶"), "{last}");
    // Nothing in it can be ticked, so there is nothing to restore.
    assert!(!last.contains("[✓]") && !last.contains('┃'), "{last}");
    // From inside it closes too, and then a tick is for all of it.
    demo.show("trash", Some(100), &[Key::Char('d'), LEAVE])
        .has(&["!  Tick something first, with Space.\n"]);
    let keys = [SORT, Key::Right, Key::Down, Key::Left, SPACE, LEAVE];
    demo.show("trash", Some(100), &keys).has(&[
        " › [✓]    3 MB ▶ VS Code downloads ",
        "┃ r restores or d deletes 1 item, 3 MB",
    ]);
}

/// The last row of a scan and of a clean. It opens, but no key ticks it or anything in it.
#[test]
fn what_apps_keep_is_one_row_that_opens() {
    let mut demo = Demo::with_apps();
    demo.fixture = demo
        .fixture
        .with_package("some-app", "", &["/usr/bin/some-app"])
        .with_entry("some", "Name=Some App\nExec=/usr/bin/some-app");
    demo.add(".config/some-app/a", 40_000_000);
    demo.add(".ssh/key", 3_000_000);
    demo.add(".cache/pip/a", 2_000_000);
    demo.plain("scan").has(&[
        "         49 MB   Kept by your apps\n",
        "         40 MB   │ Some App                    purgd remove some-app ",
        "          9 MB   │ Slack                       purgd remove slack ",
        "What Slack keeps in ~/.cache/slack and ~/.config/Slack\n",
    ]);
    assert!(!demo.plain("scan").text.contains("SSH keys"));
    assert!(!demo.json("scan").0.to_string().contains("/.ssh/"));
    let (down, right) = (Key::Down, Key::Right);
    for (words, start) in [("scan", &[][..]), ("clean", &[Key::Escape])] {
        let to_it = [start, &[down; 9], &[SPACE, right, down, SPACE, YES]].concat();
        let keys = [&to_it[..], &[SPACE, Key::Escape, down, LEAVE]].concat();
        let shown = demo.show(words, Some(100), &keys);
        shown.has(&[
            " ›       49 MB ▶ Kept by your apps ",
            " ›       49 MB ▼ Kept by your apps ",
            " ›       40 MB   │ Some App ",
            "   ~/.config/some-app\n",
            "!  This can't be ticked. Enter says why.\n",
            "    Some App   ●  Kept ",
            "Why not        It goes with Some App itself: purgd remove some-app.",
            " ›        9 MB   │ Slack ",
        ]);
        assert!(!shown.text.contains("Space ticks it") && !shown.text.contains("[-]"));
    }
    // In one folder everything has its own row.
    assert!(!demo.plain("scan ~/.config").text.contains("Kept by"));
}

/// Of the last list, the rows with what is before their names.
fn rows_of(shown: &Shown) -> Vec<String> {
    let list = &shown.text[shown.text.rfind("Last changed").unwrap()..];
    let rows = list.lines().skip(1).take_while(|line| line.contains('B'));
    let row = |line: &str| {
        let text = line.chars().skip(3).take(33).collect::<String>();
        text.trim_end().to_owned()
    };
    rows.map(row).collect()
}

#[test]
fn only_one_folder_is_open_next_to_those_that_it_is_in() {
    let demo = games();
    let (down, right) = (Key::Down, Key::Right);
    let nested = [right, down, right];
    let rows = |keys: &[Key]| {
        let keys = [&[SORT], keys, &[LEAVE]].concat();
        rows_of(&demo.show("scan", Some(100), &keys))
    };
    let open = rows(&nested);
    assert_eq!(open[0], "[!]   38 MB ▼ Games", "{open:#?}");
    assert_eq!(open[1], "[!]   30 MB   ▼ World", "{open:#?}");
    assert_eq!(open[2], "[!]   30 MB   │ ▶ data", "{open:#?}");
    // Another one in Games closes World.
    let open = rows(&[&nested[..], &[down, down, down, right]].concat());
    assert_eq!(open[1], "[!]   30 MB   ▶ World", "{open:#?}");
    assert_eq!(open[2], "[!]    8 MB   ▼ Maze", "{open:#?}");
    // One next to Games closes that too, and a tick in it stays. The user is on the one that opened.
    let tick = [right, down, SPACE, down, down, right];
    let open = rows(&tick);
    assert_eq!(open[0], "[-]   38 MB ▶ Games", "{open:#?}");
    assert_eq!(open[1], "       9 MB ▼ Documents", "{open:#?}");
    let closed = open.iter().filter(|row| row.contains('▼')).count();
    assert_eq!(closed, 1, "{open:#?}");
}

/// The card of whatever can't be ticked says why.
#[test]
fn what_can_never_be_ticked_says_why() {
    let now = SystemTime::now();
    let mut fixture = Fixture::new();
    for path in [
        "usr/lib/a",
        "srv/data/a",
        "var/lib/snapd/snaps/firefox_12.snap",
        "me/Documents/a",
        "me/Downloads/a",
        "me/mine/a",
        "me/outer/mine/a",
        "me/.rustup/toolchains/stable/a",
        "me/.config/some-app/a",
        "me/.local/share/other-app/a",
        "me/.ssh/a",
    ] {
        fixture = fixture.file(path, 5_000_000, now);
    }
    fixture = fixture.symlink("snap/firefox/current", "15");
    let rules = "[[entry]]\npath = '~/mine'\nprotect = true\n
        [[entry]]\npath = '~/outer/mine'\nprotect = true\n";
    fs::create_dir_all(fixture.root().join("me/.config/purgd")).unwrap();
    fs::write(fixture.root().join("me/.config/purgd/rules.toml"), rules).unwrap();
    let demo = Demo::of(fixture);
    let found = demo.engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let mut groups = BTreeSet::new();
    for item in &report.items {
        if item.cannot_move.is_none() && item.finding.clean == Some(Clean::Trash) {
            continue;
        }
        let why = found.explain(item, &|_| {}).unwrap().why_not;
        let why = why.unwrap_or_default();
        assert!(why.ends_with('.') && why.len() > 20, "{}: {why:?}", item.id);
        groups.insert(format!("{:?}", item.group));
    }
    assert_eq!(
        groups.into_iter().collect::<Vec<_>>(),
        ["Kept", "System", "Unknown"]
    );
}

/// In a folder that is named, what an app keeps has a row, but nothing in it can be ticked.
#[test]
fn data_of_an_app_is_locked_at_any_depth() {
    let demo = Demo::new();
    demo.add(".config/some-app/deep/a", 40_000_000);
    let (down, right) = (Key::Down, Key::Right);
    let keys = [right, down, SPACE, right, SPACE, YES, SPACE, Key::Escape];
    let keys = [&keys[..], &[Key::Up, YES, SPACE, Key::Escape, CLEAN, LEAVE]].concat();
    let shown = demo.show("scan ~/.config", Some(100), &keys);
    shown.has(&[
        "~/.config/some-app, it belongs to an app\n",
        " ›       40 MB ▼ some-app ",
        " ›       40 MB   ▶ deep ",
        "It belongs to an app, and purgd can't tell what breaks.",
    ]);
    assert!(!shown.text.contains("Space ticks it") && !shown.text.contains("Move "));
    // It is in no sum that the user could decide about.
    let unknown = demo.json("scan").0["unknown"]["bytes"].as_u64().unwrap();
    assert!(unknown < 12_000_000, "{unknown}");
}

#[test]
fn names_with_codes_never_reach_the_terminal() {
    let demo = Demo::new();
    let name = "Bad\u{1b}[2J\u{202e}\nname";
    demo.add(&format!("Games/{name}/a"), 30_000_000);
    let keys = [SORT, Key::Right, Key::Down, YES, SPACE, CLEAN, YES];
    let shown = demo.show("scan", Some(100), &keys);
    shown.has(&[
        "    Bad?[2J??name",
        "~/Games/Bad?[2J??name",
        "Games/Bad?[2J??name\n",
    ]);
    assert!(!shown.text.contains('\u{202e}') && !demo.path("Games").join(name).exists());
}

/// Two projects are called by their names in the question too.
#[test]
fn equal_names_are_told_apart_before_the_yes() {
    let demo = Demo::new();
    demo.add("dev/new-app/Cargo.toml", 10);
    demo.add("dev/new-app/target/a", 5_000_000);
    let keys = [SPACE, CLEAN, LEAVE];
    demo.show("clean new-app old-app", Some(100), &keys).has(&[
        "5 MB   Rust build output (new-app)\n",
        "4 MB   Rust build output (old-app)\n",
    ]);
}

/// One project can have two build folders, so its name alone says too little.
#[test]
fn a_suggested_command_works_as_it_stands() {
    let demo = Demo::of(Fixture::new().dir("me/dev/harbor/.git"));
    for folder in ["dev/harbor/target", "dev/harbor/inner/target"] {
        demo.add(&format!("{folder}/.rustc_info.json"), 0);
        demo.add(&format!("{folder}/a"), 2_000_000);
    }
    demo.plain("scan");
    demo.refuses("explain harbor", &["can mean 2 things"]);
    for folder in ["dev/harbor/target", "dev/harbor/inner/target"] {
        // A shell puts the home in the place of `~`.
        let path = demo.path(folder).display().to_string();
        let explain = demo.plain(&format!("explain {path}"));
        explain.has(&[&format!("with purgd clean ~/{folder}\n")]);
        let clean = demo.plain(&format!("clean ~/{folder} --yes"));
        clean.has(&[&format!("Needs a look first: purgd explain ~/{folder}")]);
        let keys = [SPACE, CLEAN, YES];
        demo.show(&format!("clean ~/{folder}"), Some(100), &keys);
        assert!(!demo.path(folder).exists());
    }
}

/// Ctrl+C during the check changes nothing.
#[test]
fn a_check_that_is_stopped_asks_nothing() {
    let demo = games();
    let found = demo.engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let all: std::collections::HashSet<_> = report
        .in_group(purgd_core::engine::Group::Safe)
        .into_iter()
        .collect();
    demo.engine.stop.store(true, Ordering::Relaxed);
    assert_eq!(found.plan(&all, true).unwrap().ready().count(), 0);
}

#[test]
fn remove_shows_all_of_an_app_and_asks_once() {
    let demo = Demo::with_apps();
    // Nothing goes without a yes.
    let cancel = [Key::Right, Key::Right, YES];
    for keys in [&[LEAVE][..], &cancel, &[Key::Escape, CLEAN, LEAVE]] {
        demo.show("remove slack", Some(90), keys).has(&[
            "   Slack  9 MB  Installed with apt.\n\n        317 kB   Slack\n",
            "\n          6 MB   Slack settings and data  kept\n",
            "\n          3 MB   Slack cache              kept\n\n",
            "?  Remove Slack, 317 kB, and keep its data?\n   The app can't be restored",
            "\n  [ Keep its data ]    Remove everything      Cancel",
            "Nothing was removed.",
        ]);
    }
    for keys in [&[Key::Escape, LEAVE][..], &[Key::Escape, CLEAN, LEAVE]] {
        demo.show("remove slack", Some(90), keys).has(&[
            "[✓]  317 kB   The app itself ",
            "[!]    6 MB ▶ Slack settings and data ",
            "slack-desktop from apt, nothing else needs it",
            "┃ c removes 1 item, 317 kB",
            "Nothing was removed.",
        ]);
    }
    demo.refuses(
        "remove slack",
        &["[✓]  317 kB   The app itself", "Add --yes"],
    );
    demo.refuses("remove slac", &["There is no app called slac"]);
    demo.refuses("remove --yes", &["needs the name of an app"]);
    assert!(!demo.fixture.root().join("removed").exists());

    let cache = [Key::Escape, Key::Down, Key::Down, SPACE, CLEAN, YES];
    let shown = demo.show("remove slack", Some(90), &cache);
    shown.has(&[
        "?  Remove Slack, 3 MB?\n   Its files go to the Trash. The app can't be restored, but",
        "Slack cache\n",
        "✓  Removed Slack, 3 MB\n   Its other files stayed, 6 MB. To delete them: purgd remove\n",
        "purgd trash",
    ]);
    assert!(shown.is_done && !demo.path(".cache/slack").exists());
    assert!(demo.path(".config/Slack/storage").exists());
    demo.plain("history").has(&["Removed Slack "]);
    demo.plain("remove").has(&[
        "✓  Slack is gone, but left 6 MB\n",
        "Slack settings and data",
    ]);
    // The card says what is true now. The path is only there if it is one.
    demo.show("remove", Some(90), &[YES, LEAVE]).has(&[
        "What Slack left. slack-desktop from apt was removed already.",
        "It goes to the Trash, and you can restore it from there.",
        "~/.config/Slack\n",
    ]);
    demo.add(".cache/slack/a", 3_000_000);
    let shown = demo.show("remove", Some(90), &[YES, LEAVE]);
    assert!(!shown.text.contains("Path "), "{}", shown.text);
}

/// An app that a script put in the system, and one in the home.
#[test]
fn an_app_without_a_package_tool_is_removed() {
    let demo = Demo::of(Fixture::new().with_apps().with_script_app());
    let shown = demo.show("remove vicinae", Some(90), &[LEAVE]);
    shown.has(&[
        "Vicinae  7 MB  Installed without a package tool i",
        "/usr/local/lib/vicinae.\n",
        "password, for good",
    ]);
    assert!(demo.plain("remove vicinae --yes").is_done);
    assert!(!demo.fixture.root().join("usr/local/lib/vicinae").exists());
    assert!(demo.path(".config/vicinae").exists());

    let fixture = Fixture::new().with_apps();
    let program = fixture.root().join("me/.local/zed.app/bin/zed");
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=Zed\nExec={}\n",
        program.display()
    );
    let fixture = fixture
        .file("me/.local/zed.app/bin/zed", 5_000_000, SystemTime::now())
        .text("me/.local/share/applications/zed.desktop", &entry)
        .symlink("me/.local/bin/zed", &program);
    let demo = Demo::of(fixture);
    let removed = demo.plain("remove zed --yes");
    removed.has(&["The link ~/.local/bin/zed leads nowhere now.\n"]);
    assert!(removed.is_done && !demo.path(".local/zed.app").exists());
}

#[test]
fn a_list_without_a_terminal_says_that_an_app_runs() {
    let fixture = Fixture::new().with_apps().with_script_app();
    let shell = fs::read("/bin/sh").unwrap();
    let programs = [
        "me/Applications/Cider.AppImage",
        "usr/bin/slack",
        "usr/local/lib/vicinae/usr/bin/vicinae",
    ];
    let programs = programs.map(|path| fixture.root().join(path));
    fs::create_dir_all(programs[0].parent().unwrap()).unwrap();
    for program in &programs {
        fs::write(program, &shell).unwrap();
        fs::set_permissions(program, Permissions::from_mode(0o755)).unwrap();
    }
    let mut image = shell.clone();
    image[8..11].copy_from_slice(b"AI\x02");
    fs::write(&programs[0], image).unwrap();
    let demo = Demo::of(fixture);
    let running = programs.each_ref().map(|program| {
        let mut command = Command::new(program);
        let command = command.args(["-c", "read line"]).stdin(Stdio::piped());
        Running(start(command).unwrap())
    });
    let names = [
        ("cider", "Cider.AppImage"),
        ("slack", "slack"),
        ("vicinae", "vicinae"),
    ];
    for (app, program) in names {
        let shown = demo.plain(&format!("remove {app}"));
        shown.has(&[&format!("In use by {program}")]);
        assert!(!shown.text.contains("[✓]"), "{}", shown.text);
    }
    // Of several, only the others have a tick.
    let both = demo.plain("remove slack clock");
    let rows = both.text.lines().filter(|line| line.contains("Slack"));
    let rows: Vec<_> = rows.collect();
    assert!(
        !rows.is_empty() && rows.iter().all(|row| !row.contains("[✓]")),
        "{}",
        both.text
    );
    both.has(&["In use by slack", "[✓]", "Clock"]);
    drop(running);
    for (app, _) in names {
        let shown = demo.plain(&format!("remove {app}"));
        shown.has(&["[✓]"]);
        assert!(!shown.text.contains("In use by"), "{}", shown.text);
    }
}

/// Names get shorter before a command goes.
#[test]
fn a_long_command_is_there_at_80_columns() {
    let name = "A Program With A Name That Is Much Too Long";
    let package = "a-long-program-name";
    let mut demo = Demo::with_apps();
    demo.fixture = demo
        .fixture
        .with_package("libreoffice", "", &["/usr/bin/office"])
        .with_entry(
            "libreoffice",
            "Name=LibreOffice
Exec=/usr/bin/office",
        )
        .with_package(package, "", &["/usr/bin/other"])
        .with_entry(
            "a",
            &format!(
                "Name={name}
Exec=/usr/bin/other"
            ),
        );
    demo.add(".npm/_cacache/a", 3_000_000);
    demo.add(".config/libreoffice/a", 20_000_000);
    demo.add(&format!(".config/{package}/a"), 10_000_000);
    // The short ones also in a narrow window.
    let keys = [Key::Down, Key::Right, LEAVE];
    demo.show("scan", Some(60), &keys)
        .has(&[" purgd remove libreoffice"]);
    for columns in [80, 90, 120, 160] {
        let shown = demo.show("scan", Some(columns), &keys);
        shown.has(&[
            " purgd remove libreoffice ",
            " purgd remove a-long-program-name",
        ]);
        assert!(
            shown
                .text
                .lines()
                .all(|line| line.chars().count() <= columns)
        );
    }
}

/// Safety rule 3: the question says what is in the profile of a browser, and `--yes` keeps it.
#[test]
fn a_browser_profile_only_goes_with_a_yes_to_what_is_in_it() {
    let secret = ".config/net.imput.helium/Default/Login Data";
    let browser = || {
        let mut demo = Demo::with_apps();
        demo.fixture = demo
            .fixture
            .with_package("helium-bin", "", &["/usr/bin/helium"])
            .with_entry("helium", "Name=Helium\nExec=/usr/bin/helium");
        demo.add(secret, 4_000_000);
        demo
    };
    let warning = "Its files go to the Trash, with bookmarks and saved passwords.";
    let demo = browser();
    let shown = demo.show("remove helium", Some(90), &[LEAVE]);
    shown.has(&["          4 MB   Helium profile  kept\n"]);
    assert!(!shown.text.contains(warning) && !shown.text.contains("Login Data"));
    demo.plain("remove helium --yes");
    assert!(demo.path(secret).exists());
    // What it left, later.
    demo.show("remove", Some(90), &[SPACE, CLEAN, LEAVE])
        .has(&["Helium profile", "With bookmarks and saved passwords."]);
    assert!(demo.path(secret).exists());

    let demo = browser();
    let shown = demo.show("remove helium", Some(90), &[Key::Right, YES]);
    shown.has(&["   Helium profile\n", warning]);
    assert!(shown.is_done && !demo.path(secret).exists());
    let shown = demo.show("trash", Some(90), &[Key::Right, YES, LEAVE]);
    shown.has(&["Helium profile"]);
    assert!(!shown.text.contains("Login Data"), "{}", shown.text);
}

/// Safety rule 3: what needs a look only goes with the button that says so.
#[test]
fn the_question_can_keep_the_data_of_an_app() {
    let both = [".config/Slack/storage", ".cache/slack"];
    for (keys, stays, text) in [
        (
            &[YES][..],
            true,
            "✓  Removed Slack, 317 kB\n   Its other files stayed, 9 MB.",
        ),
        (&[Key::Right, YES], false, "✓  Removed Slack, 9 MB\n"),
    ] {
        let demo = Demo::with_apps();
        let shown = demo.show("remove slack", Some(60), keys);
        assert!(shown.has(&[text]).is_done);
        assert!(both.iter().all(|path| demo.path(path).exists() == stays));
    }
    let demo = Demo::with_apps();
    demo.show("remove slack clock", Some(90), &[YES])
        .has(&["and keep their data?", "✓  Removed Slack and Clock, "]);
    assert!(both.iter().all(|path| demo.path(path).exists()));

    // What has to stay says why, and "everything" leaves it.
    let rules = "[[entry]]\npath = '~/.config/Slack/mine'\nprotect = true\n";
    let protected = || {
        let fixture = Fixture::new().with_apps();
        let demo = Demo::of(fixture.text("me/.config/purgd/rules.toml", rules));
        demo.add(".config/Slack/mine/a", 1);
        demo
    };
    let demo = protected();
    let shown = demo.show("remove slack", Some(200), &[Key::Right, YES]);
    let why = "!  ~/.config/Slack stays. Can't be cleaned as a whole, \
        because this has to stay:\n   ~/.config/Slack/mine\n";
    shown.has(&[why, "Remove Slack and everything, 3 MB?"]);
    assert!(shown.is_done && demo.path(both[0]).exists() && !demo.path(both[1]).exists());
    // With nothing left to choose, it is the usual question.
    let demo = protected();
    fs::remove_dir_all(demo.path(".cache/slack")).unwrap();
    let shown = demo.show("remove slack", Some(200), &[YES]);
    shown.has(&[why, "?  Remove Slack, 317 kB?"]);
    assert!(shown.is_done && !shown.text.contains("Keep its data"));

    let demo = Demo::with_apps();
    let _running = Running::holding(&demo.path(".config/Slack/storage"));
    let shown = demo.show("remove slack", Some(200), &[Key::Right, YES]);
    shown.has(&["!  ~/.config/Slack stays. ", "Slack and everything, 3 MB?"]);
    assert!(demo.path(both[0]).exists() && !demo.path(both[1]).exists());
}

/// The rows say what happens to them with the button that the user is on.
#[test]
fn the_question_follows_the_button_and_nothing_jumps() {
    let demo = Demo::with_apps();
    for columns in [40, 60, 80, 90] {
        let ask = |keys: &[Key]| {
            let shown = demo.show("remove slack", Some(columns), keys);
            shown.text[shown.text.rfind("        317 kB").unwrap()..].to_owned()
        };
        let kept = ask(&[Key::Right, Key::Left, LEAVE]);
        let all = ask(&[Key::Right, LEAVE]);
        let button = |text: &str| {
            text.lines()
                .position(|line| line.contains("Keep its data "))
        };
        assert_eq!(button(&kept), button(&all), "{kept}{all}");
        assert!(
            kept.contains("and keep its") && !kept.contains("!  "),
            "{kept}"
        );
        assert_eq!(all.matches("    !     ").count(), 2, "{all}");
        assert!(
            !all.contains("kept") && all.contains("Its files go"),
            "{all}"
        );
    }
}

#[test]
fn what_apps_left_is_named_with_its_size() {
    let demo = Demo::with_apps();
    demo.plain("remove")
        .has(&["✓  Found nothing from removed apps\n"]);
    demo.plain("remove slack clock --yes");
    demo.add(".var/app/org.example.Clock/data/a", 2_000_000);
    let shown = demo.show("remove", Some(90), &[SPACE, CLEAN, YES]);
    shown.has(&[
        "✓  2 removed apps left 1",
        "   Removed, but these files stayed\n",
        "┃ To free the space, empty the Trash with purgd trash",
    ]);
    assert!(!shown.text.contains("Last changed"), "{}", shown.text);
}

/// Safety rule 3: what an app left is ticked at once, but not what has to stay.
#[test]
fn a_tick_on_an_app_is_for_all_that_can_go() {
    let kept = |name| format!("[[entry]]\npath = '~/.config/Slack/{name}'\nprotect = true\n");
    // A folder, a small file, and one that isn't there.
    for (rules, ticked) in [(kept("mine"), 1), (kept("mine/a"), 1), (kept("yours"), 2)] {
        let demo = Demo::with_apps();
        demo.plain("remove slack --yes");
        demo.add(".config/Slack/mine/a", 1);
        fs::create_dir_all(demo.path(".config/purgd")).unwrap();
        fs::write(demo.path(".config/purgd/rules.toml"), rules).unwrap();
        let demo = Demo::of(demo.fixture);
        let shown = demo.show("remove", Some(90), &[SPACE, SPACE, SPACE, CLEAN, YES]);
        shown.has(&[&format!("c cleans {ticked} item"), "▶ Slack", "Trash?"]);
        assert!(!shown.text.contains("▼"), "{}", shown.text);
        assert!(!demo.path(".cache/slack").exists());
        assert_eq!(demo.path(".config/Slack").exists(), ticked == 1);
    }
}

#[test]
fn an_app_image_is_moved_and_not_removed_with_a_tool() {
    let start = "\x7fELF\x02\x01\x01\0AI\x02";
    let fixture = Fixture::new().with_apps();
    let fixture = fixture.text("me/Applications/Cider.AppImage", start);
    let demo = Demo::of(fixture);
    let shown = demo.show("remove cider", Some(90), &[YES]);
    shown.has(&[
        "  An AppImage.",
        "4 kB   Cider\n",
        "to the Trash?",
        "✓  Moved ",
    ]);
    assert!(shown.is_done && !demo.path("Applications/Cider.AppImage").exists());
    demo.plain("trash").has(&["Cider"]);
}

#[test]
fn remove_with_yes_takes_only_the_named_apps() {
    let demo = Demo::with_apps();
    let (removed, is_done) = demo.json("remove slack clock --yes");
    assert!(is_done && removed["moved"] == json!([]), "{removed}");
    assert_eq!(removed["removed"].as_array().unwrap().len(), 2);
    let expected = json!({
        "name": "Clock", "tool": "flatpak", "package": "org.example.Clock", "version": "",
    });
    assert!(
        removed["removed"]
            .to_string()
            .contains(&expected.to_string()),
        "{removed}"
    );
    assert!(demo.path(".config/Slack/storage").exists());

    let with_plugin = |yes: &str| {
        let fixture = Fixture::new().with_apps();
        let fixture = fixture.with_package("plugin", "", &["/a"]);
        let fixture = fixture.text("apt-says", "Remv plugin [1.0]\n");
        let demo = Demo::of(fixture);
        demo.refuses(yes, &["Nothing was removed: plugin would go too."]);
        let root = demo.fixture.root();
        assert!(!root.join("removed").exists() && root.join("var/lib/flatpak/app").exists());
        demo.refuses(
            "remove slack",
            &["!  slack-desktop from apt, these go too: plugin"],
        );
        // The question names it.
        let shown = demo.show("remove slack", Some(90), &[LEAVE]);
        shown.has(&["635 kB   Slack, plugin\n"]);
    };
    with_plugin("remove clock slack --yes");

    let demo = Demo::with_apps();
    fs::write(demo.fixture.root().join("dpkg-fails"), "").unwrap();
    let why = "Slack left as is. apt couldn't remove Slack. the disk is full. \
        See all of it: sudo apt remove slack-desktop";
    demo.refuses("remove slack --yes", &["Slack stayed.", why]);

    let demo = Demo::with_apps();
    let _running = Running::holding(&demo.fixture.root().join("usr/bin/slack"));
    demo.refuses("remove slack --yes", &["Slack stays."]);
}

#[test]
fn the_question_says_that_a_snap_loses_its_data() {
    let snap = || {
        Fixture::new()
            .with_apps()
            .with_snap("notes", "Notes", "strict")
    };
    let with_data = Demo::of(snap());
    with_data.add("snap/notes/common/a", 6_000_000);
    let why = "Notes stays: its data would go too, 6 MB.";
    with_data.refuses("remove notes --yes", &[why, "purgd remove snap:notes"]);
    with_data.refuses(
        "remove notes",
        &["notes from Snap", "its data goes too, 6 MB"],
    );
    with_data.show("remove notes", Some(200), &[YES]).has(&[
        "Its data goes too, 6 MB, for everyone on this computer, and can't be restored.",
        "✓  Removed Notes, 9 MB",
        "snap kept a copy of the data of Notes. To get it back: sudo snap restore 7",
    ]);
    // What only root can read is data too, and no size is all of it then.
    let locked = |fixture: Fixture| Demo::of(fixture.unreadable_dir("var/snap/notes/common"));
    let unseen = locked(snap());
    unseen.refuses(
        "remove notes --yes",
        &["Notes stays: its data would go too."],
    );
    unseen.add("snap/notes/common/a", 6_000_000);
    let question = "Its data goes too, at least 6 MB, for everyone";
    unseen
        .show("remove notes", Some(200), &[LEAVE])
        .has(&[question]);
    unseen.refuses("remove notes", &["its data goes too, at least 6 MB"]);

    let people = "you:x:1001:1001::/people/you:/bin/sh\n";
    let with_others = Demo::of(snap().text("etc/passwd", people).dir("people/you"));
    with_others.refuses("remove notes --yes", &["other people on this computer"]);
    assert!(Demo::of(snap()).plain("remove notes --yes").is_done);
}

#[test]
fn a_name_that_fits_several_apps_ticks_none() {
    let fixture = Fixture::new().with_apps();
    let fixture = fixture
        .with_package("clock-app", "", &["/usr/bin/clock"])
        .with_entry("clock", "Name=Clock\nExec=clock");
    let demo = Demo::of(fixture);
    let both = "apt:clock-app, flatpak:org.example.Clock";
    demo.refuses("remove clock", &[both, "purgd remove apt:clock-app"]);
    demo.refuses("remove clock --yes", &[both]);
    let shown = demo.show("remove clock", Some(90), &[LEAVE]);
    shown.has(&["Tick the one that you mean."]);
    assert!(!shown.text.contains("[✓]") && !shown.text.contains("c removes"));
    assert!(demo.plain("remove flatpak:org.example.clock --yes").is_done);
    assert!(!demo.fixture.root().join("removed").exists());
}

#[test]
fn a_new_version_is_told_below_the_hint() {
    let release = "https://github.com/purgdhq/purgd/releases/tag/v99.0.1";
    let fixture = Fixture::new().with_tool("curl").text("release", release);
    let demo = Demo::of(fixture);
    demo.add(".npm/_cacache/a", 3_000_000);
    demo.engine.look_for_update().unwrap();
    let version = demo.engine.news().unwrap();
    let output = Output::default();
    let mut screen = Screen::new(Box::new(output.clone()), 80, true);
    obey(
        &crate::Command::Scan { folder: None },
        &demo.engine,
        &mut screen,
    )
    .unwrap();
    update::tell(version, &mut screen);
    let text = without_codes(&String::from_utf8(output.0.take()).unwrap());
    let current = env!("CARGO_PKG_VERSION");
    let last = format!(
        "┃ You can free 3 MB with purgd clean\n\n\
         A new purgd is out: {current} → 99.0.1\nTo update, run: purgd update\n"
    );
    assert!(text.ends_with(&last), "{text}");
}

#[test]
fn purgd_only_looks_for_a_new_version_for_a_person() {
    // Never as root.
    let is_user = !rustix::process::geteuid().is_root();
    let is_looking = |is_fancy, words: &str, variable: &str| {
        let mut screen = Screen::new(Box::new(io::sink()), 80, is_fancy);
        let words = ["purgd", "scan"]
            .into_iter()
            .chain(words.split_whitespace());
        screen.options = Cli::try_parse_from(words).unwrap().options;
        update::may_look(&screen, |name| (name == variable).then(|| "1".into()))
    };
    assert_eq!(is_looking(true, "", ""), is_user);
    assert!(!is_looking(false, "", ""));
    for words in ["--json", "-q"] {
        assert!(!is_looking(true, words, ""));
    }
    for variable in ["CI", update::OFF] {
        assert!(!is_looking(true, "", variable));
    }
    let help = crate::HELP;
    assert!(help.contains(&format!("{}=1", update::OFF)) && !help.contains("look-for"));
}

#[test]
fn an_update_says_what_to_do_if_purgd_cannot_do_it() {
    let link = |end: &str| format!("https://github.com/purgdhq/purgd/releases/{end}");
    let demo = |release: &str, program: &str| {
        let fixture = Fixture::new().with_tool("curl").text("release", release);
        let fixture = fixture.text(program, "").text("me/.cargo/.crates.toml", "");
        let mut demo = Demo::of(fixture);
        demo.engine.program = demo.fixture.root().join(program);
        demo
    };
    let new = link("tag/v99.0.1");
    let own = "me/.local/bin/purgd";
    for (program, texts) in [
        (
            "usr/bin/purgd",
            ["came with a package", "your package manager"],
        ),
        (
            "me/.cargo/bin/purgd",
            ["installed with cargo", "cargo install --locked --git"],
        ),
        ("me/dev/other", ["wasn't put there", "/releases/latest"]),
        (own, ["asks before it updates", "Run it in a terminal"]),
    ] {
        demo(&new, program).refuses("update", &texts);
    }
    let mut built = demo(&new, own);
    built.engine.is_release = false;
    built.refuses("update", &["wasn't put there"]);

    let current = env!("CARGO_PKG_VERSION");
    for version in [current, "0.0.1"] {
        let shown = demo(&link(&format!("tag/v{version}")), own).plain("update");
        assert!(shown.has(&["is the newest version"]).is_done);
    }
    let (json, _) = demo(&new, own).json("update");
    assert_eq!(json, json!({ "version": current, "newest": "99.0.1" }));
    // Whatever else comes is no version.
    for answer in [
        "",
        "https://login.example.com/",
        &link("tag/v99.0.1-rc1"),
        &link("tag/v99.0"),
    ] {
        demo(answer, own).refuses("update", &["Couldn't ask GitHub"]);
    }
    let gone = demo("", own);
    fs::remove_file(gone.fixture.root().join("release")).unwrap();
    gone.refuses("update", &["Couldn't ask GitHub"]);
}
