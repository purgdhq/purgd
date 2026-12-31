//! Ctrl+C is a key here too, so that purgd can finish what it is doing and restore the terminal.

mod background;

use std::io::{IsTerminal, PipeReader, PipeWriter, Read, Write, pipe, stdin, stdout};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;
use std::{fs, iter, mem, process, thread};

use purgd_core::end_agent;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::retry_on_intr;
use rustix::process::{Signal, getpgrp, kill_current_process_group};
use rustix::termios::{
    LocalModes, OptionalActions, SpecialCodeIndex, Termios, tcgetattr, tcgetpgrp, tcsetattr,
};
use signal_hook::consts::{SIGCONT, SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGTSTP, SIGWINCH};
use signal_hook::iterator::{Handle, Signals};
use signal_hook::low_level::emulate_default_handler;

pub use self::background::shade;

/// The terminal, from the first key that is read until normal output comes. Whoever draws holds
/// this, so that a signal can't come between.
pub struct Taken {
    before: Termios,
    /// Between two pictures nobody reads keys, so Ctrl+C has to be a signal.
    is_reading: bool,
    /// Another program asks for a password now.
    is_lent: bool,
    pub drawn: Drawn,
}

/// The terminal while another program can use it, in a screen of its own: whatever that writes, the
/// picture below is whole again afterwards. Ends when this is dropped.
pub struct Lent(());

/// The picture on the screen, which the next one replaces.
#[derive(Default)]
pub struct Drawn {
    pub text: String,
    pub lines: usize,
}

impl Drawn {
    pub fn to_first_line(&self) -> String {
        "\x1b[A".repeat(self.lines) + "\r"
    }

    /// Returns the codes that remove it.
    pub fn remove(&mut self) -> String {
        match mem::take(self) {
            drawn if drawn.lines > 0 => drawn.to_first_line() + "\x1b[J",
            _ => String::new(),
        }
    }
}

static TAKEN: Mutex<Option<Taken>> = Mutex::new(None);

/// Whoever reads a key or an answer holds this until it is whole, as a signal can take the answer
/// while keys are read. Never waits for `TAKEN`.
static READING: Mutex<()> = Mutex::new(());

static WATCH: OnceLock<Option<Watch>> = OnceLock::new();

struct Watch {
    /// Adds signals to those that are watched.
    signals: Handle,
    /// Ends the waiting for a key, as the picture has to be drawn again.
    wake: (PipeReader, PipeWriter),
}

/// What Ctrl+C sets while purgd works without reading keys.
static STOP: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

/// Until this is dropped, Ctrl+C sets `stop`, and only a second one ends purgd.
pub struct Listening;

impl Listening {
    /// `None` if purgd was started with Ctrl+C switched off, as scripts do for what runs in the
    /// background.
    pub fn new(stop: &Arc<AtomicBool>) -> Option<Self> {
        if is_ignored(SIGINT) {
            return None;
        }
        watch(&[SIGINT])?;
        *stop_flag() = Some(stop.clone());
        Some(Self)
    }
}

/// Before another program asks for a password, which must not stay if a signal ends purgd.
pub fn watch_ends() {
    let ends = [SIGTERM, SIGHUP, SIGQUIT].into_iter();
    watch(
        &ends
            .filter(|signal| !is_ignored(*signal))
            .collect::<Vec<_>>(),
    );
}

impl Drop for Listening {
    fn drop(&mut self) {
        *stop_flag() = None;
    }
}

fn stop_flag() -> MutexGuard<'static, Option<Arc<AtomicBool>>> {
    STOP.lock().unwrap_or_else(|error| error.into_inner())
}

fn is_ignored(signal: i32) -> bool {
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mask = status.lines().find_map(|line| line.strip_prefix("SigIgn:"));
    let mask = mask.and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok());
    mask.is_some_and(|mask| mask >> (signal - 1) & 1 == 1)
}

pub fn wake() {
    if let Some(watch) = WATCH.get().and_then(Option::as_ref) {
        let _ = (&watch.wake.1).write(&[0]);
    }
}

fn reading() -> MutexGuard<'static, ()> {
    READING.lock().unwrap_or_else(|error| error.into_inner())
}

pub fn taken() -> MutexGuard<'static, Option<Taken>> {
    TAKEN.lock().unwrap_or_else(|error| error.into_inner())
}

/// How long after its first byte the rest of a key can come.
const MORE: Option<Duration> = Some(Duration::from_millis(30));

/// The same for an answer of the terminal, which is longer and can come in parts.
const MORE_OF_ANSWER: Option<Duration> = Some(Duration::from_millis(200));

const CTRL_C: u8 = 3;
const CTRL_Z: u8 = 26;
const ESCAPE: u8 = 0x1b;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Escape,
    Interrupt,
    Char(char),
}

pub struct Keys(());

impl Keys {
    /// `None` if nobody can press keys here. Takes over a picture that was `drawn` without keys.
    pub fn open(drawn: &mut Drawn) -> Option<Self> {
        let stdin = stdin();
        // In the background, changing the terminal would stop purgd. In some containers
        // nobody knows which group is in front.
        let is_behind = tcgetpgrp(&stdin).is_ok_and(|front| front != getpgrp());
        if !stdin.is_terminal() || is_behind {
            return None;
        }
        let now = tcgetattr(&stdin).ok()?;
        watch(&ALL);
        let mut taken = taken();
        let taken = taken.get_or_insert_with(|| Taken {
            before: now,
            is_reading: true,
            is_lent: false,
            drawn: mem::take(drawn),
        });
        taken.is_reading = true;
        taken.take();
        Some(Self(()))
    }

    /// The answer comes among the keys, and `shade` has it then.
    pub fn ask_background(&self) {
        background::ask();
    }

    /// Forgets what was typed before anybody saw what it would answer. Returns whether Ctrl+C was
    /// in there.
    pub fn forget_typed(&self) -> bool {
        let _reading = reading();
        let next = || byte(Some(Duration::ZERO));
        let mut bytes = iter::from_fn(next).inspect(|byte| {
            if *byte == ESCAPE && background::left().is_some() {
                after_escape();
            }
        });
        bytes.any(|byte| byte == CTRL_C)
    }

    /// Also `None` if the picture has to be drawn again, such as for an answer of the terminal.
    pub fn next(&self, wait: Option<Duration>) -> Option<Key> {
        let watch = WATCH.get().and_then(Option::as_ref);
        let mut wake = watch.map(|watch| &watch.wake.0);
        if !is_ready(wait, &mut wake) {
            return None;
        }
        let _reading = reading();
        let key = match byte(Some(Duration::ZERO))? {
            CTRL_C => Key::Interrupt,
            CTRL_Z => {
                // Like the terminal, also to a script that waits for purgd. `obey` does the rest.
                let _ = kill_current_process_group(Signal::TSTP);
                return None;
            }
            b'\r' | b'\n' => Key::Enter,
            ESCAPE => return after_escape(),
            byte => Key::Char(byte.into()),
        };
        Some(key)
    }
}

/// Before somebody else reads what is typed: the answer isn't for them.
pub fn take_answer() {
    let _reading = reading();
    while let Some(left) = background::left() {
        match byte(Some(left)) {
            None | Some(CTRL_C) => break,
            Some(ESCAPE) => drop(after_escape()),
            Some(_) => {}
        }
    }
}

/// Arrows send two more. The key itself sends nothing after it.
fn after_escape() -> Option<Key> {
    let next = || byte(MORE_OF_ANSWER);
    let first = background::left().map_or(MORE, |_| MORE_OF_ANSWER);
    let key = match byte(first) {
        Some(b'[' | b'O') => match byte(MORE)? {
            b'A' => Key::Up,
            b'B' => Key::Down,
            b'C' => Key::Right,
            b'D' => Key::Left,
            b'?' => {
                if iter::from_fn(next).any(|byte| byte == b'c') {
                    background::end();
                }
                return None;
            }
            _ => return None,
        },
        Some(b']') => {
            let is_more = |byte: &u8| ![ESCAPE, 7].contains(byte);
            let mut is_whole = false;
            let bytes = iter::from_fn(next).take_while(|byte| {
                is_whole = !is_more(byte);
                !is_whole
            });
            let answer: Vec<_> = bytes.collect();
            if is_whole {
                background::set(&answer);
            }
            return None;
        }
        _ => Key::Escape,
    };
    Some(key)
}

fn is_ready(wait: Option<Duration>, wake: &mut Option<&PipeReader>) -> bool {
    let wait = wait.and_then(|wait| Timespec::try_from(wait).ok());
    let stdin = stdin();
    let mut ready = vec![PollFd::new(&stdin, PollFlags::IN)];
    ready.extend(wake.map(|wake| PollFd::new(wake, PollFlags::IN)));
    let count = retry_on_intr(|| poll(&mut ready, wait.as_ref()));
    let is_ready = !ready[0].revents().is_empty();
    if let (false, Ok(1..), Some(wake)) = (is_ready, count, wake) {
        let _ = wake.read(&mut [0; 64]);
    }
    is_ready
}

fn byte(wait: Option<Duration>) -> Option<u8> {
    if !is_ready(wait, &mut None) {
        return None;
    }
    let mut byte = [0];
    // Not through Rust's own buffer, which `poll` doesn't see.
    match rustix::io::read(stdin(), &mut byte) {
        Ok(1) => Some(byte[0]),
        // The terminal is gone.
        _ => Some(CTRL_C),
    }
}

impl Lent {
    /// `None` if nobody can press keys here. The picture stays above what the program writes.
    pub fn new() -> Option<Self> {
        take_answer();
        let mut taken = taken();
        let taken = taken.as_mut()?;
        taken.is_lent = true;
        taken.set_signals(true);
        let picture = taken.drawn.to_first_line() + &taken.drawn.text;
        write(&format!("{LEND}{picture}\x1b[?7h\x1b[?25h"));
        Some(Self(()))
    }

    /// The program must not be stopped any more, so Ctrl+C sends nothing from now on.
    pub fn keep_going(&self) {
        if let Some(taken) = &*taken() {
            taken.set_signals(false);
        }
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        if let Some(taken) = &mut *taken() {
            taken.is_lent = false;
            write(END_LEND);
            taken.take();
        }
    }
}

/// The other screen of the terminal, and back with the cursor where it was.
const LEND: &str = "\x1b[?1049h";
const END_LEND: &str = "\x1b[?1049l";

impl Drop for Keys {
    fn drop(&mut self) {
        if let Some(taken) = &mut *taken() {
            taken.is_reading = false;
            taken.take();
        }
    }
}

impl Taken {
    /// Lines that are too long would make a picture taller than purgd thinks.
    fn take(&self) {
        let mut single = self.before.clone();
        single.local_modes -= LocalModes::ICANON | LocalModes::ECHO;
        if self.is_reading {
            single.local_modes -= LocalModes::ISIG;
        }
        let _ = tcsetattr(stdin(), OptionalActions::Now, &single);
        write("\x1b[?25l\x1b[?7l");
    }

    /// For another program: as before, but without Ctrl+Z, which would leave it the terminal.
    fn set_signals(&self, can_interrupt: bool) {
        let mut modes = self.before.clone();
        modes.special_codes[SpecialCodeIndex::VSUSP] = 0;
        if !can_interrupt {
            modes.local_modes -= LocalModes::ISIG;
        }
        let _ = tcsetattr(stdin(), OptionalActions::Now, &modes);
    }

    /// Returns the codes that remove the picture and bring the cursor back.
    pub fn give_back(&mut self) -> String {
        let _ = tcsetattr(stdin(), OptionalActions::Now, &self.before);
        let back = if mem::take(&mut self.is_lent) {
            END_LEND
        } else {
            ""
        };
        back.to_owned() + &self.drawn.remove() + "\x1b[?7h\x1b[?25h"
    }
}

/// Some of these end or stop purgd without dropping anything.
const ALL: [i32; 7] = [SIGINT, SIGQUIT, SIGTERM, SIGHUP, SIGTSTP, SIGCONT, SIGWINCH];

/// Once a signal is watched, only `obey` decides what it does.
fn watch(signals: &[i32]) -> Option<()> {
    let watch = WATCH.get_or_init(start_watching).as_ref()?;
    let mut added = signals
        .iter()
        .map(|signal| watch.signals.add_signal(*signal));
    added.all(|added| added.is_ok()).then_some(())
}

fn start_watching() -> Option<Watch> {
    let (mut signals, wake) = (Signals::new([0; 0]).ok()?, pipe().ok()?);
    let watch = Watch {
        signals: signals.handle(),
        wake,
    };
    let mut is_back = false;
    thread::spawn(move || {
        let signals = signals.forever();
        signals.for_each(|signal| is_back = obey(signal, is_back));
    });
    Some(watch)
}

/// `is_back`: the terminal was already taken again after Ctrl+Z. Returns the same for the next one.
fn obey(signal: i32, mut is_back: bool) -> bool {
    let stop = stop_flag().take_if(|_| signal == SIGINT);
    match signal {
        SIGWINCH => {}
        SIGINT if let Some(stop) = stop => stop.store(true, Ordering::Relaxed),
        // Comes after every Ctrl+Z, but a new picture may have been drawn before it.
        SIGCONT if is_back => is_back = false,
        SIGCONT => {
            if let Some(taken) = &mut *taken() {
                // The shell wrote something in between.
                taken.drawn = Drawn::default();
                taken.take();
            }
        }
        _ => {
            if signal != SIGTSTP {
                // A terminal that takes no output must not keep purgd alive.
                let most = Duration::from_secs(1) + background::left().unwrap_or_default();
                thread::spawn(move || {
                    thread::sleep(most);
                    end(signal);
                });
                end_agent();
            }
            // Held until the end, so that nothing changes the terminal again.
            let mut taken = taken();
            if let Some(taken) = &mut *taken {
                take_answer();
                write(&taken.give_back());
            }
            end(signal);
            // Going on after Ctrl+Z.
            if let Some(taken) = &mut *taken {
                taken.take();
            }
            is_back = true;
        }
    }
    wake();
    is_back
}

/// Only returns after Ctrl+Z.
fn end(signal: i32) {
    // In a container purgd can be process 1, which Linux doesn't end for a signal.
    if process::id() == 1 && signal != SIGTSTP {
        process::exit(128 + signal);
    }
    let _ = emulate_default_handler(signal);
}

fn write(text: &str) {
    let _ = stdout()
        .write_all(text.as_bytes())
        .and_then(|()| stdout().flush());
}
