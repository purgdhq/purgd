//! Apps from apt and Flatpak that can be removed, with programs that stand in for the real tools.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

use super::Fixture;

const TOOLS: [&str; 7] = [
    "apt-get",
    "dpkg",
    "flatpak",
    "pacman",
    "pkexec",
    "pkttyagent",
    "snap",
];

impl Fixture {
    /// Slack from apt, and Clock from Flatpak. The home is `me`.
    pub fn with_apps(self) -> Self {
        let now = SystemTime::now();
        let old = now - Duration::from_secs(60 * 24 * 60 * 60);
        let app = "var/lib/flatpak/app/org.example.Clock";
        let entry = "x86_64/stable/abc/export/share/applications/org.example.Clock.desktop";
        let fixture = self
            .with_package("slack-desktop", "", &["/usr/bin/slack"])
            .with_entry(
                "slack",
                "Name=Slack\nExec=/usr/bin/slack %U\nStartupWMClass=Slack",
            )
            .file("me/.config/Slack/storage", 6_000_000, now)
            .file("me/.cache/slack/a", 3_000_000, now)
            .file(&format!("{app}/x86_64/stable/abc/files/clock"), 96_000, old)
            .text(
                &format!("{app}/{entry}"),
                &entry_text("Name=Clock\nExec=clock"),
            )
            .symlink(&format!("{app}/x86_64/stable/active"), "abc")
            .symlink(&format!("{app}/current"), "x86_64/stable")
            .file("me/.var/app/org.example.Clock/data/a", 50_000, now);
        TOOLS.into_iter().fold(fixture, Self::with_tool)
    }

    /// One of the programs in `bin`.
    pub fn with_tool(self, tool: &str) -> Self {
        let tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("bin");
        self.symlink(&format!("usr/bin/{tool}"), tools.join(tool))
    }

    /// Installed, with these `fields` in the database and these paths. An entry in the menu with
    /// the first word of its name is its own.
    pub fn with_package(self, name: &str, fields: &str, paths: &[&str]) -> Self {
        let status = self.root().join("var/lib/dpkg/status");
        let before = fs::read_to_string(status).unwrap_or_default();
        let text = format!(
            "{before}Package: {name}\nStatus: install ok installed\nVersion: 1.0\n\
             Architecture: all\nInstalled-Size: 310\n{fields}\n"
        );
        let short = name.split('-').next().unwrap_or(name);
        let list = format!(
            "/usr/share/applications/{short}.desktop\n{}\n",
            paths.join("\n")
        );
        let fixture = paths.iter().fold(self, |fixture, path| {
            fixture.text(path.trim_start_matches('/'), "a file")
        });
        fixture
            .text("var/lib/dpkg/status", &text)
            .text(&format!("var/lib/dpkg/info/{name}.list"), &list)
    }

    /// The same from pacman.
    pub fn with_pacman_package(self, name: &str, paths: &[&str]) -> Self {
        let folder = format!("var/lib/pacman/local/{name}-1.0-1");
        let about = format!("%NAME%\n{name}\n\n%VERSION%\n1.0-1\n\n%SIZE%\n310000\n\n");
        let files: String = paths.iter().map(|path| format!("{path}\n")).collect();
        let fixture = paths
            .iter()
            .fold(self, |fixture, path| fixture.text(path, "a file"));
        fixture.text(&format!("{folder}/desc"), &about).text(
            &format!("{folder}/files"),
            &format!("%FILES%\nusr/\n{files}usr/share/applications/{name}.desktop\n\n"),
        )
    }

    /// A snap in two revisions, in the menu as `title`, that did not save anything yet.
    pub fn with_snap(self, name: &str, title: &str, confinement: &str) -> Self {
        let now = SystemTime::now();
        let entry = format!("Name={title}\nExec=/snap/bin/{name} %U\nX-SnapInstanceName={name}");
        let about = format!("name: {name}\nconfinement: {confinement}\n");
        self.file(
            &format!("var/lib/snapd/snaps/{name}_11.snap"),
            4_000_000,
            now,
        )
        .file(
            &format!("var/lib/snapd/snaps/{name}_12.snap"),
            5_000_000,
            now,
        )
        .text(&format!("snap/{name}/12/meta/snap.yaml"), &about)
        .symlink(&format!("snap/{name}/current"), "12")
        .symlink(&format!("snap/bin/{name}"), "/usr/bin/snap")
        .symlink(&format!("me/snap/{name}/current"), "12")
        .dir(&format!("me/snap/{name}/common"))
        .text(
            &format!("var/lib/snapd/desktop/applications/{name}_{name}.desktop"),
            &entry_text(&entry),
        )
    }

    /// For everyone, in the menu.
    pub fn with_entry(self, id: &str, lines: &str) -> Self {
        let path = format!("usr/share/applications/{id}.desktop");
        self.text(&path, &entry_text(lines))
    }

    /// An app that a script put in the system, with its own service: a link for its program, two
    /// entries in the menu, and links in its folder.
    pub fn with_script_app(self) -> Self {
        let (now, folder) = (SystemTime::now(), "usr/local/lib/vicinae");
        let menu = "usr/local/share/applications";
        let unit = "[Service]\nExecStart=/usr/local/bin/vicinae server --replace\n\
                    ExecReload=/bin/kill -HUP $MAINPID\n";
        ["usr/bin", "usr/local/bin"]
            .into_iter()
            .fold(self, Self::dir)
            .with_tool("rm")
            .file(&format!("{folder}/usr/bin/vicinae"), 5_000_000, now)
            .symlink(&format!("{folder}/AppRun"), "usr/bin/vicinae")
            .symlink("usr/local/bin/vicinae", "../lib/vicinae/usr/bin/vicinae")
            .text(
                &format!("{menu}/vicinae.desktop"),
                &entry_text(
                    "Name=Vicinae\nExec=vicinae server\n[Desktop Action a]\nExec=vicinae open",
                ),
            )
            .text(
                &format!("{menu}/vicinae-url-handler.desktop"),
                &entry_text("Name=Vicinae Links\nNoDisplay=true\nExec=vicinae %u"),
            )
            .text("usr/local/lib/systemd/user/vicinae.service", unit)
            .file("me/.config/vicinae/settings", 2_000_000, now)
            .closed()
    }

    /// Only the owner can change anything, as in a real system. In the tests that is who has `/`.
    pub fn closed(self) -> Self {
        let mut command = Command::new("chmod");
        let status = command.args(["-R", "go-w"]).arg(self.root()).status();
        assert!(status.unwrap().success());
        self
    }

    /// Replaces what is there.
    pub fn text(self, path: &str, text: &str) -> Self {
        let full = self.resolve_with_parent(path);
        fs::write(full, text).unwrap_or_else(|e| panic!("write {path}: {e}"));
        self
    }
}

fn entry_text(lines: &str) -> String {
    format!("[Desktop Entry]\nType=Application\n{lines}\n")
}
