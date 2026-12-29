//! Only commands that don't scan, as that would read the whole computer.

use std::fs::File;
use std::io::Read;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Output, Stdio};
use std::time::SystemTime;

use purgd_fixtures::Fixture;
use rustix::process::{Pid, Signal, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{LocalModes, tcgetattr};

fn command(home: &Fixture, words: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_purgd"));
    command.args(words).env_clear();
    command.env("HOME", home.root()).env("TMPDIR", home.root());
    command
}

fn purgd(home: &Fixture, words: &[&str], config: Option<&str>) -> Output {
    let mut command = command(home, words);
    command.envs(config.map(|config| ("XDG_CONFIG_HOME", config)));
    command.output().unwrap()
}

#[test]
fn rules_are_read_from_the_config_folder() {
    let home = Fixture::new().dir("moved");
    let moved = home.root().join("moved");
    for (config, folder) in [
        (None, "~/.config"),
        (Some("not/absolute"), "~/.config"),
        (moved.to_str(), "~/moved"),
    ] {
        let output = purgd(&home, &["rules", "check"], config);
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            text,
            format!("✓  No mistakes in {folder}/purgd/rules.toml\n")
        );
    }
}

#[test]
fn failures_have_an_exit_code() {
    let home = Fixture::new();
    let output = purgd(&home, &["nonsense", "--json"], None);
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        !output.status.success() && json["next"].is_string(),
        "{json}"
    );
    let output = purgd(&home, &["trash", "restore", "--json"], None);
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let error = "the following required arguments were not provided: <ITEMS>...";
    assert_eq!(json["error"], error);
    let output = purgd(&home, &["scan", "/"], None);
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(
        !output.status.success()
            && text.contains("purgd always scans")
            && text.ends_with("See what is known about it.  purgd explain /\n"),
        "{text}"
    );
    assert!(purgd(&home, &["--help"], None).status.success());
}

#[test]
fn output_that_cannot_be_written_is_a_failure() {
    let home = Fixture::new();
    // A pipe that nobody reads, and a full disk.
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let full = File::options().write(true).open("/dev/full").unwrap();
    for out in [Stdio::from(writer), Stdio::from(full)] {
        let status = command(&home, &["rules", "check"]).stdout(out).status();
        assert_eq!(status.unwrap().code(), Some(1));
    }
}

#[test]
fn errors_that_cannot_be_written_change_nothing() {
    let mut command = command(&Fixture::new(), &["trash", "restore", "nothing"]);
    let full = File::options().write(true).open("/dev/full").unwrap();
    assert_eq!(command.stderr(full).status().unwrap().code(), Some(1));
}

/// A pair of ours and theirs.
fn terminal() -> (File, File) {
    let ours = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    grantpt(&ours).unwrap();
    unlockpt(&ours).unwrap();
    let path = ptsname(&ours, Vec::new()).unwrap().into_string().unwrap();
    let theirs = File::options().read(true).write(true).open(path).unwrap();
    (ours.into(), theirs)
}

#[test]
fn words_with_codes_do_nothing_to_the_terminal() {
    let home = Fixture::new();
    let word = "x\x1b[31m\x1b]0;t\x07";
    for (words, code) in [(&["trash", "restore", word][..], 1), (&[word][..], 2)] {
        let (mut ours, theirs) = terminal();
        let mut command = command(&home, words);
        let status = command.stderr(theirs).status().unwrap();
        // Then nobody else has the terminal open, so reading it ends.
        drop(command);
        let mut shown = Vec::new();
        let _ = ours.read_to_end(&mut shown);
        let shown = String::from_utf8(shown).unwrap();
        assert_eq!(status.code(), Some(code), "{shown}");
        assert!(
            shown.contains('x') && !shown.contains(['\x1b', '\x07']),
            "{shown:?}"
        );
    }
}

#[test]
fn signals_leave_the_terminal_as_it_was() {
    let now = SystemTime::now();
    let home = Fixture::new()
        .file(".local/share/Trash/files/x", 1, now)
        .dir(".local/share/Trash/info");
    for signal in [Signal::TERM, Signal::HUP, Signal::INT, Signal::QUIT] {
        let (ours, theirs) = terminal();
        let before = tcgetattr(&theirs).unwrap();
        let mut command = command(&home, &["trash"]);
        command.stdin(theirs.try_clone().unwrap());
        let mut child = command.stdout(theirs.try_clone().unwrap()).spawn().unwrap();

        let (mut ours, mut shown) = (ours, String::new());
        let mut read = |shown: &mut String, end: &str| {
            while !shown.contains(end) {
                let mut bytes = [0; 4096];
                let length = ours.read(&mut bytes).unwrap();
                shown.push_str(&String::from_utf8_lossy(&bytes[..length]));
            }
        };
        read(&mut shown, "q leave");
        assert!(
            !tcgetattr(&theirs)
                .unwrap()
                .local_modes
                .contains(LocalModes::ECHO)
        );
        kill_process(Pid::from_child(&child), signal).unwrap();
        assert_eq!(child.wait().unwrap().signal(), Some(signal.as_raw()));
        assert_eq!(tcgetattr(&theirs).unwrap().local_modes, before.local_modes);
        shown.clear();
        read(&mut shown, "\x1b[?25h");
    }
}
