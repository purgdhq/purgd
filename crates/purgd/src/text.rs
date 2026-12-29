//! Text for the terminal: how wide it is, how it is shortened, and numbers in words.

use std::time::SystemTime;

use purgd_core::walker::DAY;

pub fn size(bytes: u64) -> String {
    let mut value = bytes as f64 / 1000.0;
    let mut units = ["kB", "MB", "GB", "TB"].into_iter();
    let mut unit = units.next().unwrap_or_default();
    // Rounded up it would be a number with four digits.
    while value >= 999.5 {
        let Some(next) = units.next() else { break };
        (value, unit) = (value / 1000.0, next);
    }
    let digits = usize::from(matches!(unit, "GB" | "TB") && value < 99.95);
    format!("{value:.digits$} {unit}")
}

/// At `most` so many, then how many more there are. `and` stands before the last.
pub fn names(all: &[String], most: usize, and: &str) -> String {
    let mut texts = all.iter().take(most).cloned().collect::<Vec<_>>();
    if all.len() > most {
        texts.push(format!("{} more", all.len() - most));
    }
    let last = texts.pop().unwrap_or_default();
    match texts.is_empty() {
        true => last,
        false => format!("{}{and}{last}", texts.join(", ")),
    }
}

pub fn count(number: usize, what: &str) -> String {
    let end = if number == 1 { "" } else { "s" };
    format!("{number} {what}{end}")
}

pub fn ago(time: i64) -> String {
    let now = SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default();
    match (now.as_secs() as i64 - time) / DAY {
        ..=0 => "today".to_owned(),
        1 => "yesterday".to_owned(),
        days @ 2..=6 => format!("{days} days ago"),
        7..=13 => "last week".to_owned(),
        days @ 14..=59 => format!("{} weeks ago", days / 7),
        days @ 60..=729 => format!("{} months ago", days / 30),
        days => format!("{} years ago", days / 365),
    }
}

/// For what is at most a day old.
pub fn since(seconds: i64) -> String {
    match seconds / 60 {
        ..=0 => "just now".to_owned(),
        minutes @ 1..=59 => format!("{} ago", count(minutes as usize, "minute")),
        minutes => format!("{} ago", count(minutes as usize / 60, "hour")),
    }
}

/// At the end, for sentences.
pub fn cut(text: &str, width: usize) -> String {
    let text = printable(text);
    if width_of(&text) <= width {
        return text;
    }
    let dots = if width > 0 { "…" } else { "" };
    let start = take(text.chars(), width.saturating_sub(1));
    start.trim_end().to_owned() + dots
}

/// In the middle, as the end of a path says the most.
pub fn shorten(text: &str, width: usize) -> String {
    let text = printable(text);
    if width_of(&text) <= width {
        return text;
    }
    if let Some(path) = shorten_path(&text, width) {
        return path;
    }
    let room = width.saturating_sub(1);
    let start = take(text.chars(), room / 2);
    let end = take(text.chars().rev(), room - width_of(&start));
    let end: String = end.chars().rev().collect();
    let dots = if width > 0 { "…" } else { "" };
    format!("{start}{dots}{end}")
}

/// `None` if that isn't enough, or if it is no path.
fn shorten_path(text: &str, width: usize) -> Option<String> {
    let is_path = text.starts_with(['~', '/']);
    let parts: Vec<_> = text.split('/').collect();
    let paths = (2..parts.len()).rev().map(|kept| {
        let (start, end) = (&parts[..kept.div_ceil(2)], &parts[parts.len() - kept / 2..]);
        format!("{}/…/{}", start.join("/"), end.join("/"))
    });
    paths
        .into_iter()
        .find(|path| is_path && width_of(path) <= width)
}

/// All of a text that must not be shortened, whatever is in it.
pub fn split(text: &str, width: usize) -> Vec<String> {
    let text = printable(text);
    let (mut rest, mut lines) = (&*text, Vec::new());
    while !rest.is_empty() {
        // No character is wider than two.
        let line = take(rest.chars(), width.max(2));
        rest = &rest[line.len()..];
        lines.push(line);
    }
    lines
}

pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(line) if width_of(line) + 1 + width_of(word) <= width => {
                line.extend([" ", word]);
            }
            _ => lines.push(word.to_owned()),
        }
    }
    lines
}

fn take(chars: impl Iterator<Item = char>, width: usize) -> String {
    let mut used = 0;
    let fits = |c: &char| {
        used += char_width(*c);
        used <= width
    };
    chars.take_while(fits).collect()
}

pub fn width_of(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

/// Two for Chinese, Japanese, Korean and wide emoji, none for accents that go on the one before.
fn char_width(c: char) -> usize {
    match u32::from(c) {
        0x300..=0x36f | 0x200b..=0x200d | 0x20d0..=0x20ff | 0xfe00..=0xfe0f => 0,
        0x1100..=0x115f | 0x2e80..=0x303e | 0x3041..=0xa4cf | 0xac00..=0xd7a3 => 2,
        0xf900..=0xfaff | 0xfe30..=0xfe6f | 0xff00..=0xff60 | 0xffe0..=0xffe6 => 2,
        0x1f300..=0x1f64f | 0x1f680..=0x1f6ff | 0x1f900..=0x1faff | 0x20000..=0x3fffd => 2,
        0x1f7e0..=0x1f7eb | 0x2b1b..=0x2b1c | 0x2b50 | 0x2b55 => 2,
        // Between these are signs that are narrow, such as the ✓ of purgd.
        0x2614..=0x2615 | 0x2648..=0x2653 | 0x267f | 0x2693 | 0x26a1 | 0x26aa..=0x26ab => 2,
        0x26bd..=0x26be | 0x26c4..=0x26c5 | 0x26ce | 0x26d4 | 0x26ea | 0x26f2..=0x26f3 => 2,
        0x26f5 | 0x26fa | 0x26fd | 0x2705 | 0x270a..=0x270b | 0x2728 | 0x274c | 0x274e => 2,
        0x2753..=0x2755 | 0x2757 | 0x2795..=0x2797 | 0x27b0 | 0x27bf => 2,
        _ => 1,
    }
}

/// File names can have codes in them that change what the terminal does or shows.
pub fn printable(text: &str) -> String {
    text.replace(is_code, "?")
}

pub fn is_code(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}
