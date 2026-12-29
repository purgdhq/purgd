//! What stays in a real terminal. The program in it is this test binary with a made-up home, as
//! purgd itself would read the whole computer.

use std::fs::{self, File};
use std::io::{Read, Write, stdin};
use std::os::fd::AsFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, exit};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};
use std::{env, thread};

use clap::Parser;
use purgd_core::engine::Failure;
use purgd_fixtures::Fixture;
use rusqlite::Connection;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{CWD, Mode, OFlags, mkfifoat, open};
use rustix::io::{Errno, ioctl_fionread};
use rustix::process::{Pid, Signal, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::stdio::dup2_stdin;
use rustix::termios::{
    LocalModes, OptionalActions, Termios, Winsize, tcgetattr, tcsetattr, tcsetwinsize,
};

use crate::screen::picture::SPINNER;
use crate::screen::{Screen, Style, plain};
use crate::tests::Demo;
use crate::{Cli, finish, obey};

const START: &str = "$ purgd";
const ESCAPE: &str = "\x1b";
const CTRL_C: &str = "\x03";
const CTRL_Z: &str = "\x1a";

/// Not a test of its own: this is what runs in the terminal.
#[test]
#[ignore = "started by the others"]
fn inside() {
    let (root, words) = (env::var_os("ROOT").unwrap(), env::var("WORDS").unwrap());
    let mut screen = Screen::stdout();
    screen.print([plain(START)]);
    let stop = Arc::new(AtomicBool::new(false));
    let at_once = || Ok::<_, ()>(());
    let until_stopped = || {
        while !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(10));
        }
        at_once()
    };
    let is_done = match &*words {
        "slow" => {
            let name = "A step with a text that is wider than the window is going to be soon";
            screen.working(&stop, name, until_stopped).is_ok()
        }
        "steps" => {
            screen.working(&stop, "Kept", at_once).unwrap();
            screen.keep_picture();
            screen.working(&stop, "Replaced", at_once).unwrap();
            screen
                .working(&stop, "Failed", || Err::<(), _>(()))
                .unwrap_err();
            screen.working(&stop, "Slow", until_stopped).is_ok()
        }
        "failure" => {
            screen.is_fancy = false;
            screen.choose(&[plain("Go on?")], &[(Style::Button, "Yes")], 0);
            leave(Err(Failure::new("It failed.", "")), screen)
        }
        "gap" => {
            screen.working(&stop, "Shown", at_once).unwrap();
            thread::sleep(Duration::from_secs(60));
            false
        }
        "keys come later" => {
            let terminal = stdin().as_fd().try_clone_to_owned().unwrap();
            dup2_stdin(File::open("/dev/null").unwrap()).unwrap();
            screen.working(&stop, "Without keys", at_once).unwrap();
            dup2_stdin(terminal).unwrap();
            screen.working(&stop, "With keys", until_stopped).is_ok()
        }
        "short steps" => {
            let short = || {
                thread::sleep(Duration::from_millis(1));
                at_once()
            };
            let times = (0..40).map(|_| {
                let start = Instant::now();
                screen.working(&stop, "Short", short).unwrap();
                start.elapsed()
            });
            // On a busy computer some take long, but not all of them wait for the spinner.
            times.min() < Some(Duration::from_millis(40))
        }
        _ => {
            let without = words.strip_prefix("without colours: ");
            screen.is_fancy &= without.is_none();
            let words = without.unwrap_or(&words);
            let without = words.strip_prefix("without keys: ");
            if without.is_some() {
                dup2_stdin(File::open("/dev/null").unwrap()).unwrap();
            }
            let words = without.unwrap_or(words).split(' ');
            let words = ["purgd"].into_iter().chain(words);
            let cli = Cli::try_parse_from(words).unwrap();
            screen.options = cli.options;
            let engine = Demo::engine_in(root.into());
            let result = obey(&cli.command.unwrap(), &engine, &mut screen);
            leave(result, screen)
        }
    };
    leave(Ok(is_done), screen);
}

/// `exit` drops nothing, unlike the end of `main`.
fn leave(result: crate::Outcome, mut screen: Screen) -> ! {
    let code = finish(result, &mut screen);
    drop(screen);
    exit(code.into())
}

/// Paths can have codes in them, and stderr is often a terminal when stdout isn't.
#[test]
fn codes_in_a_path_never_reach_stderr() {
    let root = "a\x1b[31mb\x1b]0;title\x07";
    let fixture = Fixture::new().file(&format!("{root}/me/.local"), 1, SystemTime::now());
    // The first is a failure, the second a warning beside the result.
    for (words, text) in [
        ("history", "Can't create "),
        ("scan -q", "!  This scan wasn't saved. "),
    ] {
        let mut command = Command::new(env::current_exe().unwrap());
        command.args(["--exact", "pty_tests::inside", "--ignored", "--nocapture"]);
        command
            .env("ROOT", fixture.root().join(root))
            .env("WORDS", words);
        let output = command.output().unwrap();
        let shown = String::from_utf8(output.stderr).unwrap();
        let line = shown.lines().find(|line| line.starts_with(text));
        assert!(
            line.unwrap().contains("/a?[31mb?]0;title?/me/.local/"),
            "{shown}"
        );
        assert!(!shown.contains(['\x1b', '\x07']), "{shown:?}");
    }
}

/// As much of a terminal as purgd uses. It doesn't fold lines again when it gets narrower.
struct Terminal {
    rows: Vec<Vec<char>>,
    at: (usize, usize),
    size: (usize, usize),
    has_cursor: bool,
    is_wrapping: bool,
    unread: Vec<u8>,
    /// Not in the middle of a picture. The bytes of one can come in several parts.
    is_whole: bool,
    /// How many of our own marks came back, see `Session::read_all`.
    marks: usize,
    /// What was on the screen each time before a picture was replaced, and after lines went away.
    pictures: Vec<String>,
}

impl Terminal {
    fn read(&mut self, bytes: &[u8]) {
        self.unread.extend(bytes);
        let text = String::from_utf8_lossy(&self.unread).into_owned();
        let mut chars = text.chars();
        loop {
            let left = chars.as_str().len();
            let is_whole = match chars.next() {
                None => break self.unread.clear(),
                Some('\x1b') => {
                    chars.next();
                    let code: String = chars
                        .by_ref()
                        .take_while(|c| !c.is_ascii_alphabetic())
                        .collect();
                    let end = text[..text.len() - chars.as_str().len()].chars().last();
                    self.obey(&code, end.unwrap_or(' '))
                }
                Some(char::REPLACEMENT_CHARACTER) => false,
                Some(c) => self.put(c),
            };
            if !is_whole {
                // The rest comes with the next bytes.
                break drop(self.unread.drain(..text.len() - left));
            }
        }
    }

    fn put(&mut self, c: char) -> bool {
        let (y, x) = &mut self.at;
        match c {
            '\r' => *x = 0,
            '\n' => *y += 1,
            _ => {
                if *x == self.size.0 && self.is_wrapping {
                    (*y, *x) = (*y + 1, 0);
                }
                self.rows.resize(self.rows.len().max(*y + 1), Vec::new());
                *x = (*x).min(self.size.0 - 1);
                let row = &mut self.rows[*y];
                row.resize(row.len().max(*x + 1), ' ');
                row[*x] = c;
                *x += 1;
            }
        }
        self.rows.resize(self.rows.len().max(*y + 1), Vec::new());
        self.is_whole = self.is_wrapping;
        true
    }

    fn obey(&mut self, code: &str, end: char) -> bool {
        if (code, end) == ("", 'A') {
            self.pictures.push(self.text());
        }
        let top = self.rows.len().saturating_sub(self.size.1);
        let (y, x) = &mut self.at;
        match (code, end) {
            ("", 'A') => *y = (*y - 1).max(top),
            ("", 'J') => {
                self.rows.truncate(*y + 1);
                self.rows[*y].truncate(*x);
                self.pictures.push(self.text());
            }
            ("?25", 'h' | 'l') => self.has_cursor = end == 'h',
            ("?7", 'h' | 'l') => self.is_wrapping = end == 'h',
            ("", 'K') => self.rows[*y].truncate(*x),
            (_, 'm') => {}
            ("0", 'n') => {
                self.marks += 1;
                return true;
            }
            (_, 'a'..='z' | 'A'..='Z') => panic!("unknown code: {code}{end}"),
            _ => return false,
        }
        // A picture doesn't wrap, and this is its last code.
        self.is_whole = self.is_wrapping || matches!(end, 'J' | 'h' | 'l');
        true
    }

    fn text(&self) -> String {
        let rows = self.rows.iter().map(|row| row.iter().collect::<String>());
        let rows: Vec<_> = rows.map(|row| row.trim_end().to_owned()).collect();
        rows.join("\n")
    }
}

fn inside_command(demo: &Demo, words: &str) -> Command {
    let mut command = Command::new(env::current_exe().unwrap());
    command.args(["--exact", "pty_tests::inside", "--ignored", "--nocapture"]);
    command.env("ROOT", demo.fixture.root()).env("WORDS", words);
    command
}

struct Session {
    ours: File,
    theirs: File,
    before: Termios,
    child: Child,
    terminal: Terminal,
}

impl Session {
    fn new(mut command: Command, columns: u16, rows: u16) -> Self {
        let ours = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&ours).unwrap();
        unlockpt(&ours).unwrap();
        let path = ptsname(&ours, Vec::new()).unwrap().into_string().unwrap();
        let theirs = File::options().read(true).write(true).open(path).unwrap();
        let (ours, copy) = (File::from(ours), || theirs.try_clone().unwrap());
        tcsetwinsize(&ours, size(columns, rows)).unwrap();
        let before = tcgetattr(&theirs).unwrap();
        command.stdin(copy()).stdout(copy()).stderr(copy());
        command.env("TERM", "xterm").env_remove("NO_COLOR");
        Self {
            child: command.spawn().unwrap(),
            ours,
            theirs,
            before,
            terminal: Terminal {
                rows: vec![Vec::new()],
                at: (0, 0),
                size: (columns.into(), rows.into()),
                has_cursor: true,
                is_wrapping: true,
                unread: Vec::new(),
                is_whole: true,
                marks: 0,
                pictures: Vec::new(),
            },
        }
    }

    fn purgd(demo: &Demo, words: &str, columns: u16, rows: u16) -> Self {
        Self::new(inside_command(demo, words), columns, rows)
    }

    /// Returns whether anything came.
    fn read(&mut self, wait: Duration) -> bool {
        let wait = Timespec::try_from(wait).unwrap();
        let mut ready = [PollFd::new(&self.ours, PollFlags::IN)];
        if poll(&mut ready, Some(&wait)).unwrap() == 0 {
            return false;
        }
        let mut bytes = [0; 4096];
        let length = self.ours.read(&mut bytes).unwrap();
        self.terminal.read(&bytes[..length]);
        true
    }

    #[track_caller]
    fn wait_for(&mut self, text: &str) {
        self.wait_until(text, |terminal| terminal.text().contains(text));
    }

    /// Ends with a whole picture.
    #[track_caller]
    fn wait_until(&mut self, what: &str, is_there: impl Fn(&Terminal) -> bool) {
        let start = Instant::now();
        while !(self.terminal.is_whole && is_there(&self.terminal)) {
            self.read(Duration::from_millis(100));
            let is_late = start.elapsed() > Duration::from_secs(30);
            assert!(!is_late, "no {what:?} in:\n{}", self.terminal.text());
        }
    }

    /// `pictures` has at least one more for each time that something was drawn.
    #[track_caller]
    fn wait_for_pictures(&mut self, more: usize) {
        let all = self.terminal.pictures.len() + more;
        self.wait_until("more", |terminal| terminal.pictures.len() >= all);
    }

    /// Everything that was written until now. What comes back last is a mark of our own.
    #[track_caller]
    fn read_all(&mut self) {
        let marks = self.terminal.marks + 1;
        self.theirs.write_all(b"\x1b[0n").unwrap();
        while self.terminal.marks < marks {
            assert!(self.read(Duration::from_secs(30)));
        }
    }

    /// Lets one item move, or returns false if nothing will. After this, wait for a picture that
    /// says so before the next one.
    #[track_caller]
    fn let_go(&mut self, gate: &Gate) -> bool {
        let Some(mut file) = self.waiting(gate) else {
            return false;
        };
        file.write_all(gate.rules.as_bytes()).unwrap();
        true
    }

    #[track_caller]
    fn let_all_go(&mut self, gate: &Gate) {
        let mut file = self.waiting(gate).unwrap();
        // It already reads the pipe, so only those after it get the normal file.
        let normal = gate.path.with_extension("normal");
        fs::write(&normal, &gate.rules).unwrap();
        fs::rename(normal, &gate.path).unwrap();
        file.write_all(gate.rules.as_bytes()).unwrap();
    }

    /// Waits until purgd reads the pipe of the `gate`. Returns nothing if it ended.
    #[track_caller]
    fn waiting(&mut self, gate: &Gate) -> Option<File> {
        let start = Instant::now();
        loop {
            match open(&gate.path, OFlags::WRONLY | OFlags::NONBLOCK, Mode::empty()) {
                Ok(file) => return Some(file.into()),
                Err(error) => assert_eq!(error, Errno::NXIO),
            }
            if self.child.try_wait().unwrap().is_some() {
                return None;
            }
            self.read(Duration::from_millis(5));
            let is_late = start.elapsed() > Duration::from_secs(30);
            assert!(!is_late, "nothing waits:\n{}", self.terminal.text());
        }
    }

    /// Returns once purgd has read them, so whoever waits at the pipe after this is the next one.
    fn give(&mut self, mut file: File, gate: &Gate) {
        file.write_all(gate.rules.as_bytes()).unwrap();
        while ioctl_fionread(&file).unwrap() > 0 && self.child.try_wait().unwrap().is_none() {
            self.read(Duration::from_millis(1));
        }
        drop(file);
        let files = format!("/proc/{}/fd", self.child.id());
        let has_pipe = || {
            let mut files = fs::read_dir(&files).into_iter().flatten().flatten();
            files.any(|file| fs::read_link(file.path()).is_ok_and(|path| path == gate.path))
        };
        while has_pipe() {
            self.read(Duration::from_millis(1));
        }
    }

    fn press(&mut self, keys: &str) {
        self.ours.write_all(keys.as_bytes()).unwrap();
    }

    fn send(&self, signal: Signal) {
        kill_process(Pid::from_child(&self.child), signal).unwrap();
    }

    /// After this, at most one picture for the old size is still to come.
    fn resize(&mut self, columns: u16, rows: u16) {
        self.read_all();
        tcsetwinsize(&self.ours, size(columns, rows)).unwrap();
        self.terminal.size = (columns.into(), rows.into());
        // Only sent by itself to who the terminal belongs to.
        self.send(Signal::WINCH);
        self.read_all();
    }

    #[track_caller]
    fn is_as_before(&mut self) {
        self.read_all();
        let now = tcgetattr(&self.theirs).unwrap();
        let all = |modes: &Termios| {
            let codes = (modes.control_modes, modes.local_modes);
            (modes.input_modes, modes.output_modes, codes)
        };
        assert_eq!(all(&now), all(&self.before));
        assert!(self.terminal.has_cursor && self.terminal.is_wrapping);
    }

    #[track_caller]
    fn finish(&mut self) -> ExitStatus {
        let start = Instant::now();
        let status = loop {
            // A full terminal would keep it waiting.
            self.read(Duration::from_millis(10));
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            if start.elapsed() > Duration::from_secs(30) {
                self.child.kill().unwrap();
                panic!("still running:\n{}", self.terminal.text());
            }
        };
        self.is_as_before();
        status
    }

    /// The lines after the command.
    #[track_caller]
    fn end(mut self) -> (ExitStatus, Vec<String>) {
        let status = self.finish();
        let text = self.terminal.text();
        let (_, left) = text.split_once(START).unwrap_or(("", &text));
        let lines = left.trim_start_matches('\n').trim_end().lines();
        (status, lines.map(str::to_owned).collect())
    }
}

/// After a failed test, purgd would wait at its gate forever.
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn size(columns: u16, rows: u16) -> Winsize {
    Winsize {
        ws_col: columns,
        ws_row: rows,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

/// With more in the plan than most windows have lines.
fn long_demo() -> Demo {
    let demo = Demo::with_rules(&long_rules());
    fill(&demo);
    demo
}

/// How far the moves of `long_demo` are. The heading has "24 of 24 ticked" in it.
fn progress(done: usize) -> String {
    format!("  {done} of 24")
}

fn long_rules() -> String {
    let rule = |i| format!("[[entry]]\npath = '~/f{i}'\nverdict = 'safe'\nname = 'Item {i}'\n");
    (10..30).map(rule).collect()
}

/// purgd reads the rules again right before each move. From a pipe it only gets them when the test
/// wants, so the test decides when the next one moves, however fast the computer is.
struct Gate {
    path: PathBuf,
    rules: String,
}

impl Gate {
    fn new(demo: &Demo, rules: String) -> Self {
        let path = demo.path(".config/purgd/rules.toml");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let pipe = path.with_extension("pipe");
        mkfifoat(CWD, &pipe, Mode::RUSR | Mode::WUSR).unwrap();
        fs::rename(pipe, &path).unwrap();
        Self { path, rules }
    }
}

/// With more in the Trash too.
fn full_demo() -> Demo {
    let demo = long_demo();
    assert!(demo.plain("clean --yes").is_done);
    fill(&demo);
    demo
}

fn fill(demo: &Demo) {
    for i in 10..30 {
        let folder = demo.path(&format!("f{i}"));
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("a"), "a").unwrap();
    }
}

#[test]
fn every_question_goes_away_and_leaves_the_terminal_as_it_was() {
    // What shows that it is ready, and what stays after a no.
    let questions = [
        ("clean", "to the Trash?", "Nothing was moved."),
        ("explain old-app", "Keep it", "Kept. Nothing changes."),
        ("trash", "q leave", ""),
        ("trash delete", "Keep them", "Nothing was deleted."),
    ];
    let check = |demo: &Demo, (words, ready, no): (&str, &str, &str), (columns, rows)| {
        let what = format!("{words} at {columns}");
        let start = || {
            let mut session = Session::purgd(demo, words, columns, rows);
            session.wait_for(ready);
            let modes = tcgetattr(&session.theirs).unwrap().local_modes;
            assert!(!modes.contains(LocalModes::ECHO) && !session.terminal.has_cursor);
            session
        };
        let is_explain = words.starts_with("explain");
        for (key, code) in [(ESCAPE, 0), ("q", 0), ("n", 0), (CTRL_C, 130)] {
            let mut session = start();
            session.press(key);
            let (status, mut left) = session.end();
            assert_eq!(status.code(), Some(code), "{what}, {key:?}");
            if is_explain {
                // The details stay.
                assert!(left.concat().contains("Where"), "{what}: {left:#?}");
                left.drain(..left.len() - 1);
            }
            assert_eq!(left.join("\n"), no, "{what}, {key:?}");
        }
        for signal in [Signal::TERM, Signal::HUP, Signal::INT, Signal::QUIT] {
            let session = start();
            session.send(signal);
            let (status, left) = session.end();
            assert_eq!(status.signal(), Some(signal.as_raw()), "{what}");
            let left = left.join("\n");
            assert!(!left.contains(ready), "{what}, {signal:?}: {left}");
            assert!(is_explain || left.is_empty(), "{what}, {signal:?}: {left}");
        }
    };
    let demo = &full_demo();
    thread::scope(|scope| {
        for question in questions {
            for size in [(100, 30), (80, 24), (50, 20)] {
                scope.spawn(move || check(demo, question, size));
            }
        }
    });
}

/// Without colours nobody reads keys during the scan, so they are still there afterwards.
#[test]
fn what_was_typed_before_the_question_is_no_answer() {
    for (key, code) in [("\r", 0), (CTRL_C, 130)] {
        let demo = Demo::new();
        let gate = Gate::new(&demo, String::new());
        let mut session = Session::purgd(&demo, "without colours: clean", 100, 40);
        // Then Ctrl+C is a key, as it is while purgd reads them.
        let mut modes = tcgetattr(&session.theirs).unwrap();
        modes.local_modes -= LocalModes::ISIG;
        tcsetattr(&session.theirs, OptionalActions::Now, &modes).unwrap();
        session.before = modes;
        let rules = session.waiting(&gate).unwrap();
        session.read_all();
        session.press(key);
        // The terminal shows it, so it is there.
        assert!(session.read(Duration::from_secs(30)));
        drop(rules);
        if code == 0 {
            session.wait_for("to the Trash?");
            session.press("n");
        }
        let (status, left) = session.end();
        assert_eq!(status.code(), Some(code), "{left:#?}");
        // The terminal itself writes "^C".
        assert!(left.last().unwrap().ends_with("Nothing was moved."));
        assert!(demo.path(".npm/_cacache/a").exists());
    }
}

/// Nothing empty may come between the first picture and the last.
#[track_caller]
fn never_empty(terminal: &Terminal) {
    let pictures = terminal.pictures.iter();
    let after_start = pictures.filter_map(|text| Some(text.split_once(START)?.1.trim()));
    let pictures: Vec<_> = after_start.collect();
    assert!(pictures.len() > 2, "{pictures:#?}");
    let empty = pictures.iter().position(|picture| picture.is_empty());
    assert_eq!(empty, None, "{pictures:#?}");
}

#[test]
fn a_picture_is_replaced_and_never_wiped() {
    let demo = full_demo();
    for (words, ready) in [("clean", "to the Trash?"), ("trash delete", "Keep them")] {
        let mut session = Session::purgd(&demo, words, 80, 24);
        session.wait_for(ready);
        never_empty(&session.terminal);
        session.press(ESCAPE);
        session.end();
    }
    let mut session = Session::purgd(&demo, "trash", 80, 24);
    session.wait_for("q leave");
    session.press(" ");
    session.wait_for("Restore 1");
    session.press("d");
    session.wait_for("Keep them");
    session.press("\r");
    session.wait_for("Restore 1");
    never_empty(&session.terminal);
    // A key that changes nothing draws nothing.
    let mut drawn_by = |keys: &str, is_ticked: bool| {
        let before = session.terminal.pictures.len();
        session.press(keys);
        session.wait_until(keys, |terminal| {
            terminal.text().contains("Restore 1") == is_ticked
        });
        session.terminal.pictures.len() - before
    };
    let once = drawn_by(" ", false);
    drawn_by(" ", true);
    assert_eq!(drawn_by("x ", false), once);
    session.press(ESCAPE);
    assert!(session.end().1.is_empty());
}

#[test]
fn a_step_is_shown_finished_however_short_it_was() {
    let demo = Demo::new();
    let mut session = Session::purgd(&demo, "steps", 80, 24);
    session.wait_for("Slow");
    never_empty(&session.terminal);
    for last in ["✓  Kept", "✓  Replaced", "✕  Failed"] {
        let mut pictures = session.terminal.pictures.iter();
        assert!(pictures.any(|text| text.contains(last)), "no {last}");
    }
    session.press(CTRL_C);
    session.end();

    let (status, left) = Session::purgd(&demo, "short steps", 80, 24).end();
    assert!(status.success() && left.is_empty(), "{left:#?}");
}

#[test]
fn a_kept_picture_stays() {
    let demo = Demo::new();
    let kept = "✓  Kept";
    let start = || {
        let mut session = Session::purgd(&demo, "steps", 80, 24);
        session.wait_for("Slow");
        for columns in [50, 90] {
            session.resize(columns, 24);
            // Two lines and the picture itself, twice, as the first can be for the old size.
            session.wait_for_pictures(6);
            let text = session.terminal.text();
            let (_, shown) = text.split_once(START).unwrap();
            let lines: Vec<_> = shown.trim().lines().collect();
            assert!(lines.len() == 2 && lines[0] == kept, "{text}");
        }
        session
    };
    let mut session = start();
    session.press(CTRL_C);
    assert_eq!(session.end().1, [kept]);
    for signal in [Signal::TERM, Signal::HUP, Signal::INT, Signal::QUIT] {
        let session = start();
        session.send(signal);
        let (status, left) = session.end();
        assert_eq!(status.signal(), Some(signal.as_raw()));
        assert_eq!(left, [kept], "{signal:?}");
    }
}

/// Between two pictures nobody reads keys, but the first one is still there.
#[test]
fn a_signal_between_two_pictures_removes_the_first() {
    let demo = Demo::new();
    let mut session = Session::purgd(&demo, "gap", 80, 24);
    session.wait_for("✓  Shown");
    let modes = tcgetattr(&session.theirs).unwrap().local_modes;
    assert!(modes.contains(LocalModes::ISIG) && !modes.contains(LocalModes::ECHO));
    // Echoed, it would move the picture.
    session.press("\r");
    while ioctl_fionread(&session.theirs).unwrap() == 0 {
        thread::sleep(Duration::from_millis(5));
    }
    session.read_all();
    assert!(session.terminal.text().ends_with("✓  Shown\n"));
    session.send(Signal::INT);
    let (status, left) = session.end();
    assert_eq!(status.signal(), Some(Signal::INT.as_raw()));
    assert!(left.is_empty(), "{left:#?}");
}

#[test]
fn a_picture_without_keys_is_replaced_by_one_with_keys() {
    let demo = Demo::new();
    let mut session = Session::purgd(&demo, "keys come later", 80, 24);
    session.wait_for("With keys");
    never_empty(&session.terminal);
    let text = session.terminal.text();
    assert!(!text.contains("Without keys"), "{text}");
    session.press(CTRL_C);
    assert!(session.end().1.is_empty());
}

/// The first words of the steps, in their places.
const STEPS: [&str; 5] = [
    "",
    "✓  Found your home folder",
    "✓  Checked running programs",
    "✓  Scanned",
    "✓  Explained what was found",
];

/// With two equal files, large enough to be compared. Comparing opens them, so another purgd would
/// see them as in use.
fn copy_demo() -> Demo {
    let demo = Demo::new();
    let now = SystemTime::now();
    let fixture = demo.fixture;
    let fixture = fixture.file("me/Documents/v.mp4", 2_000_000, now);
    let fixture = fixture.file("me/Downloads/v.mp4", 2_000_000, now);
    Demo { fixture, ..demo }
}

#[test]
fn the_steps_stay_above_the_result() {
    let compared = "✓  Compared every byte";
    let commands = [
        ("scan", None, "Your home folder"),
        ("explain hidden", None, "Hidden space"),
        ("explain documents", None, "Documents"),
        ("explain ~/Downloads/v.mp4", Some(compared), "Exact copy"),
    ];
    let check = |columns| {
        let demo = copy_demo();
        for (words, more, result) in commands {
            let mut session = Session::purgd(&demo, words, columns, 24);
            if more.is_some() {
                session.wait_for("Keep it");
                session.press(ESCAPE);
            }
            let status = session.finish();
            let text = session.terminal.text();
            let what = format!("{words} at {columns}: {text}");
            assert!(status.success(), "{what}");
            let (_, left) = text.split_once(START).unwrap();
            let lines: Vec<_> = left.lines().skip(1).collect();
            let steps: Vec<_> = STEPS.into_iter().chain(more).collect();
            let mut pairs = lines.iter().zip(&steps);
            assert!(pairs.all(|(line, step)| line.starts_with(step)), "{what}");
            // Too few files for a report on the way.
            assert!(lines[3].contains(" MB"), "{what}");
            let below = &lines[steps.len()..];
            assert!(below[0].is_empty(), "{what}");
            assert!(below[1].trim_start().starts_with(result), "{what}");
            let gone = ["Ctrl+C stops it.", "·  "];
            assert!(!gone.iter().any(|gone| text.contains(gone)), "{what}");
            assert_eq!(text.matches("Scanned").count(), 1, "{what}");
            lines_never_move(&session.terminal);
        }
    };
    // The plan replaces the whole list, with the steps of both.
    let words = "clean --review ~/Downloads/v.mp4";
    let demo = copy_demo();
    let mut session = Session::purgd(&demo, words, 80, 24);
    session.wait_for("to the Trash?");
    let steps = STEPS
        .into_iter()
        .chain(["✓  Checked what is in use", compared]);
    let steps: Vec<_> = steps.collect();
    let is_whole = |picture: &String| {
        let lines = picture.lines().skip_while(|line| *line != START).skip(1);
        let lines: Vec<_> = lines.collect();
        let mut pairs = lines.iter().zip(&steps);
        lines.len() == steps.len() && pairs.all(|(line, step)| line.starts_with(step))
    };
    let pictures = &session.terminal.pictures;
    assert!(pictures.iter().any(is_whole), "{pictures:#?}");
    let text = session.terminal.text();
    assert!(!text.contains(compared), "{text}");
    session.press(ESCAPE);
    assert_eq!(session.end().1, ["Nothing was moved."]);
    thread::scope(|scope| {
        for columns in [40, 60, 80, 120] {
            scope.spawn(move || check(columns));
        }
    });
}

/// Once there, a step keeps its line until the result.
#[track_caller]
fn lines_never_move(terminal: &Terminal) {
    let mut places = [None; STEPS.len()];
    for picture in &terminal.pictures {
        let Some((_, shown)) = picture.split_once(START) else {
            continue;
        };
        for (step, place) in STEPS.iter().zip(&mut places).skip(1) {
            let now = shown.lines().position(|line| line.starts_with(step));
            assert!(place.is_none() || *place == now, "{step}: {picture}");
            *place = now;
        }
    }
    assert!(places[1..].iter().all(Option::is_some), "{places:?}");
}

#[test]
fn the_steps_go_if_only_the_result_is_wanted() {
    let demo = full_demo();
    let first = |words: &str, rows: u16| {
        let (_, left) = Session::purgd(&demo, words, 80, rows).end();
        left[0].clone()
    };
    let quiet = first("scan -q", 24);
    assert!(quiet.trim_start().starts_with("Safe to clean"), "{quiet}");
    assert_eq!(first("scan --json", 24), "{");
    assert!(first("explain nothing-like-it", 24).starts_with("✕  "));
    // A low window needs its lines for the result.
    assert!(first("scan", 12).starts_with("✓  Scanned "));
    assert!(first("scan", 23).starts_with("✓  Scanned "));
    assert!(first("scan", 24).starts_with(STEPS[1]));
}

/// The lines after the command, of what is on the screen.
fn shown(terminal: &Terminal) -> Vec<String> {
    shown_in(&terminal.text())
}

fn shown_in(text: &str) -> Vec<String> {
    let (_, shown) = text.rsplit_once(START).unwrap();
    shown.lines().map(str::to_owned).collect()
}

/// In every picture after the question, each row is where it was, and nothing is empty.
#[track_caller]
fn rows_stay_from(first: usize, rows: &[String], terminal: &Terminal) {
    for picture in &terminal.pictures[first..] {
        let (_, picture) = picture.rsplit_once(START).unwrap();
        let lines: Vec<_> = picture.lines().collect();
        for (i, row) in rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.contains("Item"))
        {
            let name = |line: &str| line.chars().skip(9).collect::<String>();
            assert!(name(lines[i]).starts_with(&name(row)[..20]), "{picture}");
        }
    }
}

#[test]
fn after_a_yes_the_list_stays_and_says_what_happened() {
    let demo = long_demo();
    let mut session = Session::purgd(&demo, "clean", 100, 50);
    session.wait_for("to the Trash?");
    // The first one stays.
    session.press(" ");
    session.wait_for("23 items");
    // It is no longer what was scanned.
    fs::rename(demo.path("f15"), demo.path("old")).unwrap();
    fs::create_dir(demo.path("f15")).unwrap();
    let before = shown(&session.terminal);
    let first = session.terminal.pictures.len();
    session.press("\r");
    assert_eq!(session.finish().code(), Some(1));
    rows_stay_from(first, &before, &session.terminal);
    let after = shown(&session.terminal);
    let text = after.join("\n");
    let question = before.iter().position(|line| line.starts_with("?  Move"));
    let question = question.unwrap();
    assert!(after[question].starts_with("✓  Moved "), "{text}");
    assert!(
        after[question].ends_with(", 22 items, to the Trash"),
        "{text}"
    );
    // Nothing comes after the result.
    assert_eq!(after.len(), question + 1, "{text}");
    assert!(
        !text.contains("[ Move to Trash ]") && !text.contains("toggles"),
        "{text}"
    );
    let signs = |sign: &str| {
        after
            .iter()
            .filter(|line| line[..].starts_with(sign))
            .count()
    };
    let all = (
        signs("     ✓ "),
        signs("     ✕ "),
        signs("    [ ]"),
        signs("    [✓]"),
    );
    assert_eq!(all, (22, 1, 1, 0), "{text}");
    // Its reason is in its row, and nowhere else.
    let failed = after.iter().find(|line| line.contains("Item 15")).unwrap();
    assert!(failed.contains("✕") && !failed.contains("~/f15"), "{text}");
    assert!(!text.contains("left as is"), "{text}");
}

#[test]
fn a_long_list_scrolls_along_and_says_what_is_not_shown() {
    let check = |words: &str| {
        let demo = long_demo();
        let is_asked = words == "clean";
        let new_gate = || Gate::new(&demo, long_rules());
        // Without a question, purgd has to wait from the start, where it reads the rules too.
        let mut gate = (!is_asked).then(new_gate);
        let changed = ["f10", "f13", "f16", "f19", "f22", "f25", "f28"];
        let mut session = Session::purgd(&demo, words, 100, 24);
        if is_asked {
            session.wait_for("to the Trash?");
            for name in changed {
                fs::rename(demo.path(name), demo.path(&format!("old-{name}"))).unwrap();
                fs::create_dir(demo.path(name)).unwrap();
            }
            gate = Some(new_gate());
            session.press("\r");
        } else {
            session.let_go(gate.as_ref().unwrap());
        }
        let gate = gate.unwrap();
        // The next one is always there. It moves in the order of the list, so that only goes down.
        let mut tops = Vec::new();
        for done in 0..24 {
            session.wait_for(&progress(done));
            let text = session.terminal.text();
            let next = format!("Item {}", done + 6);
            assert!(done < 4 || text.contains(&next), "no {next}: {text}");
            tops.extend(top(&text));
            session.let_go(&gate);
        }
        // What changed couldn't move.
        assert_eq!(session.finish().code(), Some(is_asked.into()));
        tops.dedup();
        assert!(
            tops.len() > 3 && tops.is_sorted_by(|a, b| a < b),
            "{tops:?}"
        );
        let after = shown(&session.terminal);
        let text = after.join("\n");
        let result = after.iter().position(|line| line.starts_with("✓  Moved "));
        let result = result.unwrap();
        // The first line is the command.
        assert!(result <= 23, "{text}");
        let rows = after.iter().filter(|line| {
            [" cache", "Thumbnails", "Item "]
                .iter()
                .any(|name| line.contains(name))
        });
        let rows = rows.count();
        let hidden = format!("{} more not shown", 24 - rows);
        assert!(rows < 24 && text.contains(&hidden), "{text}");
        if is_asked {
            let inside = after[..result].iter().filter(|line| line.contains(" ✕ "));
            let below = after[result..]
                .iter()
                .filter(|line| line.starts_with("✕  "));
            let (inside, below) = (inside.count(), below.count());
            assert_eq!(below, (changed.len() - inside).min(3), "{text}");
            let more = changed.len() - inside - below;
            let more = (more > 0).then(|| format!("{more} more left as is."));
            assert!(more.is_none_or(|more| text.contains(&more)), "{text}");
        }
        assert!(!text.contains("↑↓"), "{text}");
    };
    thread::scope(|scope| {
        for words in ["clean", "clean --yes"] {
            scope.spawn(move || check(words));
        }
    });
}

/// The first `Item` in a picture.
fn top(picture: &str) -> Option<u32> {
    let (_, name) = picture.split_once("Item ")?;
    name[..2].parse().ok()
}

#[test]
fn ctrl_c_before_the_first_one_moved_changes_nothing() {
    let demo = copy_demo();
    let words = "clean --review ~/Downloads/v.mp4";
    let mut session = Session::purgd(&demo, words, 100, 40);
    session.wait_for("to the Trash?");
    let gate = Gate::new(&demo, String::new());
    // Together, so that Ctrl+C is there when purgd looks at the keys after the first picture.
    session.press(&format!("\r{CTRL_C}"));
    let second = format!("{}  Moving to the Trash", SPINNER[1]);
    session.wait_until(&second, |terminal| {
        let mut pictures = terminal.pictures.iter();
        pictures.any(|picture| picture.contains(&second) && picture.contains("0 of 1"))
    });
    // If Ctrl+C was faster than the first check, it ended without one.
    session.let_go(&gate);
    let (status, left) = session.end();
    assert_eq!(status.code(), Some(130));
    let text = left.join("\n");
    let row = left.iter().find(|line| line.contains("v.mp4")).unwrap();
    assert!(!row.contains('✕') && text.contains("    [✓]"), "{text}");
    let end = [
        "Nothing was moved.",
        "!  Stopped. The rest stays where it was.",
    ];
    assert_eq!(left[left.len() - 2..], end, "{text}");
    assert!(demo.path("Downloads/v.mp4").exists());
}

#[test]
fn a_window_that_gets_smaller_during_the_moves_leaves_one_list() {
    let check = |columns: u16, rows: u16| {
        let demo = long_demo();
        let mut session = Session::purgd(&demo, "clean", 100, 50);
        session.wait_for("to the Trash?");
        let gate = Gate::new(&demo, long_rules());
        session.press("\r");
        session.wait_for(&progress(0));
        session.let_go(&gate);
        session.wait_for(&progress(1));
        let first = session.terminal.pictures.len();
        session.resize(columns, rows);
        let split = |lines: Vec<String>| {
            let plan = lines.iter().rposition(|line| line.starts_with("   Plan"));
            let below = lines[plan.unwrap()..].to_vec();
            (plan.unwrap(), below)
        };
        let fits = |lines: &[String]| {
            let mut widths = lines.iter().map(|line| line.chars().count());
            lines.len() < rows.into() && widths.all(|width| width <= columns.into())
        };
        let is_new = |text: &str| fits(&split(shown_in(text)).1);
        session.wait_until("a picture that fits", |terminal| is_new(&terminal.text()));
        assert!(session.terminal.text().contains(&progress(1)));
        session.let_all_go(&gate);
        assert!(session.finish().success());
        // What was above the smaller window before that is out of reach, for every program.
        let pictures = &session.terminal.pictures[first..];
        let old = pictures.iter().take_while(|text| !is_new(text)).last();
        let before = shown_in(old.unwrap()).len();
        let out_of_reach = before - (usize::from(rows) - 1);

        let left = shown(&session.terminal);
        let text = left.join("\n");
        let (above, list) = split(left);
        assert!(
            fits(&list) && above <= out_of_reach + 1,
            "{above} of {before}: {text}"
        );
        assert!(
            list.last().unwrap().ends_with("items, to the Trash"),
            "{text}"
        );
        assert!(list.join("\n").contains("more not shown"), "{text}");
    };
    thread::scope(|scope| {
        for (columns, rows) in [(60, 30), (45, 24), (80, 12)] {
            scope.spawn(move || check(columns, rows));
        }
    });
}

#[test]
fn ctrl_c_halfway_shows_what_moved_and_what_did_not() {
    let demo = long_demo();
    let mut session = Session::purgd(&demo, "clean", 100, 50);
    session.wait_for("to the Trash?");
    let gate = Gate::new(&demo, long_rules());
    session.press("\r");
    let mut done = 0;
    session.wait_for(&progress(0));
    while session.let_go(&gate) {
        done += 1;
        let progress = progress(done);
        session.wait_until(&progress, |terminal| {
            let text = terminal.text();
            text.contains(&progress) || text.contains("Stopped.")
        });
        // The first items are others.
        if done == 6 {
            session.press(CTRL_C);
        }
    }
    assert_eq!(session.finish().code(), Some(130));
    let after = shown(&session.terminal);
    let text = after.join("\n");
    assert!(
        text.contains("!  Stopped. The rest stays where it was."),
        "{text}"
    );
    let mut moved = 0;
    for i in 10..30 {
        let row = after
            .iter()
            .find(|line| line.contains(&format!("Item {i}")));
        let is_moved = row.unwrap().starts_with("     ✓ ");
        assert!(is_moved || row.unwrap().starts_with("    [✓]"), "{text}");
        assert_eq!(demo.path(&format!("f{i}")).exists(), !is_moved, "{text}");
        moved += usize::from(is_moved);
    }
    // None after the last one that was let go.
    assert!(moved == done - 4 && moved < 20, "{moved} of {done}: {text}");
}

/// How many items are in the Trash.
fn moved(demo: &Demo) -> usize {
    let files = fs::read_dir(demo.path(".local/share/Trash/files"));
    files.map_or(0, |files| files.count())
}

/// Ctrl+C while the third item moves. Nobody reads keys, so it is a signal.
fn stop_at_third(demo: &Demo, words: &str) -> (ExitStatus, Vec<String>) {
    let gate = Gate::new(demo, long_rules());
    let mut session = Session::purgd(demo, words, 100, 50);
    // The first time is before the scan.
    let rules = session.waiting(&gate).unwrap();
    session.give(rules, &gate);
    let mut done = 0;
    loop {
        let Some(rules) = session.waiting(&gate) else {
            break session.end();
        };
        if done == 2 {
            session.send(Signal::INT);
        }
        session.give(rules, &gate);
        done += 1;
    }
}

#[test]
fn ctrl_c_without_keys_finishes_the_item_and_says_what_moved() {
    for words in ["without colours: clean --yes", "without keys: clean --yes"] {
        let demo = long_demo();
        let (status, left) = stop_at_third(&demo, words);
        let text = left.join("\n");
        assert_eq!(status.code(), Some(130), "{words}: {text}");
        let moved = moved(&demo);
        assert!((3..24).contains(&moved), "{words}: {text}");
        assert!(
            text.contains(&format!(", {moved} items, to the Trash")),
            "{text}"
        );
        assert!(
            text.ends_with("!  Stopped. The rest stays where it was."),
            "{text}"
        );
        // The log knows how all of them ended.
        let history = demo.engine.history().unwrap();
        assert!(history.runs.iter().all(|run| run.is_known), "{words}");
        assert_eq!(history.runs[0].items.len(), moved, "{words}");
    }
}

#[test]
fn json_has_every_item_after_ctrl_c() {
    let demo = long_demo();
    let (status, left) = stop_at_third(&demo, "without colours: clean --yes --json");
    assert_eq!(status.code(), Some(130), "{left:#?}");
    let json: serde_json::Value = serde_json::from_str(&left.join("\n")).unwrap();
    let list = |name: &str| json[name].as_array().unwrap().clone();
    let (moved, left) = (list("moved"), list("left"));
    assert!(moved.len() >= 3 && moved.len() + left.len() == 24, "{json}");
    assert!(
        left.iter().all(|item| item["reason"] == "Stopped."),
        "{json}"
    );
    for item in left {
        assert!(
            fs::exists(item["path"].as_str().unwrap()).unwrap(),
            "{item}"
        );
    }
}

#[test]
fn a_second_ctrl_c_without_keys_ends_it_at_once() {
    let demo = long_demo();
    let gate = Gate::new(&demo, long_rules());
    let mut session = Session::purgd(&demo, "without colours: clean --yes", 100, 50);
    let rules = session.waiting(&gate).unwrap();
    session.give(rules, &gate);
    let _never_answered = session.waiting(&gate).unwrap();
    // The first one can still be on its way when the second comes, and then they count as one.
    let start = Instant::now();
    while session.child.try_wait().unwrap().is_none() {
        session.send(Signal::INT);
        session.read(Duration::from_millis(10));
        assert!(start.elapsed() < Duration::from_secs(30), "still running");
    }
    assert_eq!(session.finish().signal(), Some(Signal::INT.as_raw()));
}

#[test]
fn low_windows_and_quiet_only_get_the_short_result() {
    for (words, columns, rows) in [("clean --yes", 100, 23), ("clean --yes -q", 100, 40)] {
        let (status, left) = Session::purgd(&Demo::new(), words, columns, rows).end();
        assert!(
            status.success() && left[0].starts_with("✓  Moved "),
            "{left:#?}"
        );
    }
    // The question already said what isn't included.
    let demo = Demo::new();
    let mut session = Session::purgd(&demo, "clean", 100, 23);
    session.wait_for("to the Trash?");
    session.press("\r");
    let (_, left) = session.end();
    assert!(
        left.len() == 1 && left[0].starts_with("✓  Moved "),
        "{left:#?}"
    );
    // Without colours there is no progress, but the list stays.
    let words = "without colours: clean --yes";
    let (_, left) = Session::purgd(&Demo::new(), words, 100, 45).end();
    let moved = left.iter().filter(|line| line.contains(" ✓  ")).count();
    assert!(left[0].contains("Plan") && moved == 4, "{left:#?}");
}

/// What goes to stderr doesn't know about the picture.
#[test]
fn warnings_and_errors_take_the_place_of_a_picture() {
    let now = SystemTime::now();
    let fixture = Fixture::new().file("me/.npm/_cacache/a", 3_000_000, now);
    let engine = Demo::engine_in(fixture.root());
    let demo = Demo { fixture, engine };
    // Nothing can be saved or moved.
    fs::write(demo.path(".local"), "").unwrap();
    let (_, left) = Session::purgd(&demo, "scan", 100, 30).end();
    let (steps, below) = left.split_at(STEPS.len() - 1);
    let mut pairs = steps.iter().zip(&STEPS[1..]);
    assert!(
        pairs.all(|(line, step)| line.starts_with(step)),
        "{left:#?}"
    );
    assert!(
        below[0].starts_with("!  This scan wasn't saved."),
        "{left:#?}"
    );

    let mut session = Session::purgd(&demo, "without colours: clean", 100, 30);
    session.wait_for("to the Trash?");
    session.press("\r");
    let (_, left) = session.end();
    assert!(left[0].starts_with("Can't create "), "{left:#?}");

    let mut session = Session::purgd(&demo, "failure", 100, 30);
    session.wait_for("Yes");
    session.press("\r");
    assert_eq!(session.end().1, ["It failed."]);
}

#[test]
fn a_no_to_deleting_keeps_what_was_ticked() {
    let demo = full_demo();
    let mut session = Session::purgd(&demo, "trash", 80, 24);
    session.wait_for("q leave");
    session.press(" ");
    session.wait_for("Restore 1");
    session.press("d");
    session.wait_for("Keep them");
    // The question is about one item, and the picker isn't there too.
    let text = session.terminal.text();
    assert!(
        text.contains("?  Delete 1 item, ") && !text.contains("q leave"),
        "{text}"
    );
    session.press("\r");
    session.wait_for("Restore 1");
    session.press(ESCAPE);
    let (status, left) = session.end();
    assert!(status.success() && left.is_empty(), "{left:#?}");
}

/// The rows of a list with a cursor, without what is around them.
fn rows_of(session: &Session) -> Vec<String> {
    let lines = shown(&session.terminal).into_iter();
    lines.filter(|line| line.contains("  ~/f")).collect()
}

#[test]
fn the_trash_changes_in_its_place_and_keeps_the_cursor() {
    let demo = Demo::with_rules(&long_rules());
    fill(&demo);
    assert!(demo.plain("clean --yes f10 f11 f12 f13 f14").is_done);
    let mut session = Session::purgd(&demo, "trash", 100, 40);
    session.wait_for("q leave");
    let start = shown(&session.terminal);
    let place = |lines: &[String], text: &str| lines.iter().position(|line| line.contains(text));
    let names = |rows: &[String]| -> Vec<String> {
        let names = rows.iter().map(|row| row.split_once("~/").unwrap().1);
        names.map(|name| name[..3].to_owned()).collect()
    };
    let before = names(&rows_of(&session));
    assert_eq!(before.len(), 5);
    let [second, failing] = [1, 3].map(|i| before[i].clone());
    // Something else is there now, so this one can't come back.
    fs::create_dir(demo.path(&failing)).unwrap();
    session.press(&("\x1b[B".repeat(3) + " "));
    session.wait_for("Restore 1");
    // The cursor stays on the second.
    session.press(&("\x1b[A".repeat(2) + " "));
    session.wait_for("Restore 2");
    let buttons = place(&shown(&session.terminal), "Restore 2");
    let first = session.terminal.pictures.len();
    session.press("r");
    session.wait_for("✓  Restored ");
    let after = shown(&session.terminal);
    let text = after.join("\n");
    // The rows and the keys are where they were, and the result is where the choice was.
    assert_eq!(place(&after, "q leave"), place(&start, "q leave"), "{text}");
    assert_eq!(place(&after, "✓  Restored "), buttons, "{text}");
    assert!(
        text.contains("1 item") && !text.contains("Restore 2"),
        "{text}"
    );
    let row = |name: &str| {
        let row = place(&start, &format!("~/{name}")).unwrap();
        after[row].clone()
    };
    assert!(
        row(&second).contains("› ") && row(&second).contains(" ✓ "),
        "{text}"
    );
    assert!(row(&failing).contains(" ✕ "), "{text}");
    assert!(!row(&failing).contains(&format!("~/{failing}  ")), "{text}");
    assert!(demo.path(&second).exists());
    for picture in &session.terminal.pictures[first..] {
        let lines = shown_in(picture);
        assert_eq!(
            place(&lines, "q leave"),
            place(&start, "q leave"),
            "{picture}"
        );
    }

    // Nothing happens to a finished row, and the next one takes its place.
    session.press(" ");
    session.wait_until("a list without it", |terminal| {
        !terminal.text().contains("✓  Restored ")
    });
    let rows = rows_of(&session);
    assert_eq!(rows.len(), 4, "{rows:#?}");
    assert!(names(&rows).contains(&failing) && !names(&rows).contains(&second));
    let here = rows.iter().position(|row| row.contains('›'));
    assert_eq!(here, Some(1), "{rows:#?}");
    assert!(!rows.concat().contains("[✓]"), "{rows:#?}");

    // What happened stays, also what didn't work.
    session.press("q");
    let (status, left) = session.end();
    assert!(!status.success());
    assert!(left[0].starts_with("✓  Restored ") && left[0].ends_with(", 1 item"));
    assert!(
        left[1].starts_with(&format!("✕  ~/{failing}: ")),
        "{left:#?}"
    );
    assert_eq!(left.len(), 2, "{left:#?}");
}

/// Nothing moves before the log knows, so holding the log holds the first item.
#[test]
fn ctrl_c_while_restoring_says_what_came_back() {
    let demo = Demo::with_rules(&long_rules());
    fill(&demo);
    assert!(demo.plain("clean --yes f10 f11 f12").is_done);
    let mut session = Session::purgd(&demo, "trash", 100, 40);
    session.wait_for("q leave");
    session.press(" \x1b[B \x1b[B ");
    session.wait_for("Restore 3");
    let log = Connection::open(demo.path(".local/share/purgd/purgd.db")).unwrap();
    log.execute_batch("BEGIN IMMEDIATE").unwrap();
    // Together, so that Ctrl+C is there when purgd looks at the keys after the first picture.
    session.press(&format!("r{CTRL_C}"));
    let second = format!("{}  Restoring", SPINNER[1]);
    session.wait_until(&second, |terminal| {
        let mut pictures = terminal.pictures.iter();
        pictures.any(|picture| picture.contains(&second) && picture.contains("0 of 3"))
    });
    log.execute_batch("ROLLBACK").unwrap();
    let (status, left) = session.end();
    assert_eq!(status.code(), Some(130));
    let back = ["f10", "f11", "f12"]
        .iter()
        .filter(|name| demo.path(name).exists());
    // What was started is finished. If Ctrl+C was faster than that, nothing was.
    let (first, stopped) = match back.count() {
        0 => (None, "!  Stopped. 0 items done, 3 items left in the Trash."),
        1 => (
            Some(", 1 item"),
            "!  Stopped. 1 item done, 2 items left in the Trash.",
        ),
        more => panic!("{more} came back: {left:#?}"),
    };
    assert_eq!(left.last().unwrap(), stopped);
    assert_eq!(left.len(), 1 + first.iter().count(), "{left:#?}");
    let is_told = |end| left[0].starts_with("✓  Restored ") && left[0].ends_with(end);
    assert!(first.is_none_or(is_told), "{left:#?}");
}

#[test]
fn deleting_in_the_list_asks_and_comes_back_to_it() {
    let demo = Demo::with_rules(&long_rules());
    fill(&demo);
    assert!(demo.plain("clean --yes f10 f11").is_done);
    let mut session = Session::purgd(&demo, "trash", 100, 40);
    session.wait_for("q leave");
    session.press(" ");
    session.wait_for("Restore 1");
    session.press("d");
    session.wait_for("Keep them");
    session.press("\x1b[D\r");
    session.wait_for("✓  Deleted ");
    let rows = shown(&session.terminal).join("\n");
    assert!(rows.contains("q leave") && rows.contains("›  ✓ "), "{rows}");
    // Up goes to the row above, or else to the one that is left.
    session.press("\x1b[A");
    session.wait_until("the other one", |terminal| {
        !terminal.text().contains("✓  Deleted ")
    });
    let rows = rows_of(&session);
    assert!(rows.len() == 1 && rows[0].contains('›'), "{rows:#?}");
    session.press(" r");
    let (status, left) = session.end();
    assert!(status.success());
    assert!(left[0].starts_with("✓  Deleted "), "{left:#?}");
    assert!(left[1].starts_with("✓  Restored "), "{left:#?}");
    assert_eq!(left[2..], ["The Trash is empty."]);
}

#[test]
fn what_was_restored_is_told_before_a_later_error() {
    let demo = Demo::with_rules(&long_rules());
    fill(&demo);
    assert!(demo.plain("clean --yes f10 f11").is_done);
    let mut session = Session::purgd(&demo, "trash", 100, 40);
    session.wait_for("q leave");
    session.press(" r");
    session.wait_for("✓  Restored ");
    // Without its log, purgd doesn't restore anything.
    let log = demo.path(".local/share/purgd/purgd.db");
    fs::remove_file(&log).unwrap();
    fs::create_dir(&log).unwrap();
    session.press("x r");
    let (status, left) = session.end();
    assert!(!status.success());
    assert!(left[0].starts_with("✓  Restored "), "{left:#?}");
    assert!(left[1].starts_with("✕  "), "{left:#?}");
}

#[test]
fn a_long_delete_list_scrolls_and_stays_with_its_result() {
    let demo = full_demo();
    let mut session = Session::purgd(&demo, "trash delete", 80, 24);
    session.wait_for("Keep them");
    for _ in 0..23 {
        session.press("\x1b[B");
        session.wait_for_pictures(1);
        let text = session.terminal.text();
        let has_all = ["24 items", "This can't be undone.", "[ Keep them ]", "›"];
        assert!(has_all.iter().all(|part| text.contains(part)), "{text}");
    }
    session.press("\x1b[D\r");
    let (status, left) = session.end();
    assert!(status.success());
    let last = left.last().unwrap();
    assert!(last.starts_with("✓  Deleted ") && last.ends_with(", 24 items"));
    let text = left.join("\n");
    let done = left.iter().filter(|line| line.trim().starts_with("✓ "));
    // The result has the same sign.
    let hidden = format!("{} more not shown", 24 - (done.count() - 1));
    assert!(left.len() < 24 && text.contains(&hidden), "{text}");
    assert!(
        !text.contains("Keep them") && !text.contains("undone"),
        "{text}"
    );

    // Without room for the list only the result is left.
    let demo = full_demo();
    let mut session = Session::purgd(&demo, "trash delete", 80, 23);
    session.wait_for("Keep them");
    session.press("\x1b[D\r");
    let (_, left) = session.end();
    assert!(
        left.len() == 1 && left[0].starts_with("✓  Deleted "),
        "{left:#?}"
    );
}

#[test]
fn a_window_that_gets_narrower_leaves_nothing_behind() {
    let demo = full_demo();
    for (words, ready) in [
        ("clean", "to the Trash?"),
        ("trash", "q leave"),
        ("slow", "step"),
    ] {
        let mut session = Session::purgd(&demo, words, 100, 30);
        session.wait_for(ready);
        for columns in [70, 50, 90] {
            session.resize(columns, 30);
            // The picture from before has the same words, so they don't say that it was replaced.
            let is_drawn = |terminal: &Terminal| {
                let text = terminal.text();
                let lines = text.lines().skip_while(|line| *line != START);
                let widest = lines.map(|line| line.chars().count()).max();
                text.matches(ready).count() == 1 && widest < Some(columns.into())
            };
            let what = format!("{words}, once and {columns} wide");
            session.wait_until(&what, is_drawn);
        }
        session.press(CTRL_C);
        let (status, left) = session.end();
        assert!(status.code() == Some(130) && left.len() <= 1, "{left:#?}");
    }
}

#[test]
fn stopping_and_going_on_draws_it_again() {
    let demo = full_demo();
    for is_key in [false, true] {
        let mut command = inside_command(&demo, "trash");
        // Ctrl+Z is for the whole group, and the tests are in ours.
        command.process_group(0);
        let mut session = Session::new(command, 80, 24);
        session.wait_for("q leave");
        match is_key {
            true => session.press(CTRL_Z),
            false => session.send(Signal::TSTP),
        }
        let state = format!("/proc/{}/stat", session.child.id());
        let start = Instant::now();
        while !fs::read_to_string(&state).unwrap().contains(") T ") {
            thread::sleep(Duration::from_millis(10));
            assert!(start.elapsed() < Duration::from_secs(30), "still running");
        }
        session.is_as_before();
        assert!(session.terminal.text().trim_end().ends_with(START));
        session.terminal.read(b"Stopped\r\n");
        session.send(Signal::CONT);
        session.wait_for("q leave");
        session.press(ESCAPE);
        let (status, left) = session.end();
        assert!(status.success());
        assert_eq!(left, ["Stopped"]);
    }
}

/// In a container purgd can be process 1, which signals don't end by themselves. CI runs this one
/// with sudo.
#[test]
fn as_process_1_signals_end_it_with_their_code() {
    let ways = [
        "unshare --pid --fork --mount-proc",
        "bwrap --dev-bind / / --unshare-pid --as-pid-1 --proc /proc",
    ];
    let command = |way: &str| {
        let mut words = way.split(' ');
        let mut command = Command::new(words.next().unwrap());
        command.args(words);
        command
    };
    let works = |way: &&&str| {
        let done = command(way).arg("true").output();
        done.is_ok_and(|done| done.status.success())
    };
    let Some(way) = ways.iter().find(works) else {
        eprintln!("skipped: a new list of processes needs root or bwrap");
        return;
    };
    for signal in [Signal::TERM, Signal::HUP, Signal::INT, Signal::QUIT] {
        let mut command = command(way);
        command.arg(env::current_exe().unwrap());
        command.args(["--exact", "pty_tests::inside", "--ignored", "--nocapture"]);
        command.env("ROOT", "/").env("WORDS", "slow");
        let mut session = Session::new(command, 80, 24);
        session.wait_for("step");
        let outside = session.child.id();
        let inside = fs::read_to_string(format!("/proc/{outside}/task/{outside}/children"));
        let inside = inside.unwrap().trim().parse().unwrap();
        kill_process(Pid::from_raw(inside).unwrap(), signal).unwrap();
        let (status, left) = session.end();
        assert_eq!(status.code(), Some(128 + signal.as_raw()), "{left:#?}");
        assert!(left.is_empty(), "{left:#?}");
    }
}

#[test]
fn a_stopped_installer_leaves_nothing_running() {
    let script = include_str!("../../../install.sh");
    // A signal can come before the script knows what it started.
    let slow = script.replace("    pid=$!\n", "    sleep 0.3\n    pid=$!\n");
    assert_ne!(script, slow);
    let start = |fixture: &Fixture, script: &str, curl: &str| {
        let path = fixture.root().join("install.sh");
        fs::write(&path, script).unwrap();
        let bin = fixture.root().join("bin");
        fs::write(bin.join("curl"), format!("#!/bin/sh\n{curl}\n")).unwrap();
        fs::set_permissions(bin.join("curl"), fs::Permissions::from_mode(0o755)).unwrap();
        let mut command = Command::new("sh");
        command.arg(path).env("HOME", fixture.root());
        command.env("TMPDIR", fixture.root().join("tmp"));
        let path = env::var("PATH").unwrap();
        command.env("PATH", format!("{}:{path}", bin.display()));
        command.env_remove("PURGD_INSTALL_DIR");
        Session::new(command, 80, 24)
    };
    let is_clean = |fixture: &Fixture| {
        let mut left = fs::read_dir(fixture.root().join("tmp")).unwrap();
        left.next().is_none() && !fixture.root().join(".local").exists()
    };
    for (signal, code, script, shown) in [
        (Signal::INT, 130, script, "Downloading"),
        (Signal::TERM, 143, script, "Downloading"),
        (Signal::HUP, 129, script, "Downloading"),
        (Signal::TERM, 143, &slow, "Found"),
    ] {
        let fixture = Fixture::new().dir("bin").dir("tmp");
        let pid = fixture.root().join("pid");
        let curl = format!("echo $$ > '{}'\nexec sleep 60", pid.display());
        let mut session = start(&fixture, script, &curl);
        session.wait_for(shown);
        while fs::read_to_string(&pid).is_ok_and(|text| text.is_empty()) || !pid.exists() {
            thread::sleep(Duration::from_millis(10));
        }
        session.send(signal);
        let (status, left) = session.end();
        assert_eq!(status.code(), Some(code), "{left:#?}");
        let last = match code {
            130 => "✕  Stopped. Nothing was installed.",
            _ => "✓  Found your system",
        };
        assert!(left.last().unwrap().starts_with(last), "{left:#?}");
        let pid = fs::read_to_string(&pid).unwrap();
        assert!(!fs::exists(format!("/proc/{}", pid.trim())).unwrap());
        assert!(is_clean(&fixture));
    }
    let fixture = Fixture::new().dir("bin").dir("tmp");
    let curl = "echo 'curl: (6) Could not resolve host: github.com' >&2; exit 6";
    let (status, left) = start(&fixture, script, curl).end();
    let text = left.join("\n");
    let reason = "\n✕  The download failed. Could not resolve host: github.com\n";
    assert!(status.code() == Some(1) && text.contains(reason), "{text}");
    assert!(is_clean(&fixture));
}

/// The path is what somebody decides by, so it can't only be there with a gap in the middle.
#[test]
fn the_whole_path_is_there_before_deleting_for_good() {
    let long = format!("{}/{}", "long-folder-".repeat(9), "日本語 name ".repeat(9));
    let long = long.trim_end();
    let rules = format!("[[entry]]\npath = '~/{long}'\nverdict = 'safe'\n");
    let demo = Demo::with_rules(&rules);
    fs::create_dir_all(demo.path(long)).unwrap();
    fs::write(demo.path(long).join("a"), vec![1; 5_000_000]).unwrap();
    assert!(demo.plain("clean --yes").is_done);
    for columns in [100, 60, 40] {
        let mut session = Session::purgd(&demo, "trash delete", columns, 40);
        session.wait_for("Keep them");
        // Where each line is, without what is said about the row with the cursor.
        let places = |text: &str| {
            let start = |line: &str| line.chars().skip(4).take(12).collect::<String>();
            let place = |part| text.lines().position(|line| line.contains(part)).unwrap();
            (
                start(text.lines().nth(2).unwrap()),
                place(".npm"),
                place("Keep them"),
            )
        };
        let first = session.terminal.text();
        let below = |text: &str| {
            let lines = text.lines().skip_while(|line| !line.contains("thumbnails"));
            let lines = lines.skip(1).take_while(|line| !line.contains("?  Delete"));
            lines
                .map(|line| line.strip_prefix("  ").unwrap_or(line))
                .collect::<String>()
        };
        assert_eq!(below(&first), format!("~/{long}"), "{first}");
        session.press("\x1b[B");
        session.wait_for_pictures(1);
        let second = session.terminal.text();
        assert_eq!(below(&second), "~/.npm/_cacache", "{second}");
        assert_eq!(places(&first), places(&second));
        session.press(ESCAPE);
        session.end();
    }
    // Only if it says something new.
    assert!(demo.plain("trash restore npm pip yarn thumbnails").is_done);
    assert!(demo.plain("clean pip --yes").is_done);
    let mut session = Session::purgd(&demo, "trash delete pip", 100, 40);
    session.wait_for("Keep them");
    assert_eq!(session.terminal.text().matches(".cache/pip").count(), 1);
    session.press("\x1b[D\r");
    let (status, left) = session.end();
    assert!(status.success() && left.len() == 3, "{left:#?}");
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
    assert!(row.unwrap().contains("not by purgd"), "{listed}");

    let mut session = Session::purgd(&demo, "trash delete", 100, 40);
    session.wait_for("Keep them");
    let text = session.terminal.text();
    assert!(
        text.contains("Delete 4 items, ") && !text.contains("photo"),
        "{text}"
    );
    session.press("\x1b[D\r");
    assert!(session.finish().success());
    assert_eq!(fs::read_to_string(&theirs).unwrap(), "photo");
    assert_eq!(moved(&demo), 1);
}
