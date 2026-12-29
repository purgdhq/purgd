//! Asks before anything is deleted for good, with all that would be.

use std::collections::HashMap;

use purgd_core::engine::Trashed;

use super::list::sum;
use crate::keys::Key;
use crate::moves::Row;
use crate::screen::picture::turn;
use crate::screen::{Line, Screen, Style, plain, red};
use crate::text::size;

pub(super) struct Question {
    button: usize,
    /// After a no the list is there again.
    has_list: bool,
}

pub(super) enum Answer {
    Yes,
    No,
    Leave,
}

impl Question {
    pub(super) fn new(has_list: bool) -> Self {
        let button = 1;
        Self { button, has_list }
    }

    pub(super) fn press(&mut self, key: Key) -> Option<Answer> {
        match key {
            Key::Escape | Key::Char('n') => return Some(Answer::No),
            Key::Char('q') => return Some(Answer::Leave),
            _ if turn(&mut self.button, 2, key) => {
                let is_yes = self.button == 0;
                return Some(if is_yes { Answer::Yes } else { Answer::No });
            }
            _ => {}
        }
        None
    }

    /// Below the rows.
    pub(super) fn lines(&self, items: &[&Trashed], screen: &Screen) -> Vec<Line> {
        let question = [
            red(format!("Delete {} for good?", sum(items))),
            plain(" This can't be undone."),
        ];
        let bytes = size(items.iter().map(|item| item.bytes).sum());
        let delete = format!("Delete {bytes} for good");
        let buttons = [(Style::Danger, &*delete), (Style::Button, "Keep them")];
        let escape = if self.has_list {
            "goes back to the list"
        } else {
            "keeps them"
        };
        let mut lines = screen.with_buttons(&question, &buttons, self.button);
        lines.extend(screen.about_keys(&format!("Enter confirms, Esc {escape}")));
        lines
    }
}

/// Each with its exact path. Those from the same one only differ in the name that
/// `purgd trash delete` takes.
pub(super) fn rows(items: &[&Trashed], screen: &Screen) -> Vec<Row> {
    let mut number = HashMap::new();
    for item in items {
        *number.entry(&item.path).or_insert(0) += 1;
    }
    let rows = items.iter().map(|item| {
        let path = screen.tidy(&item.path);
        Row {
            bytes: item.bytes,
            name: match number[&item.path] {
                1 => path,
                _ => format!("{path}  {}", item.id),
            },
        }
    });
    rows.collect()
}
