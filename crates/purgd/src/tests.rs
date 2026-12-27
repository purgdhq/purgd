//! Without mounts only the temp home is scanned. purgd's own files and the Trash are in there too.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::SystemTime;

use clap::Parser;
use purgd_core::engine::Engine;
use purgd_core::platform::Home;
use purgd_fixtures::Fixture;
use serde_json::Value;

use crate::keys::Key;
use crate::screen::{Screen, plain, quote, shorten, size, width_of};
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

    /// Leaves out what depends on the computer: exact sizes, times and which programs are running.
    #[track_caller]
    fn is(&self, expected: &str) {
        let lines = self
            .text
            .lines()
            .filter(|line| !line.contains("Couldn't look inside"));
        let lines = lines.map(|line| {
            let words: Vec<_> = line.split_whitespace().collect();
            let is_unit =
                |i: usize| matches!(words.get(i), Some(&("kB" | "MB" | "MB." | "MB?" | "s")));
            let words = words
                .iter()
                .enumerate()
                .map(|(i, word)| match word.parse::<f64>() {
                    Ok(_) if is_unit(i + 1) => "#",
                    _ if word.len() == 5 && word.as_bytes()[2] == b':' => "#",
                    _ => word,
                });
            words.collect::<Vec<_>>().join(" ")
        });
        let lines = lines.collect::<Vec<_>>().join("\n");
        assert_eq!(lines.trim(), expected.trim(), "\n{}", self.text);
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
fn scan() {
    let demo = Demo::new();
    let shown = demo.plain("scan");
    shown
        .has(&["\n    3 MB  npm cache    ~/.npm/_cacache\n"])
        .is("
✓ Scanned # MB in # s

Your home folder
Safe to clean # MB 4 items
Needs a look # MB 2 items
Kept # MB

Biggest safe items
# MB npm cache ~/.npm/_cacache
# MB pip cache ~/.cache/pip
# MB Yarn cache ~/.cache/yarn
1 more. To see them all: purgd scan --all

Ready to free # MB?
purgd clean See the plan first. Nothing moves until you say yes.");
    demo.plain("scan --all").has(&[
        "1 small item, ",
        "Rust build output   ~/dev/old-app/target\n",
    ]);
    assert_eq!(demo.plain("scan -q").text.lines().count(), 3);
}

#[test]
fn lines_fit_and_fold() {
    let demo = Demo::new();
    for (columns, is_folded) in [
        (50, true),
        (60, true),
        (80, true),
        (90, false),
        (200, false),
    ] {
        for words in ["scan --all", "explain pip", "clean", "history", "rules"] {
            let shown = demo.show(
                words,
                Some(columns),
                &[Key::Escape][..usize::from(words == "clean")],
            );
            let wide = shown.text.lines().find(|line| width_of(line) > columns);
            assert_eq!(wide, None, "{words} at {columns}");
        }
        let text = demo.show("scan", Some(columns), &[]).text;
        assert_eq!(
            text.contains("npm cache    ~/.npm/_cacache"),
            !is_folded,
            "{text}"
        );
        assert_eq!(text.contains("until you say yes"), !is_folded, "{text}");
        assert!(text.contains("~/.npm/_cacache"), "{text}");
    }
    // Only what is piped has lines of any length.
    demo.plain("scan").has(&["npm cache    ~/.npm/_cacache"]);
}

#[test]
fn explain() {
    let demo = Demo::new();
    demo.plain("explain old-app").is("
Rust build output ● Needs a look # MB

Where ~/dev/old-app/target
What it is What Cargo built for this project.
Why ask Only you know whether you still work on this project.
If removed The next build starts from nothing, which can take a while.
Comes back Yes, as you use it.
Last changed today

Size Inside Last changed
# MB a today

Want it gone?
purgd clean --review old-app It asks before it moves anything.");
    // Nothing small is left out here.
    demo.plain("explain old-app -v").has(&["    4 MB  a "]);
    fs::create_dir(demo.path(".cache/uv")).unwrap();
    let texts = [
        "●  Safe",
        "Only when",
        "✓  Not in use now",
        "purgd clean uv",
    ];
    demo.plain("explain uv").has(&texts);
    demo.plain("explain downloads")
        .has(&["purgd never cleans all of it."]);
    demo.refuses(
        "explain nothing-like-it",
        &["To see what it knows: purgd scan --all"],
    );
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
    shown.is("
Plan

[✓] # MB npm cache ~/.npm/_cacache
[✓] # MB pip cache ~/.cache/pip
[✓] # MB Yarn cache ~/.cache/yarn
[✓] # kB Thumbnails ~/.cache/thumbnails

Not included
! # MB ~/dev/old-app/target Needs a look first: purgd explain old-app
! # MB ~/Downloads purgd never cleans all of it.

✕ Nothing was moved.

┃ Add --yes to clean Safe items without asking.");
}

#[test]
fn yes_never_takes_review_items() {
    let demo = Demo::new();
    // Not even after the user looked at it.
    demo.show("explain old-app", Some(100), &[YES])
        .has(&["Added to your next clean.", "Want to see the plan?"]);
    demo.refuses(
        "clean old-app --yes",
        &["Not moved", "purgd explain old-app"],
    );
    let all = demo.plain("clean --yes");
    assert!(
        all.has(&[
            "✓  Moved 7 MB, 4 items, to the Trash\n\nChanged your mind?\npurgd trash   Bring anything back.\n"
        ])
        .is_done
    );
    assert!(demo.path("dev/old-app/target/a").exists() && demo.path("Downloads/a.iso").exists());
    assert!(!demo.path(".npm/_cacache").exists());
    demo.plain("clean --yes")
        .is("All tidy.\npurgd scan Check again any time.");
    assert!(Cli::try_parse_from(["purgd", "clean", "--yes", "--review", "old-app"]).is_err());
}

#[test]
fn what_is_in_use_stays() {
    let demo = Demo::new();
    // purgd's own files are never in the way, so another program opens it.
    let file = File::open(demo.path(".cache/pip/a")).unwrap();
    demo.plain("explain pip").has(&["Want it gone?"]);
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
    other.kill().unwrap();
    other.wait().unwrap();
}

#[test]
fn trash_counts_each_item_once_and_says_when_it_stopped() {
    let demo = Demo::new();
    demo.plain("clean --yes");
    let words = "trash delete pip pip-cache ~/.cache/pip";
    demo.show(words, Some(100), &[YES])
        .has(&["Delete 2 MB for good"]);
    demo.engine.stop.store(true, Ordering::Relaxed);
    let text = "Stopped. 0 items done, 2 items left in the Trash.";
    demo.refuses("trash restore pip yarn", &[text]);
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
    demo.show("trash delete pip-cache-2", Some(100), &[Key::Left, YES])
        .has(&["Delete 2 MB for good"]);
    assert!(demo.plain("trash restore pip-cache").is_done && path.join("new").exists());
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
        "┃ Changed your mind?\n┃ purgd trash   Bring anything back.\n",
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
    demo.plain("trash restore pip")
        .has(&["✓  Restored 2 MB, 1 item\n", "purgd history"]);
    assert!(demo.path(".cache/pip/a").exists());
    // Enter alone keeps them.
    demo.show("trash delete", Some(100), &[YES])
        .has(&["for good? This can't be undone.", "Nothing was deleted."]);
    let shown = demo.show("trash delete", Some(100), &[Key::Left, YES]);
    shown.has(&["✓  Deleted ", " for good, 2 items\n", "purgd history"]);
    for item in ["~/.cache/yarn", "~/.cache/thumbnails"] {
        let has_path = shown.text.contains(&format!("  {item}\n"));
        assert_ne!(has_path, demo.path(&item[2..]).exists(), "{}", shown.text);
    }
    demo.plain("trash").has(&["The Trash is empty."]);
    let history = demo.json("history").0;
    let runs = history["runs"].as_array().unwrap().iter();
    let all: Vec<_> = runs.map(|run| run["what"].as_str().unwrap()).collect();
    assert_eq!(all, ["delete", "restore", "restore", "clean", "clean"]);
}

#[test]
fn trash_and_history_as_plain_text() {
    let demo = Demo::new();
    demo.plain("trash").is("The Trash is empty.

Want to free space?
purgd scan See what can go.");
    demo.plain("history").has(&["Nothing was cleaned yet."]);
    demo.plain("clean pip --yes");
    demo.plain("trash").is("
Trash 1 item, # MB. They still take space until deleted.

Size Was at Moved
# MB ~/.cache/pip pip cache today

Free # MB for good?
purgd trash delete This can't be undone.");
    demo.refuses(
        "trash delete",
        &["Nothing was deleted.", "Run it in a terminal to confirm."],
    );
    demo.plain("trash").has(&["1 item"]);
    let line = "Moved to Trash          2 MB  pip cache
";
    demo.plain("history")
        .has(&[line, "Space counts as freed only when it leaves the Trash."]);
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

    let demo = Demo::with_rules("[[entry]]\npaht = '~/x'\n");
    for words in ["rules", "rules check", "clean", "clean --yes"] {
        demo.refuses(
            words,
            &["rules.toml, line 2", "2  paht = '~/x'", "Fix that line"],
        );
        let (json, is_done) = demo.json(words);
        assert!(!is_done && json["next"].as_str().unwrap().starts_with("Fix that line"));
    }
    assert!(demo.path(".npm/_cacache/a").exists());
    demo.plain("scan").has(&["Your rules file has a mistake"]);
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
        let codes: Vec<_> = bars.map(|line| line[..7].to_owned()).collect();
        assert_eq!(codes.len(), 2, "{text}");
        assert_eq!(codes[0], codes[1]);
        codes[0].clone()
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
fn what_other_programs_keep_comes_with_its_command() {
    let mut demo = Demo::new();
    let snap = "var/lib/snapd/snaps/firefox_12.snap";
    demo.fixture = demo
        .fixture
        .file(snap, 2_000_000, SystemTime::now())
        .symlink("snap/firefox/current", "15");
    let command = "sudo snap remove firefox --revision 12";
    demo.plain("scan").has(&[
        "System  purgd can't clean these itself. Run the command shown.\n",
        &format!("    2 MB  Older Firefox snap   {command}\n"),
    ]);
    // All lists on a screen have the same columns.
    demo.plain("scan --all").has(&[
        "    3 MB  npm cache            ~/.npm/_cacache\n",
        "    4 MB  Rust build output    ~/dev/old-app/target\n",
    ]);
    demo.plain("explain older-firefox-snap").has(&[
        "What it is     An older version of Firefox. Each update keeps one,",
        "snapd may keep a copy for up to 30 days.",
        &format!("\nWant it gone?\n{command}   Run it yourself.\n"),
    ]);
    demo.refuses(
        "clean older-firefox-snap --yes",
        &["Run this yourself", command],
    );
    assert!(demo.fixture.root().join(snap).exists());

    // The user's own are in the home, but purgd can't clean them there either.
    let flatpak = demo.path(".local/share/flatpak");
    let runtime = flatpak.join("runtime/org.gnome.Platform/x86_64/47");
    fs::create_dir_all(runtime.join("c1")).unwrap();
    fs::create_dir_all(flatpak.join("repo")).unwrap();
    fs::write(flatpak.join("repo/config"), "").unwrap();
    fs::write(runtime.join("c1/metadata"), "[Runtime]\n").unwrap();
    fs::write(runtime.join("c1/lib"), vec![1; 3_000_000]).unwrap();
    std::os::unix::fs::symlink("c1", runtime.join("active")).unwrap();
    let command = "flatpak uninstall --unused --user";
    let row = format!("    3 MB  Unused Flatpak runtimes   {command}\n");
    demo.plain("scan").has(&["System  purgd can't", &row]);
    demo.plain("explain unused-flatpak-runtimes").has(&[
        "Unused Flatpak runtimes  ●  System",
        "No app you have uses these: org.gnome.Platform",
        &format!("\nWant it gone?\n{command}   Run it yourself.\n"),
    ]);
    demo.refuses(
        "clean unused-flatpak-runtimes --yes",
        &["Run this yourself", command],
    );
    assert!(runtime.exists());

    let mut status = String::new();
    for version in ["7.0.0-1-generic", "7.0.0-2-generic", "7.0.0-3-generic"] {
        let modules = format!("usr/lib/modules/{version}");
        demo.fixture = demo
            .fixture
            .file(
                &format!("boot/vmlinuz-{version}"),
                2_000_000,
                SystemTime::now(),
            )
            .file(&format!("{modules}/modules.dep"), 1, SystemTime::now());
        status += &format!("Package: linux-image-{version}\nStatus: install ok installed\n\n");
    }
    for (path, text) in [
        ("var/lib/dpkg/status", &*status),
        ("proc/sys/kernel/osrelease", "7.0.0-3-generic"),
    ] {
        let path = demo.fixture.root().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let command = "sudo apt-get purge 'linux-*-7.0.0-1-generic'";
    let row = format!("    2 MB  Old kernel, needs a look   {command}\n");
    demo.plain("scan").has(&[&row]);
    demo.plain("explain old-kernel").has(&[
        "Linux 7.0.0-1-generic. Your computer runs 7.0.0-3-generic now.",
        "Why ask        Only you know whether you still start this one.",
        &format!("\nWant it gone?\n{command}   Run it yourself.\n"),
    ]);
    demo.refuses("clean --review old-kernel", &["Run this yourself", command]);
}

#[test]
fn podman_storage_only_shows_the_command() {
    let mut demo = Demo::new();
    let storage = "me/.local/share/containers/storage";
    let layer = format!("{storage}/overlay/a/diff/app");
    demo.fixture = demo
        .fixture
        .file(&format!("{layer}/package.json"), 10, SystemTime::now())
        .file(
            &format!("{layer}/node_modules/a"),
            3_000_000,
            SystemTime::now(),
        );
    let command = "podman system prune";
    let row = format!("    3 MB  Podman storage, needs a look   {command}\n");
    let shown = demo.plain("scan --all");
    let text = &shown.has(&["\nSystem", &row]).text;
    // It isn't in the sum of what purgd can clean, and nothing in it is an item.
    assert!(
        text.contains("Needs a look        6 MB    2 items"),
        "{text}"
    );
    demo.plain("explain podman-storage").has(&[
        "Podman storage  ●  System",
        "also from Distrobox and Toolbox",
        &format!("\nWant it gone?\n{command}   Run it yourself.\n"),
    ]);
    demo.refuses(
        "clean --review podman-storage",
        &["Run this yourself", command],
    );
    demo.plain("clean --yes");
    assert!(
        demo.fixture
            .root()
            .join(layer)
            .join("node_modules/a")
            .exists()
    );
}

#[test]
fn every_screen_is_spaced_the_same_and_ends_with_one_hint() {
    let folder = "a-folder-with-a-name-that-is-much-too-long-for-the-column";
    let rules = format!("[[entry]]\npath = '~/{folder}'\nverdict = 'safe'\nname = 'Long'\n");
    let demo = Demo::with_rules(&rules);
    fs::create_dir_all(demo.path(folder)).unwrap();
    fs::write(demo.path(folder).join("a"), vec![1; 5_000_000]).unwrap();
    let words = "scan,scan --all,explain pip,explain documents,explain downloads,history,rules,\
        explain nothing-like-it,clean downloads,clean --yes,clean,trash,history";
    for words in words.split(',') {
        for columns in [100, 80] {
            let text = demo.show(words, Some(columns), &[]).text;
            // Without the moving signs before it.
            let text = text.replace('\r', "");
            let text = text.rsplit('⠋').next().unwrap();
            assert!(
                !text.contains("\n\n\n") && !text.ends_with("\n\n"),
                "{text}"
            );
            let Some((_, last)) = text.rsplit_once("\n\n") else {
                panic!("no hint after {words}: {text}")
            };
            assert!(last.lines().all(|line| line.starts_with('┃')), "{text}");
            assert_eq!(text.matches("\n\n┃").count(), 1, "{text}");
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
    // Only the last one has a long name.
    let rule = |i| {
        let end = if i == 29 { " with a longer name" } else { "" };
        format!("[[entry]]\npath = '~/f{i}'\nverdict = 'safe'\nname = 'Item {i}{end}'\n")
    };
    let demo = Demo::with_rules(&(10..30).map(rule).collect::<String>());
    for i in 10..30 {
        let folder = demo.path(&format!("f{i}"));
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("a"), vec![1; 6_000_000 - i * 100_000]).unwrap();
    }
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
fn long_paths_are_shortened_in_the_scan_as_in_the_plan() {
    let demo = Demo::with_rules(
        "[[entry]]\nname = 'Long'\nverdict = 'safe'\n
        path = '~/dev/a-folder-with-a-long-name/and-another-one-inside-it/logs'\n",
    );
    let path = "dev/a-folder-with-a-long-name/and-another-one-inside-it/logs";
    fs::create_dir_all(demo.path(path)).unwrap();
    fs::write(demo.path(path).join("a"), vec![1; 5_000_000]).unwrap();
    let short = shorten(&format!("~/{path}"), 47);
    let shown = demo.show("scan", Some(100), &[]);
    shown.has(&[&format!("  {short}\n")]);
    demo.show("clean", Some(100), &[Key::Escape]).has(&[&short]);
    demo.plain("scan").has(&[path]);
}

#[test]
fn history_never_says_not_moved_when_it_is_not_known() {
    let demo = Demo::new();
    demo.plain("clean pip --yes");
    let mut history = demo.engine.history().unwrap();
    let mut run = history.runs.remove(0);
    run.error = Some("the log doesn't say how it ended".to_owned());
    let screen = Screen::new(Box::new(Output::default()), 100, false);
    for (is_known, what) in [(false, "!  Not known"), (true, "!  Not moved")] {
        run.is_known = is_known;
        let lines = crate::history::row(&run, &history, &screen);
        let text: String = lines.iter().flatten().map(|span| &*span.1).collect();
        assert!(text.contains(what), "{text}");
        assert!(text.ends_with("pip cache, the log doesn't say how it ended"));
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
