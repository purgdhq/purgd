//! The only place where purgd runs programs, by their full path: the package tools, `pkexec`, `curl`
//! and itself. The only script is the installer that is built in.

use std::env;
use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File};
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{self, Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use rustix::fs::{MemfdFlags, memfd_create};
use rustix::process::{Pid, Signal, geteuid, kill_process, kill_process_group};

use crate::failure::Failure;
use crate::walker::clock;

const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
/// For the one that asks for the password to be ready.
const MOST_WAIT: Duration = Duration::from_secs(5);
const INSTALLER: &str = include_str!("../../../install.sh");
/// How `curl` gets out of a network that has a proxy or certificates of its own.
const FOR_NETWORK: [&str; 9] = [
    "https_proxy",
    "HTTPS_PROXY",
    "all_proxy",
    "ALL_PROXY",
    "no_proxy",
    "NO_PROXY",
    "CURL_CA_BUNDLE",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];
/// Lists of files can take some MB.
const MOST_BYTES: u64 = 10_000_000;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Output {
    Whole(Vec<u8>),
    /// What it printed before it failed.
    Failed(Vec<u8>),
    /// It didn't start, or its output is too long.
    Unclear,
    /// It was stopped, so it isn't worth trying the next file.
    TooSlow,
}

/// What a program prints that changes nothing. It ends after `most_time`, or once `stop` is set.
pub(crate) fn output(
    program: &Path,
    words: &[impl AsRef<OsStr>],
    most_time: Duration,
    stop: &AtomicBool,
) -> Output {
    output_with(program, words, &[], most_time, stop)
}

/// Where this address leads to. It gets nothing about the user or the computer.
pub(crate) fn redirect(curl: &Path, address: &str, stop: &AtomicBool) -> Output {
    // The first one is about the user's own settings, which could add more.
    let words = "-q --silent --head --proto =https --max-time 10 --user-agent purgd \
                 --output /dev/null --write-out %{redirect_url}";
    let words = words.split_whitespace().chain([address]);
    let words: Vec<_> = words.collect();
    output_with(curl, &words, &FOR_NETWORK, Duration::from_secs(12), stop)
}

/// `kept` are the variables that it gets.
fn output_with(
    program: &Path,
    words: &[impl AsRef<OsStr>],
    kept: &[&str],
    most_time: Duration,
    stop: &AtomicBool,
) -> Output {
    let kept = kept
        .iter()
        .filter_map(|name| Some((name, env::var_os(name)?)));
    let program = Command::new(program)
        .args(words)
        .env_clear()
        .envs(kept)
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
            Ok(Some(status)) => {
                let kind = match status.success() {
                    true => Output::Whole,
                    false => Output::Failed,
                };
                return bytes.map_or(Output::Unclear, kind);
            }
            Err(_) => return Output::Unclear,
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
    let _ = kill_process_group(Pid::from_child(program), Signal::KILL);
    let _ = program.wait();
}

/// For what a program can only write to a file. Gone again with all in it once it isn't needed.
pub(crate) struct PrivateFolder(pub PathBuf);

impl PrivateFolder {
    pub fn new() -> io::Result<Self> {
        let folder = env::temp_dir().join(format!("purgd-{}-{}", process::id(), clock()));
        // Fails if somebody else made it before.
        DirBuilder::new().mode(0o700).create(&folder)?;
        Ok(Self(folder))
    }
}

impl Drop for PrivateFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Another purgd, which goes on after this one and its terminal.
pub(crate) fn start_self(word: &str) {
    let _ = Command::new("/proc/self/exe")
        .arg(word)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
}

/// Only returns if it failed. The script is never a file that somebody could change.
pub(crate) fn become_installer(tools: &Path, folder: &Path, version: &str) -> io::Error {
    let script = memfd_create("installer", MemfdFlags::CLOEXEC).map(File::from);
    let script = script.map_err(io::Error::from).and_then(|mut script| {
        script.write_all(INSTALLER.as_bytes())?;
        script.rewind()?;
        Ok(script)
    });
    let script = match script {
        Ok(script) => script,
        Err(error) => return error,
    };
    let path = format!("{}:{PATH}", tools.display());
    Command::new("/bin/sh")
        .env("PATH", path)
        .env("PURGD_VERSION", format!("v{version}"))
        .env("PURGD_INSTALL_DIR", folder)
        .env("PURGD_IS_UPDATE", "1")
        .env_remove("PURGD_BASE_URL")
        .stdin(script)
        .exec()
}

/// How a program ended that changes something.
pub(crate) struct Ended {
    pub code: Option<i32>,
    /// Whether `real` ran, and not only what asks for the password before it.
    pub is_started: bool,
    /// The last thing that it complained about.
    pub complaint: String,
    /// Nothing asked for a password, as nothing could.
    pub has_no_agent: bool,
}

impl Ended {
    /// Whether nobody entered the right password, so that it isn't worth asking again.
    pub fn is_refused(&self) -> bool {
        self.has_no_agent || !self.is_started && matches!(self.code, None | Some(126 | 127))
    }

    /// Why it failed. `error` says what it couldn't do, and the user can run `command` instead.
    pub fn why_not(self, error: String, command: String) -> Failure {
        let refused = |error| Failure::with_command(error, "Do it yourself.", &*command);
        match self {
            // What pkexec says if the user cancels, or may not do this.
            Self {
                code: Some(126),
                is_started: false,
                ..
            } => Failure::new(CANCELLED, ""),
            Self {
                has_no_agent: true, ..
            } => refused("Nothing here can ask for the password."),
            Self {
                code: Some(127),
                is_started: false,
                ..
            } => refused(NOT_ALLOWED),
            Self { code: None, .. } => Failure::new("It was stopped.", ""),
            Self { complaint, .. } => {
                let next = match complaint.trim_end_matches('.') {
                    "" => "See what it says.".to_owned(),
                    complaint => format!("{complaint}. See all of it."),
                };
                Failure::with_command(error, next, command)
            }
        }
    }
}

pub(crate) const CANCELLED: &str = "The question for the password was cancelled.";
pub(crate) const NOT_ALLOWED: &str = "Your system didn't allow it.";

/// Asks for the password in the terminal, for what purgd starts or asks.
pub(crate) struct Agent;

static AGENT: Mutex<Option<Child>> = Mutex::new(None);

impl Agent {
    /// `None` if it can't ask here. Not the one inside `pkexec`: that runs as root, and newer
    /// versions of polkit then refuse the right password.
    fn start(program: &Path, words: &[&str]) -> Option<Self> {
        // Held, so that a signal can't come before anybody knows of it.
        let mut known = lock(&AGENT);
        let mut agent = Command::new(program)
            .args(["--process", &process::id().to_string()])
            // It closes this once it is ready.
            .args(["--notify-fd", "1"])
            .args(words)
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let ready = agent.stdout.take();
        *known = Some(agent);
        drop(known);
        // From here on it ends in every case.
        let agent = Self;
        let (sender, receiver) = channel();
        thread::spawn(move || {
            let _ = ready.map(|mut ready| ready.read_to_end(&mut Vec::new()));
            let _ = sender.send(());
        });
        receiver.recv_timeout(MOST_WAIT).ok()?;
        Some(agent)
    }
}

impl Agent {
    /// For a service that purgd asks. The desktop comes first, if it can ask.
    pub fn for_service(tools: &Path) -> Option<Self> {
        match geteuid().is_root() {
            true => None,
            false => Self::start(&tools.join("pkttyagent"), &["--fallback"]),
        }
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        end_agent();
    }
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Before a signal ends purgd: otherwise what asks for the password would stay.
pub fn end_agent() {
    let Some(mut agent) = lock(&AGENT).take() else {
        return;
    };
    // This way it first shows again what is typed.
    let _ = kill_process(Pid::from_child(&agent), Signal::TERM);
    let end = Instant::now() + Duration::from_millis(500);
    while Instant::now() < end && matches!(agent.try_wait(), Ok(None)) {
        thread::sleep(Duration::from_millis(5));
    }
    let _ = agent.kill();
    let _ = agent.wait();
}

/// Runs a program as root. The desktop asks for the password in a window of its own. Without one,
/// the question is in the terminal.
pub(crate) fn as_root(
    tools: &Path,
    program: &str,
    words: &[impl AsRef<OsStr>],
    on_start: &dyn Fn(),
) -> io::Result<Ended> {
    let path = tools.join(program);
    if geteuid().is_root() {
        return in_terminal(&path, words, Some(program), on_start);
    }
    let mut all = vec!["--disable-internal-agent".as_ref(), path.as_os_str()];
    all.extend(words.iter().map(AsRef::as_ref));
    let ask = || in_terminal(&tools.join("pkexec"), &all, Some(program), on_start);
    let ended = ask()?;
    if ended.is_started || !ended.complaint.contains("No authentication agent found") {
        return Ok(ended);
    }
    match Agent::start(&tools.join("pkttyagent"), &[]) {
        Some(_agent) => ask(),
        None => Ok(Ended {
            has_no_agent: true,
            ..ended
        }),
    }
}

/// Waits for a program that can ask for a password in the terminal, such as `pkexec`. That one then
/// becomes the `real` one, which must not be stopped halfway, and `on_start` is called.
pub(crate) fn in_terminal(
    program: &Path,
    words: &[impl AsRef<OsStr>],
    real: Option<&str>,
    on_start: &dyn Fn(),
) -> io::Result<Ended> {
    // Not a pipe: if purgd is killed, the program has to be able to go on.
    let mut complaints = File::from(memfd_create("complaints", MemfdFlags::CLOEXEC)?);
    let mut program = Command::new(program)
        .args(words)
        // Without the folders for root, dpkg refuses to work. After `su` they can be missing.
        .env("PATH", PATH)
        // What it complains about is looked at.
        .env("LC_ALL", "C")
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
        has_no_agent: false,
    })
}
