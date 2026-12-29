//! `install.sh` in a real terminal, with a made-up home and a made-up `curl`.

use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::Duration;
use std::{env, fs, thread};

use purgd_fixtures::Fixture;
use rustix::process::Signal;

use crate::pty_tests::{Gate, Session};

#[test]
fn a_stopped_installer_leaves_nothing_running() {
    let script = include_str!("../../../install.sh");
    // A signal can come before the script knows what it started. There it waits for the test.
    let held = script.replace("    pid=$!\n", "    cat \"$HOME/gate\"\n    pid=$!\n");
    assert_ne!(script, held);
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
    for (signal, code, script) in [
        (Signal::INT, 130, script),
        (Signal::TERM, 143, script),
        (Signal::HUP, 129, script),
        (Signal::TERM, 143, &held),
    ] {
        let fixture = Fixture::new().dir("bin").dir("tmp");
        let pid = fixture.root().join("pid");
        let curl = format!("echo $$ > '{}'\nexec sleep 60", pid.display());
        let gate = Gate::at(fixture.root().join("gate"), String::new());
        let mut session = start(&fixture, script, &curl);
        let at_gate = match script == held {
            true => session.waiting(&gate),
            false => {
                session.wait_for("Downloading");
                None
            }
        };
        while fs::read_to_string(&pid).is_ok_and(|text| text.is_empty()) || !pid.exists() {
            thread::sleep(Duration::from_millis(10));
        }
        session.send(signal);
        drop(at_gate);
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
