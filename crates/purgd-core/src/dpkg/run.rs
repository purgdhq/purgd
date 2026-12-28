//! The only place where purgd runs a program. A `.deb` is compressed, and reading that ourselves
//! would need several more crates.

use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process_group};

const MOST_TIME: Duration = Duration::from_secs(3);
/// Lists of files can take some MB.
const MOST_BYTES: u64 = 10_000_000;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Output {
    Whole(Vec<u8>),
    /// It failed, or its output is too long.
    Unclear,
    /// It was stopped, so it isn't worth trying the next file.
    TooSlow,
}

/// What a package says about itself, as a tar archive. `dpkg-deb` only prints this. With `--field`
/// it would first write a folder in `/tmp`, and run `tar` and `rm`.
pub(super) fn control_archive(dpkg_deb: &Path, package: &Path, stop: &AtomicBool) -> Output {
    // An absolute path can't be read as an option.
    if !dpkg_deb.is_absolute() || !package.is_absolute() {
        return Output::Unclear;
    }
    let program = Command::new(dpkg_deb)
        .arg("--ctrl-tarfile")
        .arg(package)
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
    let end = Instant::now() + MOST_TIME;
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
