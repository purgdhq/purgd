//! The background of the terminal, to shade the row that the user is on. Nothing waits for the
//! answer, as some terminals give none.

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use std::{env, str};

/// For the background, then for the type of terminal. Nearly all answer the second one, so nothing
/// else comes after that.
const QUESTION: &str = "\x1b]11;?\x07\x1b[c";
/// Also over a slow connection.
const MOST_WAIT: Duration = Duration::from_secs(1);
/// How much lighter or darker the shade is, of 255.
const STEP: u32 = 25;

struct Asked {
    at: Instant,
    is_answered: bool,
    shade: Option<u8>,
}

static ASKED: Mutex<Option<Asked>> = Mutex::new(None);

fn asked() -> MutexGuard<'static, Option<Asked>> {
    ASKED.lock().unwrap_or_else(|error| error.into_inner())
}

/// Only the first time.
pub(super) fn ask() {
    // A signal that ends purgd comes before the question, or takes the answer.
    let _taken = super::taken();
    let mut asked = asked();
    // The console of Linux has no answer, and older ones would show the question.
    if asked.is_none() && env::var_os("TERM").is_some_and(|term| term != "linux") {
        *asked = Some(Asked {
            at: Instant::now(),
            is_answered: false,
            shade: None,
        });
        // Not held while the terminal may take no output.
        drop(asked);
        super::write(QUESTION);
    }
}

/// How long the answer can still take. `None` if nothing is to come.
pub(super) fn left() -> Option<Duration> {
    let asked = asked();
    let asked = asked.as_ref().filter(|asked| !asked.is_answered)?;
    MOST_WAIT.checked_sub(asked.at.elapsed())
}

pub(super) fn set(answer: &[u8]) {
    if let Some(asked) = &mut *asked() {
        asked.shade = shade_of(answer).or(asked.shade);
    }
}

pub(super) fn end() {
    if let Some(asked) = &mut *asked() {
        asked.is_answered = true;
    }
}

/// One of the 256 colours. `None` as long as the background isn't known.
pub fn shade() -> Option<u8> {
    asked().as_ref()?.shade
}

/// A grey near this background, such as `11;rgb:1e1e/1e1e/1e1e`.
fn shade_of(answer: &[u8]) -> Option<u8> {
    let (_, colour) = str::from_utf8(answer.strip_prefix(b"11;rgb")?)
        .ok()?
        .split_once(':')?;
    let mut parts = colour.split('/').map(|part| {
        let most = 16_u32
            .checked_pow(part.len().try_into().ok()?)?
            .checked_sub(1)?;
        (u32::from_str_radix(part, 16).ok()? * 255).checked_div(most)
    });
    let mut next = || parts.next()?;
    let (red, green, blue) = (next()?, next()?, next()?);
    let light = (red * 299 + green * 587 + blue * 114) / 1000;
    let grey = if light < 128 {
        light + STEP
    } else {
        light - STEP
    };
    // The greys are 232 to 255, from 8 to 238.
    Some(232 + (grey.saturating_sub(3) / 10).min(23) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shade_is_near_the_background() {
        for (answer, shade) in [
            ("11;rgb:0000/0000/0000", Some(234)),
            ("11;rgb:0b/0d/0f", Some(235)),
            ("11;rgba:1e1e/1e1e/1e1e/ffff", Some(237)),
            ("11;rgb:ffff/ffff/ffff", Some(254)),
            ("11;rgb:fdfd/f6f6/e3e3", Some(253)),
            ("11;rgb:f/f/f", Some(254)),
            ("11;rgb:0000/0000", None),
            ("11;rgb://", None),
            ("11;rgb:fffffffff/0/0", None),
            ("10;rgb:0000/0000/0000", None),
            ("11;?", None),
        ] {
            assert_eq!(shade_of(answer.as_bytes()), shade, "{answer}");
        }
    }
}
