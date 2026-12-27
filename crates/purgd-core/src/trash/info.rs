//! The `.trashinfo` files, which say where an item was.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};

pub const SUFFIX: &[u8] = b".trashinfo";

pub fn name(item: &OsStr) -> OsString {
    OsString::from_vec([item.as_bytes(), SUFFIX].concat())
}

/// `name`, `name.2`, `name.3` and so on, short enough that the suffix fits too.
pub fn free_name(name: &OsStr, number: u32) -> OsString {
    let end = if number == 1 {
        String::new()
    } else {
        format!(".{number}")
    };
    let name = name.as_bytes();
    let length = name.len().min(255 - SUFFIX.len() - end.len());
    OsString::from_vec([&name[..length], end.as_bytes()].concat())
}

pub fn write(path: &Path, date: &str) -> Vec<u8> {
    let mut text = "[Trash Info]\nPath=".to_owned();
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~/".contains(&byte) {
            text.push(byte.into());
        } else {
            text.push_str(&format!("%{byte:02X}"));
        }
    }
    text.push_str(&format!("\nDeletionDate={date}\n"));
    text.into_bytes()
}

/// The path and the date. Only full paths without `..` are used.
pub fn read(text: &[u8]) -> (Option<PathBuf>, Option<String>) {
    let mut lines = text.split(|&byte| byte == b'\n');
    if lines.next() != Some(b"[Trash Info]") {
        return (None, None);
    }
    let value = |key: &[u8]| lines.clone().find_map(|line| line.strip_prefix(key));
    let path = value(b"Path=").and_then(decode).map(PathBuf::from);
    let is_plain = |path: &PathBuf| {
        path.is_absolute() && !path.components().any(|c| c == Component::ParentDir)
    };
    let date = value(b"DeletionDate=").map(|date| String::from_utf8_lossy(date).into_owned());
    (path.filter(is_plain), date)
}

fn decode(text: &[u8]) -> Option<OsString> {
    let mut result = Vec::with_capacity(text.len());
    let mut rest = text;
    while let [first, tail @ ..] = rest {
        rest = tail;
        result.push(if *first == b'%' {
            let (code, tail) = tail.split_at_checked(2)?;
            rest = tail;
            u8::from_str_radix(str::from_utf8(code).ok()?, 16).ok()?
        } else {
            *first
        });
    }
    Some(OsString::from_vec(result))
}
