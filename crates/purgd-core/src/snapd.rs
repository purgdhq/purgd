//! Asks snapd to remove an old version of a snap, and nothing else. It shows people the question for
//! the password itself.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use crate::failure::Failure;
use crate::run::{CANCELLED, NOT_ALLOWED};

const MOST_BYTES: u64 = 1_000_000;

pub(crate) struct Refused {
    pub why: Failure,
    /// Nobody entered the right password.
    pub is_final: bool,
}

/// Returns once it is gone, with the data of that version.
pub(crate) fn remove(socket: &Path, name: &str, revision: &str) -> Result<(), Refused> {
    let because = |text: &str| {
        let text = text.trim().trim_end_matches('.');
        let next = if text.is_empty() {
            String::new()
        } else {
            format!("{text}.")
        };
        Refused {
            why: Failure::new("snapd couldn't remove it.", next),
            is_final: false,
        }
    };
    let failed = |error: io::Error| because(&error.to_string());
    let body = json!({ "action": "remove", "revision": revision }).to_string();
    let answer = ask(socket, "POST", &format!("/v2/snaps/{name}"), &body).map_err(failed)?;
    let change = answer["change"].as_str();
    let is_number = |text: &&str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let Some(change) = change.filter(is_number) else {
        let result = &answer["result"];
        let refused = |error| Refused {
            why: Failure::new(error, ""),
            is_final: true,
        };
        return Err(match answer["status-code"].as_u64() {
            _ if result["kind"] == "auth-cancelled" => refused(CANCELLED),
            Some(401 | 403) => refused(NOT_ALLOWED),
            _ => because(result["message"].as_str().unwrap_or_default()),
        });
    };
    let path = format!("/v2/changes/{change}");
    loop {
        let answer = ask(socket, "GET", &path, "").map_err(failed)?;
        let result = &answer["result"];
        match (result["ready"].as_bool(), result["status"].as_str()) {
            (Some(false), _) => thread::sleep(Duration::from_millis(100)),
            (Some(true), Some("Done")) => return Ok(()),
            _ => return Err(because(result["err"].as_str().unwrap_or_default())),
        }
    }
}

/// In HTTP 1.0, snapd closes the connection after its answer.
fn ask(socket: &Path, method: &str, path: &str, body: &str) -> io::Result<Value> {
    let mut snapd = UnixStream::connect(socket)?;
    let length = body.len();
    write!(
        snapd,
        "{method} {path} HTTP/1.0\r\nHost: localhost\r\nX-Allow-Interaction: true\r\n\
         Content-Type: application/json\r\nContent-Length: {length}\r\n\r\n{body}"
    )?;
    let mut answer = String::new();
    snapd.take(MOST_BYTES).read_to_string(&mut answer)?;
    let (_, body) = answer.split_once("\r\n\r\n").unwrap_or_default();
    Ok(serde_json::from_str(body)?)
}
