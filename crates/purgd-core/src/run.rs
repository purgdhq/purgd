//! The only place where purgd runs programs: the package tools and `pkexec`, by their full path and
//! never through a shell.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread;
use std::time::{Duration, Instant};

use rustix::fs::{MemfdFlags, memfd_create};
use rustix::process::{Pid, Signal, kill_process_group};

/// Lists of files can take some MB.
const MOST_BYTES: u64 = 10_000_000;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Output {
    Whole(Vec<u8>),
    /// It failed, or its output is too long.
    Unclear,
    /// It was stopped, so it isn't worth trying the next file.
    TooSlow,
}

/// What a program prints that changes nothing. It ends after `most_time`, or once `stop` is set.
pub(crate) fn output(
    program: &Path,
    words: &[&OsStr],
    most_time: Duration,
    stop: &AtomicBool,
) -> Output {
    let program = Command::new(program)
        .args(words)
        .env_clear()
        .env("LC_ALL", "C")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // So that what it starts itself can be stopped with it.
        .process_group(0)
        .spawn();
    let Ok(mut program) = program else {
        return Output::Unclear;
    };
    let end = Instant::now() + most_time;
    let (sender, receiver) = channel();
    let output = program.stdout.take();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let output = output.map(|output| output.take(MOST_BYTES + 1));
        let read = output.map(|mut output| output.read_to_end(&mut bytes));
        let is_whole = matches!(read, Some(Ok(_))) && bytes.len() as u64 <= MOST_BYTES;
        // Nobody listens if it took too long.
        let _ = sender.send(is_whole.then_some(bytes));
    });
    let bytes = loop {
        match receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(bytes) => break bytes,
            Err(RecvTimeoutError::Timeout)
                if Instant::now() < end && !stop.load(Ordering::Relaxed) => {}
            Err(_) => {
                end_all(&mut program);
                return Output::TooSlow;
            }
        }
    };
    // It can close its output and go on.
    while bytes.is_some() && Instant::now() < end {
        match program.try_wait() {
            Ok(None) => thread::sleep(Duration::from_millis(1)),
            Ok(Some(status)) if status.success() => {
                return bytes.map_or(Output::Unclear, Output::Whole);
            }
            _ => return Output::Unclear,
        }
    }
    end_all(&mut program);
    match bytes {
        Some(_) => Output::TooSlow,
        None => Output::Unclear,
    }
}

fn end_all(program: &mut Child) {
    // Until it is waited for, no other program can get its number.
    if let Some(group) = i32::try_from(program.id()).ok().and_then(Pid::from_raw) {
        let _ = kill_process_group(group, Signal::KILL);
    }
    let _ = program.wait();
}

/// How a program ended that changes something.
pub(crate) struct Ended {
    pub code: Option<i32>,
    /// Whether `real` ran, and not only what asks for the password before it.
    pub is_started: bool,
    /// The last thing that it complained about.
    pub complaint: String,
}

/// Waits for a program that can ask for a password in the terminal, such as `pkexec`. That one then
/// becomes the `real` one, which must not be stopped halfway, and `on_start` is called.
pub(crate) fn in_terminal(
    program: &Path,
    words: &[&OsStr],
    real: Option<&str>,
    on_start: &dyn Fn(),
) -> io::Result<Ended> {
    // Not a pipe: if purgd is killed, the program has to be able to go on.
    let mut complaints = File::from(memfd_create("complaints", MemfdFlags::CLOEXEC)?);
    let mut program = Command::new(program)
        .args(words)
        // Without the folders for root, dpkg refuses to work. After `su` they can be missing.
        .env(
            "PATH",
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        )
        // With these, flatpak would work somewhere else than where purgd looked.
        .env_remove("FLATPAK_USER_DIR")
        .env_remove("FLATPAK_SYSTEM_DIR")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(complaints.try_clone()?)
        .spawn()?;
    let name = format!("/proc/{}/comm", program.id());
    let mut is_started = false;
    let status = loop {
        if let Some(status) = program.try_wait()? {
            break status;
        }
        let is_real = |name: String| Some(name.trim_end()) == real;
        if !is_started && fs::read_to_string(&name).is_ok_and(is_real) {
            is_started = true;
            on_start();
        }
        thread::sleep(Duration::from_millis(10));
    };
    let mut text = Vec::new();
    complaints.rewind()?;
    complaints.take(MOST_BYTES).read_to_end(&mut text)?;
    let text = String::from_utf8_lossy(&text);
    // dpkg ends with the names again, after the reason.
    let lines = text
        .lines()
        .take_while(|line| !line.starts_with("Errors were encountered"));
    let last = lines.map(str::trim).filter(|line| !line.is_empty()).last();
    Ok(Ended {
        code: status.code(),
        is_started,
        complaint: last.unwrap_or_default().to_owned(),
    })
}
