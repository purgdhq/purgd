//! Asks the `zpool` tool which devices a ZFS pool is on: the kernel doesn't list
//! them in `/sys`.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(5);

/// What `zpool list` says about a pool. `None` if the tool is missing, fails or
/// doesn't answer in time.
pub(super) fn list_pool(pool: &str) -> Option<String> {
    let tool = ["/usr/sbin/zpool", "/sbin/zpool"]
        .into_iter()
        .find(|tool| Path::new(tool).is_file())?;
    // Pool names start with a letter; anything else could be read as an option.
    if !pool.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    run(Command::new(tool).args(["list", "-vHP", pool]), TIMEOUT)
}

/// The full paths of the devices in the output of `zpool list -vHP`.
pub(super) fn parse_devices(output: &str) -> Vec<PathBuf> {
    output
        .lines()
        .filter_map(|line| line.trim_start().split('\t').next())
        .filter(|name| name.starts_with('/'))
        .map(PathBuf::from)
        .collect()
}

fn run(command: &mut Command, timeout: Duration) -> Option<String> {
    let deadline = Instant::now() + timeout;
    let mut child = command
        .env_clear()
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (sender, receiver) = mpsc::channel();
    // Reads while the tool runs, so that it never waits for a full pipe.
    thread::spawn(move || {
        let mut output = String::new();
        if stdout.read_to_string(&mut output).is_ok() {
            let _ = sender.send(output);
        }
    });

    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                let left = deadline.saturating_duration_since(Instant::now());
                return receiver.recv_timeout(left).ok();
            }
            Ok(None) => thread::sleep(Duration::from_millis(5)),
            Ok(Some(_)) | Err(_) => return None,
        }
    }
    let _ = child.kill();
    // Waits elsewhere: a tool stuck in the kernel doesn't die until it gets out.
    thread::spawn(move || child.wait());
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_of_a_pool() {
        let output = "\
tank\t1.81T\t900G\t956G\t-\t-\t3%\t48%\t1.00x\tONLINE\t-
\tmirror-0\t928G\t450G\t478G\t-\t-\t3%\t48.5%\t-\tONLINE
\t/dev/disk/by-id/ata-DISK_A-part1\t931G\t-\t-\t-\t-\t-\t-\t-\tONLINE
\t/dev/sdb1\t931G\t-\t-\t-\t-\t-\t-\t-\tONLINE
logs\t-\t-\t-\t-\t-\t-\t-\t-\t-
\t/dev/mapper/log\t8G\t0\t7.5G\t-\t-\t0%\t0.00%\t-\tONLINE
cache\t-\t-\t-\t-\t-\t-\t-\t-\t-
\t/dev/nvme0n1p4\t100G\t1G\t99G\t-\t-\t0%\t1.00%\t-\tONLINE
";
        let expected = [
            "/dev/disk/by-id/ata-DISK_A-part1",
            "/dev/sdb1",
            "/dev/mapper/log",
            "/dev/nvme0n1p4",
        ];
        assert_eq!(parse_devices(output), expected.map(PathBuf::from));
        assert!(parse_devices("").is_empty());
    }

    #[test]
    fn run_returns_output_only_on_success() {
        let output = run(Command::new("/bin/echo").arg("a  $HOME"), TIMEOUT);
        assert_eq!(output.as_deref(), Some("a  $HOME\n"));
        assert_eq!(run(&mut Command::new("/bin/false"), TIMEOUT), None);
        assert_eq!(run(&mut Command::new("/no/such/tool"), TIMEOUT), None);
    }

    #[test]
    fn run_gives_up_on_a_tool_that_hangs() {
        let start = Instant::now();
        let output = run(
            Command::new("/bin/sleep").arg("30"),
            Duration::from_millis(50),
        );
        assert_eq!(output, None);
        assert!(start.elapsed() < Duration::from_secs(10));
    }
}
