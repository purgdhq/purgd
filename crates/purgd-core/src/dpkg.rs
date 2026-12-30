//! Packages of Debian, Ubuntu and what is based on them: those installed, and those in a `.deb`.

use std::cmp::Ordering;
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::run;

/// All packages that dpkg knows.
pub struct Status(String);

/// Fields of an installed package.
pub(crate) struct Installed<'a> {
    pub package: Package<'a>,
    /// What the user wants with it: `install`, `hold` and others.
    pub wanted: &'a str,
    pub needs: Vec<&'a str>,
    pub section: &'a str,
    /// The computer may not start or update without it.
    pub is_system: bool,
    /// What it says that it takes.
    pub bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Package<'a> {
    pub name: &'a str,
    pub version: &'a str,
    pub architecture: &'a str,
}

impl Status {
    /// Without dpkg there are none.
    pub fn read(root: &Path) -> Self {
        let text = fs::read(root.join("var/lib/dpkg/status")).unwrap_or_default();
        Self(String::from_utf8_lossy(&text).into_owned())
    }

    pub(crate) fn installed(&self) -> impl Iterator<Item = Installed<'_>> {
        self.0.split("\n\n").filter_map(Installed::read)
    }

    /// Every package that it has any trace of, with how much of it is there: `installed`,
    /// `config-files` and others.
    pub(crate) fn states(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.split("\n\n").filter_map(|text| {
            let state = field(text, "Status")?.rsplit(' ').next()?;
            Some((field(text, "Package")?, state))
        })
    }
}

fn field<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let mut lines = text.lines();
    lines.find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
}

impl<'a> Installed<'a> {
    /// `None` if it isn't fully installed.
    fn read(text: &'a str) -> Option<Self> {
        let needs = ["Depends", "Pre-Depends"].into_iter();
        let needs = needs.filter_map(|name| field(text, name));
        let needs = needs.flat_map(|names| names.split([',', '|']));
        let needs =
            needs.filter_map(|name| name.split([' ', '(', ':']).find(|name| !name.is_empty()));
        let is_set = |name| field(text, name) == Some("yes");
        let kilobytes = field(text, "Installed-Size").and_then(|size| size.parse::<u64>().ok());
        Some(Self {
            section: field(text, "Section").unwrap_or_default(),
            is_system: ["Essential", "Protected", "Important"]
                .into_iter()
                .any(is_set)
                || field(text, "Priority") == Some("required"),
            bytes: kilobytes.unwrap_or(0).saturating_mul(1024),
            package: Package::read(text)?,
            wanted: field(text, "Status")?.strip_suffix(" ok installed")?,
            needs: needs.collect(),
        })
    }
}

impl<'a> Package<'a> {
    fn read(text: &'a str) -> Option<Self> {
        Some(Self {
            name: field(text, "Package")?,
            version: field(text, "Version").unwrap_or_default(),
            architecture: field(text, "Architecture").unwrap_or_default(),
        })
    }

    /// Whether all three look as Debian's rules say. Then they can also be shown as they are.
    pub fn is_clear(&self) -> bool {
        let is_made_of = |text: &str, others: &str| {
            let is_fine = |c: char| c.is_ascii_alphanumeric() || others.contains(c);
            (1..=100).contains(&text.len()) && text.chars().all(is_fine)
        };
        let version = self.version;
        let (epoch, rest) = version.split_once(':').unwrap_or(("0", version));
        is_made_of(self.name, "+-.")
            && is_made_of(self.architecture, "-")
            && is_made_of(rest, "+-.~")
            && rest.starts_with(|c: char| c.is_ascii_digit())
            && epoch.parse::<u32>().is_ok()
            && !epoch.starts_with('+')
    }
}

/// What a `.deb` says about itself.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Read {
    /// With the fields of one package that [`package`](Read::package) can read.
    Clear(String),
    Unclear,
    TooSlow,
}

impl Read {
    pub fn package(&self) -> Option<Package<'_>> {
        match self {
            Self::Clear(text) => Package::read(text),
            _ => None,
        }
    }
}

/// Runs `dpkg-deb`, which only prints what is in the file, as a tar archive. A `.deb` is compressed,
/// and reading that ourselves would need several more crates. With `--field` it would first write a
/// folder in `/tmp`, and run `tar` and `rm`.
pub(crate) fn read(root: &Path, file: &Path, stop: &AtomicBool) -> Read {
    // An absolute path can't be read as an option.
    if !file.is_absolute() {
        return Read::Unclear;
    }
    let words = ["--ctrl-tarfile".as_ref(), file.as_os_str()];
    let dpkg_deb = root.join("usr/bin/dpkg-deb");
    let archive = match run::output(&dpkg_deb, &words, Duration::from_secs(3), stop) {
        run::Output::Whole(archive) => archive,
        run::Output::Failed(_) | run::Output::Unclear => return Read::Unclear,
        run::Output::TooSlow => return Read::TooSlow,
    };
    let text = control(&archive).and_then(|text| String::from_utf8(text.to_vec()).ok());
    let is_clear = |text: &String| {
        let once = |name: &str| text.lines().filter(|line| line.starts_with(name)).count() == 1;
        ["Package:", "Version:", "Architecture:"]
            .into_iter()
            .all(once)
            && Package::read(text).is_some_and(|package| package.is_clear())
    };
    text.filter(is_clear).map_or(Read::Unclear, Read::Clear)
}

/// The file `control` in a tar archive. `None` if there isn't exactly one.
fn control(mut archive: &[u8]) -> Option<&[u8]> {
    const BLOCK: usize = 512;
    let mut found = None;
    while let Some((head, rest)) = archive.split_at_checked(BLOCK) {
        // The end is empty blocks.
        if head.iter().all(|byte| *byte == 0) {
            break;
        }
        let text = |from: usize, to: usize| {
            let text = head[from..to].split(|byte| *byte == 0).next();
            std::str::from_utf8(text.unwrap_or_default()).ok()
        };
        let size = usize::from_str_radix(text(124, 136)?.trim(), 8).ok()?;
        let (inside, _) = rest.split_at_checked(size)?;
        let is_file = matches!(head[156], b'0' | 0);
        if is_file && matches!(text(0, 100), Some("./control" | "control")) {
            if found.is_some() {
                return None;
            }
            found = Some(inside);
        }
        archive = rest.get(size.next_multiple_of(BLOCK)..).unwrap_or_default();
    }
    found
}

/// Which version is newer, by the rules in `man deb-version`.
pub(crate) fn compare(one: &str, other: &str) -> Ordering {
    let parts = |version: &'_ str| -> (u32, String, String) {
        let (epoch, rest) = version.split_once(':').unwrap_or(("0", version));
        let (upstream, revision) = rest.rsplit_once('-').unwrap_or((rest, "0"));
        (
            epoch.parse().unwrap_or(0),
            upstream.to_owned(),
            revision.to_owned(),
        )
    };
    let (one, other) = (parts(one), parts(other));
    let by_epoch = one.0.cmp(&other.0);
    let by_upstream = || compare_part(&one.1, &other.1);
    by_epoch
        .then_with(by_upstream)
        .then_with(|| compare_part(&one.2, &other.2))
}

/// In turns: what isn't a number, letter by letter, then a number.
fn compare_part(mut one: &str, mut other: &str) -> Ordering {
    // `~` comes before the end, the end before letters, and letters before all else.
    let rank = |letter: Option<char>| match letter {
        Some('~') => (0, '~'),
        None => (1, ' '),
        Some(letter) if letter.is_ascii_alphabetic() => (2, letter),
        Some(letter) => (3, letter),
    };
    let split = |text: &'_ str, is_digit: bool| -> usize {
        let is_other = |c: char| c.is_ascii_digit() != is_digit;
        text.find(is_other).unwrap_or(text.len())
    };
    while !one.is_empty() || !other.is_empty() {
        let (word, rest) = one.split_at(split(one, false));
        let (other_word, other_rest) = other.split_at(split(other, false));
        for i in 0..word.len().max(other_word.len()) {
            let letters = (word.chars().nth(i), other_word.chars().nth(i));
            match rank(letters.0).cmp(&rank(letters.1)) {
                Ordering::Equal => {}
                different => return different,
            }
        }
        let (number, rest) = rest.split_at(split(rest, true));
        let (other_number, other_rest) = other_rest.split_at(split(other_rest, true));
        // Without parsing, as they can be longer than any type.
        let number = number.trim_start_matches('0');
        let other_number = other_number.trim_start_matches('0');
        let by_length = number.len().cmp(&other_number.len());
        match by_length.then_with(|| number.cmp(other_number)) {
            Ordering::Equal => (one, other) = (rest, other_rest),
            different => return different,
        }
    }
    Ordering::Equal
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    /// Each is older than the next.
    const VERSIONS: [&str; 22] = [
        "0",
        "0.9",
        "0.10~~",
        "0.10~~a",
        "0.10~",
        "0.10",
        "1.0~rc1-9",
        "1.0~rc1+b1-1",
        "1.0",
        "1.0-1~bpo1",
        "1.0-1",
        "1.0-1ubuntu1",
        "1.0-1+b1",
        "1.0-2",
        "1.0-10",
        "1.0a",
        "1.0+git",
        "1.0.1",
        "1.00000000000000000000002",
        "20261228",
        "99999999999999999999999",
        "1:0.1",
    ];

    #[test]
    fn versions_are_in_the_order_of_debian() {
        for (i, one) in VERSIONS.iter().enumerate() {
            for (j, other) in VERSIONS.iter().enumerate() {
                assert_eq!(compare(one, other), i.cmp(&j), "{one} {other}");
            }
        }
        for (one, other) in [
            ("3.5.11", "3.5.11-0"),
            ("0:1.0", "1.0"),
            ("1.01", "1.1"),
            ("1.0-", "1.0"),
        ] {
            assert_eq!(compare(one, other), Ordering::Equal, "{one} {other}");
        }
    }

    /// Where there is a dpkg, it has to agree.
    #[test]
    fn dpkg_agrees() {
        for pair in VERSIONS.windows(2) {
            let words = ["--compare-versions", pair[0], "lt", pair[1]];
            let Ok(status) = Command::new("dpkg").args(words).status() else {
                eprintln!("skipped: no dpkg");
                return;
            };
            assert!(status.success(), "{pair:?}");
        }
    }

    #[test]
    fn only_clear_fields_count() {
        let is_clear = |name, version, architecture| {
            Package {
                name,
                version,
                architecture,
            }
            .is_clear()
        };
        assert!(is_clear(
            "lib-a+1.0",
            "1:1.0~rc1+b-1ubuntu1",
            "kfreebsd-amd64"
        ));
        for (name, version) in [
            ("", "1"),
            ("a b", "1"),
            ("a\u{1b}[31m", "1"),
            ("a", ""),
            ("a", "v1"),
            ("a", "1\u{1b}[31m"),
            ("a", "1 2"),
            ("a", "x:1"),
            ("a", "+1:1"),
            ("a", "1:2:3"),
        ] {
            assert!(!is_clear(name, version, "all"), "{name:?} {version:?}");
        }
        assert!(!is_clear("a", "1", "") && !is_clear("a", &"1".repeat(101), "all"));
    }
}
