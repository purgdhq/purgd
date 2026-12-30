//! `install.sh` in a real terminal, with a made-up home and a made-up `curl`.

use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::Duration;
use std::{env, fs, thread};

use purgd_fixtures::Fixture;
use rustix::process::Signal;

use crate::pty_tests::{Gate, Session};
use crate::tests::Demo;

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

/// purgd as the installer put it there, and a release of `version` to download. That one only says
/// its version, or fails.
fn release(version: &str, code: u8) -> Demo {
    let link = format!("https://github.com/purgdhq/purgd/releases/tag/v{version}");
    let fixture = Fixture::new()
        .with_tool("curl")
        .text("me/.local/bin/purgd", "the old one")
        .text("release", &link)
        .text(
            "build/purgd",
            &format!("#!/bin/sh\necho {version}\nexit {code}\n"),
        )
        .dir("download");
    let build = "chmod +x build/purgd
        file=purgd-$(uname -m | sed s/arm64/aarch64/)-linux.tar.gz
        tar -czf download/$file -C build purgd
        cd download && sha256sum $file > SHA256SUMS";
    let mut command = Command::new("sh");
    command.args(["-ec", build]).current_dir(fixture.root());
    assert!(command.status().unwrap().success());
    let engine = Demo::engine_in(fixture.root());
    Demo { fixture, engine }
}

fn files_in(demo: &Demo) -> Vec<String> {
    let files = fs::read_dir(demo.path(".local/bin")).unwrap();
    let names = files.map(|file| file.unwrap().file_name().into_string().unwrap());
    names.collect()
}

#[test]
fn an_update_replaces_purgd_or_leaves_the_old_one() {
    let answer = |demo: &Demo, keys: &str| {
        let mut session = Session::purgd(demo, "update", 100, 30);
        session.wait_for("Update purgd from");
        session.press(keys);
        let (status, left) = session.end();
        (status.code(), left.join("\n"))
    };
    let now = |demo: &Demo| fs::read_to_string(demo.path(".local/bin/purgd")).unwrap();

    let demo = release("99.0.1", 0);
    for (keys, code) in [("\x1b", 0), ("\x1b[C\r", 0), ("\x03", 130)] {
        let (status, text) = answer(&demo, keys);
        assert_eq!((status, &*text), (Some(code), "Nothing was updated."));
        assert_eq!(now(&demo), "the old one");
    }
    let (status, text) = answer(&demo, "\r");
    assert_eq!(status, Some(0), "{text}");
    assert!(
        text.ends_with("/me/.local/bin/purgd") || text.ends_with("~/.local/bin/purgd"),
        "{text}"
    );
    assert!(
        text.contains("✓  Installed") && !text.contains("purgd scan"),
        "{text}"
    );
    assert!(now(&demo).contains("echo 99.0.1"));
    assert_eq!(files_in(&demo), ["purgd"]);
    let asked = fs::read_to_string(demo.fixture.root().join("asked")).unwrap();
    assert!(
        asked
            .lines()
            .last()
            .unwrap()
            .contains("/releases/download/v99.0.1/purgd-")
    );

    let broken = release("99.0.1", 1);
    let changed = release("99.0.1", 0);
    fs::write(changed.fixture.root().join("download/SHA256SUMS"), "").unwrap();
    let gone = release("99.0.1", 0);
    fs::remove_dir_all(gone.fixture.root().join("download")).unwrap();
    for (demo, reason) in [
        (broken, "doesn't run on this computer"),
        (changed, "doesn't match its checksum"),
        (gone, "The download failed"),
    ] {
        let (status, text) = answer(&demo, "\r");
        assert_eq!(status, Some(1), "{text}");
        assert!(
            text.contains(reason) && text.contains("Nothing was installed."),
            "{text}"
        );
        assert_eq!(now(&demo), "the old one");
        assert_eq!(files_in(&demo), ["purgd"]);
    }
}
