//! Reads single keys from the terminal. Ctrl+C is a key here too, so that purgd can
//! finish what it is doing and leave the terminal as it was.

use std::io::{IsTerminal, Stdin, Write, stdin, stdout};
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::getpgrp;
use rustix::termios::{LocalModes, OptionalActions, Termios, tcgetattr, tcgetpgrp, tcsetattr};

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

/// Reads keys until this is dropped.
pub struct Keys {
    stdin: Stdin,
    before: Termios,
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
        let mut single = before.clone();
        single.local_modes -= LocalModes::ICANON | LocalModes::ECHO | LocalModes::ISIG;
        tcsetattr(&stdin, OptionalActions::Now, &single).ok()?;
        show_cursor(false);
        Some(Self { stdin, before })
    }

    /// Waits for a key, at most this long.
    pub fn next(&self, wait: Option<Duration>) -> Option<Key> {
        let key = match self.byte(wait)? {
            3 => Key::Interrupt,
            b'\r' | b'\n' => Key::Enter,
            // Arrows send this and two more. The key itself sends nothing after it.
            0x1b => match self.byte(Some(Duration::from_millis(30))) {
                Some(b'[' | b'O') => match self.byte(Some(Duration::from_millis(30)))? {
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

    fn byte(&self, wait: Option<Duration>) -> Option<u8> {
        let wait = wait.and_then(|wait| Timespec::try_from(wait).ok());
        let mut ready = [PollFd::new(&self.stdin, PollFlags::IN)];
        if poll(&mut ready, wait.as_ref()).ok()? == 0 {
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
        let _ = tcsetattr(&self.stdin, OptionalActions::Now, &self.before);
        show_cursor(true);
    }
}

fn show_cursor(is_shown: bool) {
    let end = if is_shown { 'h' } else { 'l' };
    let _ = write!(stdout(), "\x1b[?25{end}").and_then(|()| stdout().flush());
}
