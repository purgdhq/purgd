//! What stays in a real terminal. The program in it is this test binary with a made-up home, as
//! purgd itself would read the whole computer.

use std::fs::{self, File};
use std::io::{Read, Write, stdin};
use std::os::fd::AsFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio, exit};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};
use std::{env, mem, thread};

use clap::Parser;
use purgd_core::engine::Failure;
use purgd_core::platform::OpenFiles;
use purgd_fixtures::{Fixture, start};
use rusqlite::Connection;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{CWD, Mode, OFlags, mkfifoat, open};
use rustix::io::{Errno, ioctl_fionread};
use rustix::process::{Pid, Signal, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::stdio::dup2_stdin;
use rustix::termios::{
    LocalModes, OptionalActions, Termios, Winsize, tcgetattr, tcsetattr, tcsetwinsize, ttyname,
};

use crate::keys::Key;
use crate::screen::picture::SPINNER;
use crate::screen::{Screen, plain};
use crate::tests::{Demo, rules_for_filled};
use crate::{Cli, finish, obey};

/// Only a hang takes so long, also on a busy computer.
const MOST_WAIT: Duration = Duration::from_secs(120);
const START: &str = "$ purgd";
const ESCAPE: &str = "\x1b";
const CTRL_C: &str = "\x03";
const CTRL_Z: &str = "\x1a";
/// What a terminal answers that only says its type.
const NO_BACKGROUND: &str = "\x1b[?6c";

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
            let picture = |_: &(), _: &Screen| vec![vec![plain("Yes")]];
            screen.pick(&mut (), &picture, &|_, key| {
                (key == Key::Enter).then_some(())
            });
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
            let words = without.unwrap_or(words);
            let slowly = words.strip_prefix("slowly: ");
            let words = slowly.unwrap_or(words).split(' ');
            let words = ["purgd"].into_iter().chain(words);
            let cli = Cli::try_parse_from(words).unwrap();
            screen.options = cli.options;
            let mut engine = Demo::engine_in(root.into());
            if slowly.is_some() {
                engine.open_files = || {
                    thread::sleep(Duration::from_secs(1));
                    OpenFiles::current()
                };
            }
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
        let mut command = inside_command(this_program(), &fixture.root().join(root), words);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let output = start(&mut command).unwrap().wait_with_output().unwrap();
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
    /// What is below while another screen is shown.
    below: Vec<Vec<char>>,
    below_at: (usize, usize),
    /// How many of our own marks came back, see `Session::read_all`.
    marks: usize,
    /// How often it was asked for its background.
    questions: usize,
    /// What was drawn on a shade since the last picture began, and its colour.
    shaded: String,
    shade: Option<String>,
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
                Some('\x1b') if chars.as_str().starts_with(']') => {
                    let code = chars.as_str().split_once('\x07');
                    if let Some((code, rest)) = code {
                        assert_eq!(code, "]11;?");
                        self.questions += 1;
                        chars = rest.chars();
                    }
                    code.is_some()
                }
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
                if self.shade.is_some() {
                    self.shaded.push(c);
                }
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
            self.shaded.clear();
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
            ("?1049", 'h') => {
                (self.below, self.below_at) = (self.rows.clone(), self.at);
                self.rows.iter_mut().for_each(Vec::clear);
            }
            ("?1049", 'l') => (self.rows, self.at) = (mem::take(&mut self.below), self.below_at),
            ("?7", 'h' | 'l') => self.is_wrapping = end == 'h',
            ("", 'K') => self.rows[*y].truncate(*x),
            (_, 'm') => self.shade = code.split_once("48;5;").map(|(_, shade)| shade.to_owned()),
            // For its type, which the session answers.
            ("", 'c') => return true,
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

/// `command` is this program, or one that starts it.
fn inside_command(mut command: Command, root: &Path, words: &str) -> Command {
    command.args(["--exact", "pty_tests::inside", "--ignored", "--nocapture"]);
    command.env("ROOT", root).env("WORDS", words);
    command
}

fn this_program() -> Command {
    Command::new(env::current_exe().unwrap())
}

pub struct Session {
    ours: File,
    theirs: File,
    before: Termios,
    child: Child,
    terminal: Terminal,
    /// To the question for the background and the type.
    answer: &'static str,
}

impl Session {
    pub fn new(mut command: Command, columns: u16, rows: u16) -> Self {
        let ours = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC).unwrap();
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
            child: start(&mut command).unwrap(),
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
                below: Vec::new(),
                below_at: (0, 0),
                pictures: Vec::new(),
                questions: 0,
                shaded: String::new(),
                shade: None,
            },
            answer: NO_BACKGROUND,
        }
    }

    pub fn purgd(demo: &Demo, words: &str, columns: u16, rows: u16) -> Self {
        let root = demo.fixture.root();
        Self::new(inside_command(this_program(), &root, words), columns, rows)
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
        let questions = self.terminal.questions;
        self.terminal.read(&bytes[..length]);
        if self.terminal.questions > questions {
            self.press(self.answer);
        }
        true
    }

    #[track_caller]
    pub fn wait_for(&mut self, text: &str) {
        self.wait_until(text, |terminal| terminal.text().contains(text));
    }

    /// Ends with a whole picture.
    #[track_caller]
    fn wait_until(&mut self, what: &str, is_there: impl Fn(&Terminal) -> bool) {
        let start = Instant::now();
        while !(self.terminal.is_whole && is_there(&self.terminal)) {
            self.read(Duration::from_millis(100));
            let is_late = start.elapsed() > MOST_WAIT;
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
            assert!(self.read(MOST_WAIT));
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
    pub fn waiting(&mut self, gate: &Gate) -> Option<File> {
        let start = Instant::now();
        loop {
            // Not for the programs that other tests start now: purgd reads until all have closed it.
            let flags = OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
            match open(&gate.path, flags, Mode::empty()) {
                Ok(file) => return Some(file.into()),
                Err(error) => assert_eq!(error, Errno::NXIO),
            }
            if self.child.try_wait().unwrap().is_some() {
                return None;
            }
            self.read(Duration::from_millis(5));
            let is_late = start.elapsed() > MOST_WAIT;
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

    pub fn press(&mut self, keys: &str) {
        self.ours.write_all(keys.as_bytes()).unwrap();
    }

    pub fn send(&self, signal: Signal) {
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

    /// By Ctrl+Z.
    #[track_caller]
    fn wait_until_stopped(&self) {
        let state = format!("/proc/{}/stat", self.child.id());
        let start = Instant::now();
        while !fs::read_to_string(&state).unwrap().contains(") T ") {
            thread::sleep(Duration::from_millis(10));
            assert!(start.elapsed() < MOST_WAIT, "still running");
        }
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
            if start.elapsed() > MOST_WAIT {
                self.child.kill().unwrap();
                panic!("still running:\n{}", self.terminal.text());
            }
        };
        self.is_as_before();
        status
    }

    /// The lines after the command.
    #[track_caller]
    pub fn end(mut self) -> (ExitStatus, Vec<String>) {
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
    let demo = Demo::with_rules(&rules_for_filled(""));
    demo.fill(|_| 1);
    demo
}

/// How far the moves of `long_demo` are.
fn progress(done: usize) -> String {
    format!("  {done} of 24")
}

/// purgd reads the rules again right before each move. From a pipe it only gets them when the test
/// wants, so the test decides when the next one moves, however fast the computer is.
pub struct Gate {
    path: PathBuf,
    rules: String,
}

impl Gate {
    fn new(demo: &Demo, rules: String) -> Self {
        let path = demo.path(".config/purgd/rules.toml");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        Self::at(path, rules)
    }

    pub fn at(path: PathBuf, rules: String) -> Self {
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
    demo.fill(|_| 1);
    demo
}

#[test]
fn every_question_goes_away_and_leaves_the_terminal_as_it_was() {
    // What shows that it is ready, the keys that leave it, and what stays then.
    let questions = [
        ("scan", "q leaves", &["q", ESCAPE][..], "purgd clean"),
        ("clean", "to the Trash?", &["q"], "Nothing was moved."),
        ("trash", "q leave", &[ESCAPE, "q"], ""),
        (
            "trash delete",
            "Keep them",
            &[ESCAPE, "q", "n"],
            "Nothing was deleted.",
        ),
    ];
    let check = |demo: &Demo, (words, ready, keys, no): (&str, &str, &[&str], &str), size| {
        let (columns, rows) = size;
        let what = format!("{words} at {columns}");
        let start = || {
            let mut session = Session::purgd(demo, words, columns, rows);
            session.wait_for(ready);
            let modes = tcgetattr(&session.theirs).unwrap().local_modes;
            assert!(!modes.contains(LocalModes::ECHO) && !session.terminal.has_cursor);
            session
        };
        let is_scan = words == "scan";
        for (key, code) in keys.iter().map(|key| (*key, 0)).chain([(CTRL_C, 130)]) {
            let mut session = start();
            session.press(key);
            let (status, left) = session.end();
            assert_eq!(status.code(), Some(code), "{what}, {key:?}");
            if is_scan {
                assert!(left[0].starts_with("✓  Scanned "), "{what}: {left:#?}");
                let is_hint = left.last().unwrap().ends_with(no);
                assert_eq!(
                    (is_hint, left.len() == 1),
                    (code == 0, code != 0),
                    "{left:#?}"
                );
                assert!(!left.concat().contains(ready), "{what}: {left:#?}");
                continue;
            }
            assert_eq!(left.join("\n"), no, "{what}, {key:?}");
        }
        for signal in [Signal::TERM, Signal::HUP, Signal::INT, Signal::QUIT] {
            let session = start();
            session.send(signal);
            let (status, left) = session.end();
            assert_eq!(status.signal(), Some(signal.as_raw()), "{what}");
            let left = left.join("\n");
            assert!(left.is_empty(), "{what}, {signal:?}: {left}");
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
        assert!(session.read(MOST_WAIT));
        drop(rules);
        if code == 0 {
            session.wait_for("to the Trash?");
            session.press("q");
        }
        let (status, left) = session.end();
        assert_eq!(status.code(), Some(code), "{left:#?}");
        // The terminal itself writes "^C".
        assert!(left.last().unwrap().ends_with("Nothing was moved."));
        assert!(demo.path(".npm/_cacache/a").exists());
    }
}

/// The picture of the question is there at once, and nothing in it moves when the buttons come.
#[test]
fn a_question_is_shown_while_it_is_checked() {
    let demo = long_demo();
    demo.plain("scan");
    for (columns, rows) in [(100, 40), (80, 24), (50, 20)] {
        let start = || {
            let mut session = Session::purgd(&demo, "slowly: clean", columns, rows);
            session.wait_for("Checking them");
            session
        };
        let mut session = start();
        let before = session.terminal.text();
        assert!(!before.contains("to the Trash?"), "{before}");
        // Nobody saw a button yet.
        session.press("\r");
        session.wait_for("to the Trash?");
        let after = session.terminal.text();
        let lines = |text: &str| text.lines().map(str::to_owned).collect::<Vec<_>>();
        let (before, after) = (lines(&before), lines(&after));
        let at = after
            .iter()
            .position(|line| line.starts_with("?  Move"))
            .unwrap();
        assert_eq!(before[..at], after[..at]);
        assert!(before[at].ends_with("Checking them"), "{before:#?}");
        session.press("q");
        assert_eq!(session.end().1, ["Nothing was moved."]);

        // Esc only ends the check.
        let mut session = start();
        session.press(ESCAPE);
        session.wait_for("c cleans");
        session.press("c");
        session.wait_for("to the Trash?");
        session.press(CTRL_C);
        assert_eq!(session.end().0.code(), Some(130));

        let mut session = start();
        session.press(CTRL_C);
        let (status, left) = session.end();
        assert_eq!(
            (status.code(), &*left.join("\n")),
            (Some(130), "Nothing was moved.")
        );
    }
    assert!(demo.path(".npm/_cacache/a").exists());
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
    for (words, ready) in [
        ("scan", "q leaves"),
        ("clean", "to the Trash?"),
        ("trash delete", "Keep them"),
    ] {
        let mut session = Session::purgd(&demo, words, 80, 24);
        session.wait_for(ready);
        never_empty(&session.terminal);
        session.press("q");
        session.end();
    }
    let mut session = Session::purgd(&demo, "trash", 80, 24);
    session.wait_for("q leave");
    session.press(" ");
    session.wait_for("deletes 1 item");
    session.press("d");
    session.wait_for("Keep it");
    session.press("\r");
    session.wait_for("deletes 1 item");
    never_empty(&session.terminal);
    // A key that changes nothing draws nothing.
    let mut drawn_by = |keys: &str, is_ticked: bool| {
        let before = session.terminal.pictures.len();
        session.press(keys);
        session.wait_until(keys, |terminal| {
            terminal.text().contains("deletes 1 item") == is_ticked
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
            assert!(lines.len() == 3 && lines[0] == kept, "{text}");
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
    // The picture is there a moment before the keys are given back.
    let is_between = (0..1000).any(|_| {
        thread::sleep(Duration::from_millis(5));
        let modes = tcgetattr(&session.theirs).unwrap().local_modes;
        modes.contains(LocalModes::ISIG) && !modes.contains(LocalModes::ECHO)
    });
    assert!(is_between);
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

/// With two equal files, large enough to be compared. Comparing opens them, so another purgd would
/// see them as in use.
fn copy_demo() -> Demo {
    let demo = Demo::new();
    demo.add("Documents/v.mp4", 2_000_000);
    demo.add("Downloads/v.mp4", 2_000_000);
    demo
}

/// The list is where it was after a question, a card and a tick.
#[test]
fn a_list_stays_where_it_is_while_its_keys_change() {
    let check = |words: &str, columns: u16, rows: u16| {
        let demo = long_demo();
        let mut session = Session::purgd(&demo, words, columns, rows);
        let is_clean = words == "clean";
        session.wait_for(if is_clean {
            "to the Trash?"
        } else {
            "Space ticks,"
        });
        let list = |terminal: &Terminal| {
            let lines = shown(terminal).into_iter().enumerate();
            let rows = lines.filter(|(_, line)| is_row(line));
            let place =
                |(i, line): (usize, String)| (i, line.chars().skip(6).take(18).collect::<String>());
            rows.map(place).collect::<Vec<_>>()
        };
        let (list_keys, question) = ("Space ticks,", "Enter confirms");
        if is_clean {
            session.press(ESCAPE);
            session.wait_for(list_keys);
        }
        // To one that a tick doesn't open.
        session.press("\x1b[B");
        session.wait_for("~/.cache/thumbnails");
        let first = list(&session.terminal);
        assert!(first.len() > 2, "{first:?}");
        for (key, ready) in [
            ("c", question),
            (ESCAPE, list_keys),
            ("\r", "Esc goes back, q"),
            (ESCAPE, list_keys),
            (" ", list_keys),
            (" ", list_keys),
            ("c", question),
        ] {
            session.press(key);
            session.wait_for(ready);
            session.read_all();
            if ready == list_keys {
                let now = list(&session.terminal);
                assert_eq!(now, first, "{words} at {columns}x{rows}, {key:?}");
            }
        }
        session.press("q");
        session.end();
    };
    thread::scope(|scope| {
        for words in ["scan", "clean"] {
            for (columns, rows) in [(100, 40), (80, 24), (45, 24), (45, 16), (100, 14)] {
                scope.spawn(move || check(words, columns, rows));
            }
        }
    });
}

/// The arrows say where there is more, at the end of the first and of the last row.
#[test]
fn a_list_that_scrolls_ends_with_its_hint_in_every_window() {
    for (columns, rows) in [(80, 24), (45, 16)] {
        let demo = long_demo();
        let mut session = Session::purgd(&demo, "scan", columns, rows);
        session.wait_for("c cleans");
        let arrow = |session: &Session| {
            let lines = shown(&session.terminal);
            let last = lines.iter().rfind(|line| !line.trim().is_empty());
            let text = lines.join("\n");
            assert!(last.unwrap().starts_with("┃ c cleans "), "{text}");
            assert!(lines.len() <= rows.into(), "{text}");
            let place = |sign: char| {
                let line = |line: &String| line.trim_end().ends_with(sign);
                let i = lines.iter().position(line)?;
                Some((i, lines[i].trim_end().chars().count()))
            };
            (place('↑'), place('↓'))
        };
        let (none, last) = arrow(&session);
        assert_eq!((none, last.is_some()), (None, true));
        let mut first = None;
        let mut seen = vec!["↓"];
        while *seen.last().unwrap() != "↑" {
            assert!(seen.len() < 60, "{seen:?}");
            session.press("\x1b[B");
            session.wait_for_pictures(1);
            let (up, down) = arrow(&session);
            first = first.or(up);
            assert!(
                down.is_none() || down == last,
                "{}",
                session.terminal.text()
            );
            assert!(up.is_none() || up == first, "{}", session.terminal.text());
            seen.push(match (up, down) {
                (Some(_), Some(_)) => "↑ ↓",
                (Some(_), None) => "↑",
                _ => "↓",
            });
        }
        seen.dedup();
        assert_eq!(seen, ["↓", "↑ ↓", "↑"]);
        session.press("q");
        session.end();
    }
}

#[test]
fn a_duplicate_that_was_named_says_where_the_other_one_is() {
    let demo = copy_demo();
    for columns in [60, 100] {
        let mut session = Session::purgd(&demo, "clean ~/Downloads/v.mp4", columns, 40);
        session.wait_for("Looks the same as ~/Documents/v.mp4");
        session.wait_for("2 MB   v.mp4");
        session.press("q");
        session.end();
    }
}

#[test]
fn a_copy_is_compared_when_it_is_opened() {
    let demo = copy_demo();
    let mut session = Session::purgd(&demo, "clean ~/Downloads/v.mp4", 100, 40);
    session.wait_for("Looks the same as");
    session.press("\r");
    session.wait_for("The same file as ~/Documents/v.mp4.");
    never_empty(&session.terminal);
    session.press(" ");
    session.wait_for("c cleans 1 item, 2 MB");
    session.press("q");
    assert_eq!(session.end().1, ["Nothing was moved."]);
}

#[test]
fn without_keys_nothing_waits() {
    let demo = full_demo();
    let first = |words: &str| {
        let (_, left) = Session::purgd(&demo, words, 80, 24).end();
        left[0].clone()
    };
    let quiet = first("scan -q");
    assert!(quiet.trim_start().starts_with("Safe "), "{quiet}");
    assert_eq!(first("scan --json"), "{");
    assert!(first("explain nothing-like-it").starts_with("✕  "));
    let whole = first("without keys: scan");
    assert!(whole.starts_with("✓  Scanned "), "{whole}");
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
        let rows = rows.iter().enumerate();
        for (i, row) in rows.filter(|(_, row)| row.contains("Item ")) {
            let name = |line: &str| line.chars().skip(6).take(18).collect::<String>();
            assert_eq!(name(lines[i]), name(row), "{picture}");
        }
    }
}

/// Folders that can take the place of others. They have to be there before the scan: a new one can
/// get the number of something that a program had open during it.
fn replacements(demo: &Demo, names: &[&str]) {
    for name in names {
        fs::create_dir(demo.path(&format!("new-{name}"))).unwrap();
    }
}

/// Then it is no longer what was scanned.
fn replace(demo: &Demo, name: &str) {
    fs::rename(demo.path(name), demo.path(&format!("old-{name}"))).unwrap();
    fs::rename(demo.path(&format!("new-{name}")), demo.path(name)).unwrap();
}

#[test]
fn after_a_yes_the_rows_stay_and_say_what_happened() {
    let demo = long_demo();
    replacements(&demo, &["f15"]);
    let mut session = Session::purgd(&demo, "clean", 100, 50);
    session.wait_for("to the Trash?");
    // npm stays.
    session.press(ESCAPE);
    session.wait_for("Enter explains");
    session.press("\x1b[C\x1b[B c");
    session.wait_for("Move 23 items");
    replace(&demo, "f15");
    let before = shown(&session.terminal);
    let first = session.terminal.pictures.len();
    session.press("\r");
    let why = "1 item stayed. Item 15: It's something else now.";
    session.wait_for(why);
    session.wait_for("Enter explains");
    let list = session.terminal.text();
    let is_again = |text: &String| text.contains("✓  Moved 22 items, ");
    let pictures = &mut session.terminal.pictures;
    let last = pictures[first..].iter().position(is_again);
    pictures.truncate(last.map_or(pictures.len(), |last| first + last));
    rows_stay_from(first, &before, &session.terminal);
    // Only what is left, and nothing is ticked. The user is where they were.
    assert!(list.contains(" › [ ]    3 MB   npm cache"), "{list}");
    let stays = |line: &str| line.contains("[ ]") && line.contains("Item 15 ");
    assert!(list.lines().any(stays), "{list}");
    assert!(!list.contains("Item 14") && !list.contains("[✓]"), "{list}");
    session.press("\x1b[B\r");
    session.wait_for("Why it stayed  It's something else now.");
    session.press("q");
    let (status, left) = session.end();
    assert_eq!(status.code(), Some(1));
    let text = left.join(" ");
    assert!(
        text.starts_with("✓  Moved 22 items, ") && text.contains(why),
        "{text}"
    );
    assert!(!text.contains("Enter"), "{text}");
}

#[test]
fn a_long_clean_keeps_the_largest_in_view_and_counts_all() {
    let check = |words: &str| {
        let demo = long_demo();
        let is_asked = words == "clean";
        let new_gate = || Gate::new(&demo, rules_for_filled(""));
        // Without a question, purgd has to wait from the start, where it reads the rules too.
        let mut gate = (!is_asked).then(new_gate);
        let changed = ["f10", "f13", "f16", "f19", "f22", "f25", "f28"];
        replacements(&demo, &changed);
        let mut session = Session::purgd(&demo, words, 100, 24);
        if is_asked {
            session.wait_for("to the Trash?");
            changed.iter().for_each(|name| replace(&demo, name));
            gate = Some(new_gate());
            session.press("\r");
        } else {
            session.let_go(gate.as_ref().unwrap());
        }
        let gate = gate.unwrap();
        for done in 0..24 {
            session.wait_for(&progress(done));
            if is_asked && done == 0 {
                // Answers nothing later.
                session.press(" c\r");
            }
            let picture = shown(&session.terminal);
            let text = picture.join("\n");
            let rows: Vec<_> = picture.iter().filter(|line| is_row(line)).collect();
            assert!(rows[0].contains("npm cache"), "{text}");
            let last = rows[rows.len() - 1];
            assert!(rows.len() < 24 && last.ends_with('↓'), "{text}");
            session.let_go(&gate);
        }
        if is_asked {
            // What changed couldn't move.
            session.wait_for("✓  Moved 17 items, ");
            session.wait_for("Enter explains");
            let text = session.terminal.text();
            assert!(text.contains(" 7 items stayed. Item 10: "), "{text}");
            assert!(
                text.contains(" And 6 more. Enter on them says why."),
                "{text}"
            );
            assert!(!text.contains("[✓]") && !text.contains("Trash?"), "{text}");
            session.press("q");
            assert_eq!(session.finish().code(), Some(1));
            return;
        }
        assert!(session.finish().success());
        let after = shown(&session.terminal);
        let text = after.join("\n");
        // The first line is the command.
        assert!(after.len() <= 23, "{text}");
        let last = after.last().unwrap();
        assert!(last.starts_with("✓  Moved "), "{text}");
        let done = after
            .iter()
            .filter(|line| line.starts_with("    ✓ "))
            .count();
        let hidden = format!("and {} more", 24 - done);
        assert!(done == 24 || text.contains(&hidden), "{text}");
    };
    thread::scope(|scope| {
        for words in ["clean", "clean --yes"] {
            scope.spawn(move || check(words));
        }
    });
}

#[test]
fn ctrl_c_before_the_first_one_moved_changes_nothing() {
    let demo = copy_demo();
    let mut session = Session::purgd(&demo, "clean ~/Downloads/v.mp4", 100, 40);
    session.wait_for("Looks the same as");
    session.press(" c");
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
    let end = [
        "Nothing was moved.",
        "!  Stopped. 1 item stays where it was.",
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
        let gate = Gate::new(&demo, rules_for_filled(""));
        session.press("\r");
        session.wait_for(&progress(0));
        session.let_go(&gate);
        session.wait_for(&progress(1));
        let first = session.terminal.pictures.len();
        session.resize(columns, rows);
        let split = |lines: Vec<String>| {
            let is_first = |i: &usize| lines[*i].is_empty() && is_row(&lines[*i + 1]);
            let start = (0..lines.len() - 1).rfind(is_first).unwrap();
            (start, lines[start..].to_vec())
        };
        let fits = |lines: &[String]| {
            let mut widths = lines.iter().map(|line| line.chars().count());
            lines.len() < rows.into() && widths.all(|width| width <= columns.into())
        };
        let is_new = |text: &str| fits(&split(shown_in(text)).1);
        session.wait_until("a picture that fits", |terminal| is_new(&terminal.text()));
        assert!(session.terminal.text().contains(&progress(1)));
        session.let_all_go(&gate);
        session.wait_for("✓  Moved 24 items, ");
        session.press(ESCAPE);
        assert!(session.finish().success());
        // What was above the smaller window before that is out of reach, for every program.
        let pictures = &session.terminal.pictures[first..];
        let old = pictures.iter().take_while(|text| !is_new(text)).last();
        let before = shown_in(old.unwrap()).len();
        let out_of_reach = before - (usize::from(rows) - 1);

        let left = shown(&session.terminal);
        let text = left.join("\n");
        let above = left.len() - 1;
        assert!(above <= out_of_reach + 1, "{above} of {before}: {text}");
        assert!(left[above].starts_with("✓  Moved 24 items, "), "{text}");
    };
    thread::scope(|scope| {
        for (columns, rows) in [(60, 26), (45, 24), (80, 12)] {
            scope.spawn(move || check(columns, rows));
        }
    });
}

#[test]
fn ctrl_c_halfway_shows_what_moved_and_what_did_not() {
    let demo = long_demo();
    let mut session = Session::purgd(&demo, "clean", 100, 50);
    session.wait_for("to the Trash?");
    let gate = Gate::new(&demo, rules_for_filled(""));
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
        text.contains("!  Stopped. ") && text.contains(" items stay where they were."),
        "{text}"
    );
    let mut moved = 0;
    for i in 10..30 {
        let row = after
            .iter()
            .find(|line| line.contains(&format!("Item {i}")));
        // Only what moved has a row.
        assert!(row.is_none_or(|row| row.starts_with("    ✓ ")), "{text}");
        assert_eq!(
            demo.path(&format!("f{i}")).exists(),
            row.is_none(),
            "{text}"
        );
        moved += usize::from(row.is_some());
    }
    // None after the last one that was let go. The one that was being checked then can stay.
    assert!(
        [4, 5].contains(&(done - moved)),
        "{moved} of {done}: {text}"
    );
}

/// Whether it is one of a list, with a size.
fn is_row(line: &str) -> bool {
    line.contains(" MB  ") || line.contains(" kB  ")
}

/// How many items are in the Trash.
fn moved(demo: &Demo) -> usize {
    let files = fs::read_dir(demo.path(".local/share/Trash/files"));
    files.map_or(0, |files| files.count())
}

/// Ctrl+C while the third item is checked. Nobody reads keys, so it is a signal.
fn stop_at_third(demo: &Demo, words: &str) -> (ExitStatus, Vec<String>) {
    let gate = Gate::new(demo, rules_for_filled(""));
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
        assert!((2..24).contains(&moved), "{words}: {text}");
        assert!(
            text.contains(&format!(", {moved} items to the Trash")),
            "{text}"
        );
        assert!(
            text.ends_with(&format!(
                "!  Stopped. {} items stay where they were.",
                24 - moved
            )),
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
    assert!(moved.len() >= 2 && moved.len() + left.len() == 24, "{json}");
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
    let gate = Gate::new(&demo, rules_for_filled(""));
    let mut session = Session::purgd(&demo, "without colours: clean --yes", 100, 50);
    let rules = session.waiting(&gate).unwrap();
    session.give(rules, &gate);
    let _never_answered = session.waiting(&gate).unwrap();
    // The first one can still be on its way when the second comes, and then they count as one.
    let start = Instant::now();
    while session.child.try_wait().unwrap().is_none() {
        session.send(Signal::INT);
        session.read(Duration::from_millis(10));
        assert!(start.elapsed() < MOST_WAIT, "still running");
    }
    assert_eq!(session.finish().signal(), Some(Signal::INT.as_raw()));
}

#[test]
fn low_windows_and_quiet_only_get_the_short_result() {
    for (words, columns, rows) in [("clean --yes", 100, 15), ("clean --yes -q", 100, 40)] {
        let (status, left) = Session::purgd(&Demo::new(), words, columns, rows).end();
        assert!(
            status.success() && left[0].starts_with("✓  Moved "),
            "{left:#?}"
        );
    }
    // The question already said what isn't included.
    let demo = Demo::new();
    let mut session = Session::purgd(&demo, "clean", 100, 15);
    session.wait_for("to the Trash?");
    session.press("\r");
    session.wait_for("✓  Moved ");
    session.wait_for("Enter explains");
    session.press("q");
    let (_, left) = session.end();
    assert!(
        left.len() == 1 && left[0].starts_with("✓  Moved "),
        "{left:#?}"
    );
    // Without colours there is no progress, but the list stays.
    let words = "without colours: clean --yes";
    let (_, left) = Session::purgd(&Demo::new(), words, 100, 45).end();
    let moved = left.iter().filter(|line| line.contains(" ✓  ")).count();
    assert!(left[0].ends_with("npm cache") && moved == 4, "{left:#?}");
}

/// What goes to stderr doesn't know about the picture.
#[test]
fn warnings_and_errors_take_the_place_of_a_picture() {
    let now = SystemTime::now();
    let fixture = Fixture::new().file("me/.npm/_cacache/a", 3_000_000, now);
    let demo = Demo::of(fixture);
    // Nothing can be saved or moved.
    fs::write(demo.path(".local"), "").unwrap();
    let mut session = Session::purgd(&demo, "scan", 100, 30);
    session.wait_for("q leaves");
    session.press("q");
    let (_, left) = session.end();
    assert!(
        left[0].starts_with("!  This scan wasn't saved."),
        "{left:#?}"
    );
    let is_result = |line: &String| line.starts_with("✓  Scanned ");
    assert!(left.iter().any(is_result), "{left:#?}");

    let mut session = Session::purgd(&demo, "without colours: clean", 100, 30);
    session.wait_for("to the Trash?");
    session.press("\r");
    let (_, left) = session.end();
    let is_error = |line: &String| line.starts_with("Can't create ");
    assert!(left.iter().any(is_error), "{left:#?}");

    let mut session = Session::purgd(&demo, "failure", 100, 30);
    session.wait_for("Yes");
    session.press("\r");
    assert_eq!(session.end().1, ["It failed."]);
}

#[test]
fn deleting_in_the_list_asks_and_a_no_keeps_the_ticks() {
    let demo = Demo::with_rules(&rules_for_filled(""));
    demo.fill(|_| 1);
    assert!(demo.plain("clean --yes f10 f11").is_done);
    let mut session = Session::purgd(&demo, "trash", 80, 24);
    session.wait_for("q leave");
    let start = shown(&session.terminal);
    let is_first_10 = start
        .iter()
        .any(|line| line.contains('›') && line.contains("Item 10"));
    session.press(" ");
    session.wait_for("deletes 1 item");
    session.press("d");
    session.wait_for("Keep it");
    // The question is about one item, and the list isn't there too.
    let text = session.terminal.text();
    assert!(
        text.contains("?  Delete 1 item, ") && !text.contains("q leave"),
        "{text}"
    );
    assert_eq!(
        (text.contains("~/f10"), text.contains("~/f11")),
        (is_first_10, !is_first_10)
    );
    // The first choice is to keep it.
    session.press("\r");
    session.wait_for("deletes 1 item");
    assert_eq!(moved(&demo), 2);
    session.press("d");
    session.wait_for("Keep it");
    session.press("\x1b[D\r");
    session.wait_for("✓  Deleted Item 1");
    session.wait_for("q leave");
    assert_eq!(moved(&demo), 1);
    session.press(ESCAPE);
    let (status, left) = session.end();
    assert!(status.success(), "{left:#?}");
    let [only] = &left[..] else {
        panic!("{left:#?}");
    };
    assert!(only.starts_with("✓  Deleted 1 item for good, "), "{only}");
}

#[test]
fn the_trash_stays_open_until_it_is_empty() {
    let demo = Demo::with_rules(&rules_for_filled(""));
    demo.fill(|i| i * 100_000);
    assert!(demo.plain("clean --yes f10 f11 f12 f13").is_done);
    let mut session = Session::purgd(&demo, "trash", 100, 40);
    session.wait_for("q leave");
    let titles = |session: &Session| {
        let shown = shown(&session.terminal);
        shown.iter().position(|line| line.contains("Size")).unwrap()
    };
    let is_on = |session: &Session, name: &str| {
        let shown = shown(&session.terminal);
        shown
            .iter()
            .any(|line| line.contains('›') && line.contains(name))
    };
    let first = titles(&session);
    session.press("s");
    session.wait_for("Size ↓");
    // The largest is f13, and the user is on f12 then.
    session.press("\x1b[B r");
    session.wait_for("✓  Restored Item 12, ");
    session.wait_for("Size ↓");
    // The line is where an empty one was, so nothing moves, and the row below takes its place.
    assert_eq!(titles(&session), first);
    assert!(is_on(&session, "Item 11") && !session.terminal.text().contains("[✓]"));
    session.press("\x1b[B");
    session.wait_until("no line", |terminal| !terminal.text().contains("Restored"));
    assert!(is_on(&session, "Item 10"));

    // What is typed during the moves answers nothing later.
    let log = Connection::open(demo.path(".local/share/purgd/purgd.db")).unwrap();
    log.execute_batch("BEGIN IMMEDIATE").unwrap();
    session.press(" r");
    session.wait_for("Restoring");
    session.press(" d\x1b[D\r");
    log.execute_batch("ROLLBACK").unwrap();
    session.wait_for("✓  Restored Item 10, ");
    session.wait_for("q leave");
    assert!(is_on(&session, "Item 11") && !session.terminal.text().contains("[✓]"));
    assert_eq!(moved(&demo), 2);

    session.press(" \x1b[A d");
    session.wait_for("Keep them");
    session.press("\x1b[D\r");
    let (status, left) = session.end();
    assert!(status.success(), "{left:#?}");
    let [all, end] = &left[..] else {
        panic!("{left:#?}");
    };
    let is_all = all.starts_with("✓  Restored 2 items, ") && all.contains(". Deleted 2 items for");
    assert!(is_all, "{all}");
    assert_eq!(end, "The Trash is empty.");
}

#[test]
fn restoring_from_the_list_says_what_came_back_and_what_did_not() {
    let demo = Demo::with_rules(&rules_for_filled(""));
    demo.fill(|_| 1);
    assert!(demo.plain("clean --yes f10 f11 f12").is_done);
    // A file already exists there, so this one can't come back.
    fs::create_dir(demo.path("f11")).unwrap();
    fs::write(demo.path("f11/new"), "").unwrap();
    let mut session = Session::purgd(&demo, "trash", 100, 40);
    session.wait_for("q leave");
    let start = shown(&session.terminal);
    let rows: Vec<_> = start
        .iter()
        .filter(|line| line.contains("] ") && line.contains("Item 1"))
        .collect();
    let place = |name: &str| rows.iter().position(|row| row.contains(name)).unwrap();
    // Only those two.
    let mut keys = [place("Item 10"), place("Item 11")];
    keys.sort();
    let down = |many: usize| "\x1b[B".repeat(many);
    session.press(&(down(keys[0]) + " " + &down(keys[1] - keys[0]) + " "));
    session.wait_for("deletes 2 items");
    session.press("r");
    session.wait_for("✓  Restored Item 10, ");
    session.wait_for("q leave");
    let text = session.terminal.text();
    let why = "1 item stayed. Item 11: A file already exists there";
    assert!(text.contains(why) && !text.contains("[✓]"), "{text}");
    // Its card says so too, also later.
    let at = |text: &str| {
        let mut rows = text.lines().filter(|line| line.contains("] "));
        rows.position(|row| row.contains("Item 11")).unwrap()
    };
    session.press(&("\x1b[A".repeat(3) + &down(at(&text)) + "\r"));
    session.wait_for("Why it stayed  A file already exists there");
    session.press("q");
    let (status, left) = session.end();
    assert_eq!(status.code(), Some(1), "{left:#?}");
    let text = left.join(" ");
    assert!(text.starts_with("✓  Restored 1 item, "), "{text}");
    assert!(text.contains(why) && !text.contains("Enter"), "{text}");
    assert!(demo.path("f10").exists() && !demo.path("f12").exists());
}

/// Nothing moves before the log knows, so holding the log holds the first item.
#[test]
fn ctrl_c_while_restoring_says_what_came_back() {
    let demo = Demo::with_rules(&rules_for_filled(""));
    demo.fill(|_| 1);
    assert!(demo.plain("clean --yes f10 f11 f12").is_done);
    let mut session = Session::purgd(&demo, "trash", 100, 40);
    session.wait_for("q leave");
    session.press(" \x1b[B \x1b[B ");
    session.wait_for("deletes 3 items");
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
    let (result, stopped) = match back.count() {
        0 => ("Nothing was restored.", "0 items done, 3 items"),
        1 => (", 1 item", "1 item done, 2 items"),
        more => panic!("{more} came back: {left:#?}"),
    };
    let [.., line, last] = &left[..] else {
        panic!("{left:#?}");
    };
    assert_eq!(*last, format!("!  Stopped. {stopped} left in the Trash."));
    assert!(line.ends_with(result), "{left:#?}");
}

#[test]
fn a_long_delete_list_shows_all_before_the_yes() {
    let demo = full_demo();
    let mut session = Session::purgd(&demo, "trash delete", 80, 24);
    session.wait_for("Keep them");
    let mut seen = session.terminal.text();
    let has_all = |seen: &str| (10..30).all(|i| seen.contains(&format!("~/f{i}\n")));
    while !has_all(&seen) {
        session.press("\x1b[B");
        session.wait_for_pictures(1);
        let text = session.terminal.text();
        let has_all = ["24 items", "This can't be undone.", "[ Keep them ]"];
        assert!(has_all.iter().all(|part| text.contains(part)), "{text}");
        assert!(text.contains("↑\n") || text.contains("↓\n"), "{text}");
        seen += &text;
    }
    session.press("\x1b[D\r");
    let (status, left) = session.end();
    assert!(status.success());
    let last = left.last().unwrap();
    assert!(last.starts_with("✓  Deleted ") && last.ends_with(", 24 items"));
    let text = left.join("\n");
    let done = left.iter().filter(|line| line.starts_with("    ✓ "));
    let hidden = format!("and {} more", 24 - done.count());
    assert!(left.len() < 24 && text.contains(&hidden), "{text}");
    assert!(
        !text.contains("Keep them") && !text.contains("undone"),
        "{text}"
    );

    // Without room for the list only the result is left, with the first names.
    let demo = full_demo();
    let mut session = Session::purgd(&demo, "trash delete", 80, 15);
    session.wait_for("Keep them");
    session.press("\x1b[D\r");
    let (_, left) = session.end();
    assert!(left[0].starts_with("✓  Deleted ") && left[0].ends_with(", 24 items"));
    let names = left[1..].concat();
    assert!(
        names.starts_with("   npm cache, pip cache, ") && names.ends_with(" and 14 more"),
        "{left:#?}"
    );
}

/// Safety rule 3.
#[test]
fn what_purgd_does_not_know_is_in_view_in_a_small_window() {
    let demo = Demo::with_rules(&rules_for_filled(""));
    demo.fill(|_| 1_000_000);
    let name = "A folder with a name that is far too long for one line of it";
    demo.add(&format!("Work of last year/{name}/a"), 30_000_000);
    let mut session = Session::purgd(&demo, "clean ~", 60, 15);
    session.wait_for("to the Trash?");
    session.press(ESCAPE);
    session.wait_for("Space ticks");
    session.press("s");
    session.wait_for("Size ↓");
    session.press("\x1b[C");
    session.wait_for("▼ Work");
    session.press("\x1b[B ");
    session.wait_for("c cleans 25 items");
    session.press("c");
    session.wait_for("Move 25 items");
    let text = session.terminal.text();
    let (_, first) = text
        .split_once("purgd doesn't know this one, so make sure you check it:")
        .unwrap();
    let path: String = first.lines().take(4).map(|line| line.trim()).collect();
    let path = path.replace([' ', '!'], "");
    let expected = format!("30MB~/Workoflastyear/{}", name.replace(' ', ""));
    assert!(path.starts_with(&expected), "{path} in {text}");
    session.press("q");
    session.end();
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
        let mut command = inside_command(this_program(), &demo.fixture.root(), "trash");
        // Ctrl+Z is for the whole group, and the tests are in ours.
        command.process_group(0);
        let mut session = Session::new(command, 80, 24);
        session.wait_for("q leave");
        match is_key {
            true => session.press(CTRL_Z),
            false => session.send(Signal::TSTP),
        }
        session.wait_until_stopped();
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
        let mut command = command(way);
        let quiet = command
            .arg("true")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        start(quiet).is_ok_and(|mut program| program.wait().unwrap().success())
    };
    let Some(way) = ways.iter().find(works) else {
        eprintln!("skipped: a new list of processes needs root or bwrap");
        return;
    };
    for signal in [Signal::TERM, Signal::HUP, Signal::INT, Signal::QUIT] {
        let mut command = command(way);
        command.arg(env::current_exe().unwrap());
        let command = inside_command(command, Path::new("/"), "slow");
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

/// The path is what somebody decides by, so it can't only be there with a gap in the middle.
#[test]
fn the_whole_path_is_there_before_deleting_for_good() {
    let long = format!("{}/{}", "long-folder-".repeat(9), "日本語 name ".repeat(9));
    let long = long.trim_end();
    let rules = format!("[[entry]]\npath = '~/{long}'\nverdict = 'safe'\n");
    let demo = Demo::with_rules(&rules);
    demo.add(&format!("{long}/a"), 5_000_000);
    assert!(demo.plain("clean --yes").is_done);
    for columns in [100, 60, 40] {
        let mut session = Session::purgd(&demo, "trash delete", columns, 40);
        session.wait_for("Keep them");
        let lines = shown(&session.terminal);
        let start = lines
            .iter()
            .position(|line| is_row(line) && line.contains("long-folder"));
        let (first, more) = lines[start.unwrap()..].split_first().unwrap();
        let more = more
            .iter()
            .take_while(|line| line.starts_with(&" ".repeat(16)));
        let parts = [first].into_iter().chain(more).map(|line| {
            let part: String = line.chars().skip(16).collect();
            part
        });
        let whole: String = parts.collect();
        assert_eq!(
            whole.replace(' ', ""),
            format!("~/{long}").replace(' ', ""),
            "{lines:#?}"
        );
        session.press(ESCAPE);
        session.end();
    }
    // Only if it says something new.
    assert!(demo.plain("trash restore npm pip yarn thumbnails").is_done);
    assert!(demo.plain("clean pip --yes").is_done);
    let mut session = Session::purgd(&demo, "trash delete pip", 100, 40);
    session.wait_for("Keep it");
    assert_eq!(session.terminal.text().matches(".cache/pip").count(), 1);
    session.press("\x1b[D\r");
    let (status, left) = session.end();
    assert!(status.success() && left.len() == 3, "{left:#?}");
}

/// purgd at the point where the system asks for the password, in the window that it writes to.
fn at_the_password(demo: &Demo) -> Session {
    let mut session = Session::purgd(demo, "remove slack", 100, 30);
    session.wait_for("and keep its data?");
    let terminal = ttyname(&session.theirs, Vec::new()).unwrap();
    let terminal = terminal.into_string().unwrap();
    let ask = format!("echo 'Password:' > {terminal}\nread -r answer < {terminal}\n");
    let ask = ask + "[ \"$answer\" = right ] || exit 126\n";
    fs::write(demo.fixture.root().join("password"), ask).unwrap();
    session.press("\r");
    session.wait_for("Password:");
    session
}

#[test]
fn the_picture_is_whole_after_the_system_asked_for_the_password() {
    // Root is never asked.
    if rustix::process::geteuid().is_root() {
        return;
    }
    for (answer, end) in [
        ("right\n", "✓  Removed Slack, 317 kB"),
        ("wrong\n", "Slack stayed."),
    ] {
        let demo = Demo::with_apps();
        let mut session = at_the_password(&demo);
        let modes = tcgetattr(&session.theirs).unwrap().local_modes;
        assert!(modes.contains(LocalModes::ICANON | LocalModes::ECHO | LocalModes::ISIG));
        let text = session.terminal.text();
        assert!(
            text.contains("purgd never sees your password.\nPassword:"),
            "{text}"
        );
        session.press(answer);
        let (_, left) = session.end();
        let left = left.join("\n");
        assert!(left.contains(end) && !left.contains("Password"), "{left}");
        assert_eq!(
            left.matches("✓   317 kB   Slack").count(),
            usize::from(answer == "right\n")
        );
    }
}

#[test]
fn a_signal_at_the_password_leaves_nothing_behind() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    for signal in [Signal::TERM, Signal::HUP] {
        let demo = Demo::with_apps();
        let root = demo.fixture.root();
        fs::write(root.join("no-window"), "").unwrap();
        let session = at_the_password(&demo);
        let agent = fs::read_to_string(root.join("agent")).unwrap();
        let agent = Path::new("/proc").join(agent.trim());
        assert!(agent.exists());
        session.send(signal);
        let (status, left) = session.end();
        assert_eq!(status.signal(), Some(signal.as_raw()));
        assert!(!left.concat().contains("Password"), "{left:#?}");
        assert!(!agent.exists() && !root.join("removed").exists());
    }
    // Also if purgd itself never read keys.
    let demo = Demo::with_apps();
    let root = demo.fixture.root();
    fs::write(root.join("no-window"), "").unwrap();
    let wait = "while [ -e \"$root/agent\" ]; do sleep 0.1; done";
    fs::write(root.join("password"), wait).unwrap();
    let mut session = Session::purgd(&demo, "remove slack --yes", 100, 30);
    session.wait_for("purgd never sees your password.");
    let start = Instant::now();
    let agent = || fs::read_to_string(root.join("agent")).unwrap_or_default();
    while !agent().ends_with('\n') {
        assert!(start.elapsed() < MOST_WAIT);
        session.read(Duration::from_millis(5));
    }
    session.send(Signal::TERM);
    assert_eq!(session.end().0.signal(), Some(Signal::TERM.as_raw()));
    assert!(!Path::new("/proc").join(agent().trim()).exists());
}

#[test]
fn the_row_of_the_user_has_a_shade_once_the_background_is_known() {
    let demo = Demo::new();
    let list = |answer| {
        let mut session = Session::purgd(&demo, "scan", 100, 40);
        session.answer = answer;
        session.wait_for("q leaves");
        session
    };
    let is_shaded = |terminal: &Terminal| terminal.shaded.contains('›');
    let row = |session: &Session| {
        let text = session.terminal.text();
        let row = text.lines().find(|line| line.starts_with(" › ")).unwrap();
        row.to_owned()
    };
    // In parts, and with the other way to end it.
    for (first, rest) in [
        ("\x1b]11;rgb:0000/0000/0000\x07\x1b[?6c", ""),
        ("\x1b]11;rgb:00", "00/0000/0000\x1b\\\x1b[?64;1;22c"),
    ] {
        let mut session = list("");
        let before = session.terminal.text();
        session.read_all();
        assert!(!is_shaded(&session.terminal), "nothing waits for it");
        session.press(first);
        thread::sleep(Duration::from_millis(60));
        session.press(rest);
        session.wait_until("shade", is_shaded);
        assert_eq!(session.terminal.text(), before, "nothing moves");
        assert_eq!(session.terminal.shaded.trim_end(), row(&session));
        session.press("\x1b[B");
        session.wait_until("next row", |now| is_shaded(now) && now.text() != before);
        assert_eq!(session.terminal.shaded.trim_end(), row(&session));
        assert_eq!(session.terminal.questions, 1);
        session.press("q");
        assert!(session.end().0.success());
    }
    // Without colours nobody asks.
    let mut session = Session::purgd(&demo, "without colours: scan", 100, 40);
    session.wait_for("q leaves");
    session.press("q");
    session.finish();
    assert_eq!(session.terminal.questions, 0);
}

#[test]
fn a_late_answer_of_the_terminal_never_reaches_the_shell() {
    let demo = Demo::new();
    for answer in ["\x1b]11;rgb:0000/0000/0000\x07\x1b[?6c", ""] {
        let mut session = Session::purgd(&demo, "trash", 100, 40);
        session.answer = "";
        session.wait_until("question", |terminal| terminal.questions == 1);
        thread::sleep(Duration::from_millis(300));
        session.press(answer);
        // Without any, purgd still ends.
        assert!(session.finish().success());
        let text = session.terminal.text();
        assert!(text.contains("The Trash is empty.") && !text.contains("rgb"));
        assert_eq!(ioctl_fionread(&session.theirs).unwrap(), 0);
    }
}

#[test]
fn a_late_answer_never_reaches_the_shell_after_a_signal() {
    let demo = Demo::new();
    // While purgd reads keys, and while it is busy.
    for (words, text) in [("slow", "step"), ("gap", "Shown")] {
        let (term, hup) = (Signal::TERM, Signal::HUP);
        for signal in [term, hup, Signal::INT, Signal::QUIT, Signal::TSTP] {
            let mut session = Session::purgd(&demo, words, 80, 24);
            session.answer = "";
            session.wait_for(text);
            session.wait_until("question", |terminal| terminal.questions == 1);
            session.send(signal);
            thread::sleep(Duration::from_millis(300));
            session.press("\x1b]11;rgb:0000/0000/0000\x07\x1b[?6c");
            if signal == Signal::TSTP {
                session.wait_until_stopped();
                session.is_as_before();
            } else {
                assert_eq!(session.finish().signal(), Some(signal.as_raw()));
            }
            let shown = session.terminal.text();
            assert!(!shown.contains("^["), "{words}, {signal:?}: {shown}");
            assert_eq!(ioctl_fionread(&session.theirs).unwrap(), 0);
        }
    }
}
