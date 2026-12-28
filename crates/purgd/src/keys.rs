//! Ctrl+C is a key here too, so that purgd can finish what it is doing and restore the terminal.

use std::io::{IsTerminal, PipeReader, PipeWriter, Read, Stdin, Write, pipe, stdin, stdout};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;
use std::{process, thread};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::retry_on_intr;
use rustix::process::getpgrp;
use rustix::termios::{LocalModes, OptionalActions, Termios, tcgetattr, tcgetpgrp, tcsetattr};
use signal_hook::consts::{SIGCONT, SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGTSTP, SIGWINCH};
use signal_hook::iterator::Signals;
use signal_hook::low_level::emulate_default_handler;

/// The terminal, while keys are read. Whoever draws holds this, so that a signal can't come between.
pub struct Taken {
    before: Termios,
    /// How many lines are drawn that the next picture replaces.
    pub lines: usize,
}

static TAKEN: Mutex<Option<Taken>> = Mutex::new(None);

/// For the signals after which the picture has to be drawn again.
static WAKE: OnceLock<Option<PipeReader>> = OnceLock::new();

pub fn taken() -> MutexGuard<'static, Option<Taken>> {
    TAKEN.lock().unwrap_or_else(|error| error.into_inner())
}

/// How long after its first byte the rest of a key can come.
const MORE: Option<Duration> = Some(Duration::from_millis(30));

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

pub struct Keys {
    stdin: Stdin,
}

impl Keys {
    /// `None` if nobody can press keys here.
    pub fn open() -> Option<Self> {
        let stdin = stdin();
        // In the background, changing the terminal would stop purgd. In some containers
        // nobody knows which group is in front.
        let is_behind = tcgetpgrp(&stdin).is_ok_and(|front| front != getpgrp());
        if !stdin.is_terminal() || is_behind {
            return None;
        }
        let before = tcgetattr(&stdin).ok()?;
        WAKE.get_or_init(watch_signals);
        let mut taken = taken();
        taken.insert(Taken { before, lines: 0 }).take();
        Some(Self { stdin })
    }

    /// Also `None` if the picture has to be drawn again.
    pub fn next(&self, wait: Option<Duration>) -> Option<Key> {
        let mut wake = WAKE.get().and_then(Option::as_ref);
        let key = match self.byte(wait, &mut wake)? {
            3 => Key::Interrupt,
            b'\r' | b'\n' => Key::Enter,
            // Arrows send this and two more. The key itself sends nothing after it.
            0x1b => match self.byte(MORE, &mut None) {
                Some(b'[' | b'O') => match self.byte(MORE, &mut None)? {
                    b'A' => Key::Up,
                    b'B' => Key::Down,
                    b'C' => Key::Right,
                    b'D' => Key::Left,
                    _ => return None,
                },
                _ => Key::Escape,
            },
            byte => Key::Char(byte.into()),
        };
        Some(key)
    }

    fn byte(&self, wait: Option<Duration>, wake: &mut Option<&PipeReader>) -> Option<u8> {
        let wait = wait.and_then(|wait| Timespec::try_from(wait).ok());
        let mut ready = vec![PollFd::new(&self.stdin, PollFlags::IN)];
        ready.extend(wake.map(|wake| PollFd::new(wake, PollFlags::IN)));
        if retry_on_intr(|| poll(&mut ready, wait.as_ref())).ok()? == 0 {
            return None;
        }
        if ready[0].revents().is_empty() {
            let _ = wake.as_mut()?.read(&mut [0; 64]);
            return None;
        }
        let mut byte = [0];
        // Not through Rust's own buffer, which `poll` doesn't see.
        match rustix::io::read(&self.stdin, &mut byte) {
            Ok(1) => Some(byte[0]),
            // The terminal is gone.
            _ => Some(3),
        }
    }
}

impl Drop for Keys {
    fn drop(&mut self) {
        if let Some(mut taken) = taken().take() {
            taken.give_back();
        }
    }
}

impl Taken {
    /// Lines that are too long would make a picture taller than purgd thinks.
    fn take(&self) {
        let mut single = self.before.clone();
        single.local_modes -= LocalModes::ICANON | LocalModes::ECHO | LocalModes::ISIG;
        let _ = tcsetattr(stdin(), OptionalActions::Now, &single);
        write("\x1b[?25l\x1b[?7l");
    }

    fn give_back(&mut self) {
        let _ = tcsetattr(stdin(), OptionalActions::Now, &self.before);
        if self.lines > 0 {
            write(&("\x1b[A".repeat(self.lines) + "\r\x1b[J"));
        }
        self.lines = 0;
        write("\x1b[?7h\x1b[?25h");
    }
}

/// Some of these end or stop purgd without dropping anything.
fn watch_signals() -> Option<PipeReader> {
    let all = [SIGINT, SIGQUIT, SIGTERM, SIGHUP, SIGTSTP, SIGCONT, SIGWINCH];
    let (mut signals, (reader, writer)) = (Signals::new(all).ok()?, pipe().ok()?);
    let mut is_back = false;
    thread::spawn(move || {
        let signals = signals.forever();
        signals.for_each(|signal| is_back = obey(signal, is_back, &writer));
    });
    Some(reader)
}

/// `is_back`: the terminal was already taken again after Ctrl+Z. Returns the same for the next one.
fn obey(signal: i32, mut is_back: bool, mut wake: &PipeWriter) -> bool {
    match signal {
        SIGWINCH => {}
        // Comes after every Ctrl+Z, but a new picture may have been drawn before it.
        SIGCONT if is_back => is_back = false,
        SIGCONT => {
            if let Some(taken) = &mut *taken() {
                // The shell wrote something in between.
                taken.lines = 0;
                taken.take();
            }
        }
        _ => {
            if signal != SIGTSTP {
                // A terminal that takes no output must not keep purgd alive.
                thread::spawn(move || {
                    thread::sleep(Duration::from_secs(1));
                    end(signal);
                });
            }
            // Held until the end, so that nothing changes the terminal again.
            let mut taken = taken();
            if let Some(taken) = &mut *taken {
                taken.give_back();
            }
            end(signal);
            // Going on after Ctrl+Z.
            if let Some(taken) = &mut *taken {
                taken.take();
            }
            is_back = true;
        }
    }
    let _ = wake.write(&[0]);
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
