//! Apps from apt and Flatpak that can be removed, with programs that stand in for the real tools.

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use super::Fixture;

const TOOLS: [&str; 4] = ["apt-get", "dpkg", "flatpak", "pkexec"];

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
        let tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("bin");
        TOOLS.into_iter().fold(fixture, |fixture, tool| {
            fixture.symlink(&format!("usr/bin/{tool}"), tools.join(tool))
        })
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

    /// For everyone, in the menu.
    pub fn with_entry(self, id: &str, lines: &str) -> Self {
        let path = format!("usr/share/applications/{id}.desktop");
        self.text(&path, &entry_text(lines))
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
