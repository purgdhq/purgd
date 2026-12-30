//! The rows of a list that the user moves in: a box, the size, the name and when.

use purgd_core::engine::Order;

use super::{Line, NAME, Screen, Span, bold, dim, plain};
use crate::text::{ago, shorten, size, width_of};

/// Where the names start.
pub const START: usize = 17;
/// Between a size and a name. The sign of an open folder is in the middle of it.
pub const GAP: &str = "   ";
/// Room for names, so that short ones don't bring the last column close.
const SHORTEST: usize = 28;
/// "Last changed ↓", which is wider than "12 months ago".
const AGE: usize = 14;

/// How wide the names and the times are. The same for every state of a list, so that nothing moves
/// to the side.
pub struct Columns {
    name: usize,
    age: usize,
}

/// Where a row is in a list whose folders open.
#[derive(Clone, Copy, Default)]
pub struct Place {
    /// How many folders of the list it is in.
    pub depth: usize,
    pub is_open: bool,
}

impl Columns {
    /// For names that are at most `widest`.
    pub fn new(widest: usize, screen: &Screen) -> Self {
        if screen.is_piped() {
            let name = widest.max(SHORTEST) + 2;
            return Self { name, age: AGE + 2 };
        }
        // A picture never uses the last column.
        let room = screen.width.saturating_sub(START + 1);
        let name = widest.clamp(SHORTEST, NAME) + 2;
        match name + AGE <= room {
            true => Self { name, age: AGE },
            false if room >= SHORTEST + AGE => Self {
                name: room - AGE,
                age: AGE,
            },
            false => Self { name: room, age: 0 },
        }
    }

    /// Also says how the list is sorted, if that can change.
    pub fn titles(&self, when: &str, order: Option<Order>) -> Line {
        let sign = |is_it: bool| if is_it { " ↓" } else { "" };
        let gap = format!("{:<3}", sign(order == Some(Order::Largest)));
        let item = match order {
            Some(Order::Safest) => "Item, safest first",
            // Without a column for it.
            Some(Order::Oldest) if self.age == 0 => "Item, oldest first",
            _ => "Item",
        };
        let when = match self.age {
            0 => String::new(),
            _ => format!("{when}{}", sign(order == Some(Order::Oldest))),
        };
        let start = plain(" ".repeat(6));
        let item = dim(item).left(self.name);
        vec![start, dim("Size").right(8), dim(gap), item, dim(when)]
    }

    pub fn row(
        &self,
        is_here: bool,
        mark: Span,
        bytes: u64,
        place: Place,
        name: &str,
        time: Option<i64>,
    ) -> Line {
        let room = self.name.saturating_sub(2);
        // In a narrow window the deepest ones stand no further in, so that their names have room.
        let depth = place.depth.min(room.saturating_sub(SHORTEST / 2) / 2);
        let mut guides = GAP.to_owned() + &"│ ".repeat(depth);
        if place.is_open {
            // Right before the name, where the guide of the folder around it would be.
            guides = guides.chars().take(GAP.len() + 2 * depth - 2).collect();
            guides += "▼ ";
        }
        let name = shorten(name, room - 2 * depth);
        let name = if place.is_open {
            bold(name)
        } else {
            plain(name)
        };
        let age = time.map_or("unknown".to_owned(), ago);
        let age = if self.age > 0 { age } else { String::new() };
        vec![
            bold(if is_here { " › " } else { "   " }),
            mark.left(3),
            plain(size(bytes)).right(8),
            dim(guides),
            name.left(self.name - 2 * depth),
            dim(age).left(self.age),
        ]
    }
}

/// Below a list that has more than what is shown.
pub fn arrows(is_more_above: bool, is_more_below: bool) -> Line {
    let text = match (is_more_above, is_more_below) {
        (true, true) => "↑ ↓",
        (true, false) => "↑",
        (false, true) => "↓",
        (false, false) => return Vec::new(),
    };
    vec![plain(" ".repeat(START)), dim(text)]
}

impl Screen {
    /// Where nobody can move to a row to see more: with where it is, beside it or below.
    pub fn row_with_path(&self, mut row: Line, path: &str) -> Vec<Line> {
        let used: usize = row.iter().map(Span::width).sum();
        let room = match self.is_piped() {
            true => usize::MAX,
            false => self.width.saturating_sub(used + 3),
        };
        if room < SHORTEST / 2 {
            let path = shorten(path, self.width.saturating_sub(START + 1));
            return vec![row, vec![plain(" ".repeat(START)), dim(path)]];
        }
        row.push(dim(format!("  {}", shorten(path, room))));
        vec![row]
    }

    /// How many lines are left for a list, with so many `others` on the screen.
    pub fn room(&self, others: usize) -> usize {
        self.height.saturating_sub(1 + others).max(1)
    }

    /// The first of the rows that are shown, with the one `at` which the user is among them.
    pub fn first_row(&self, at: usize, rows: usize, room: usize) -> usize {
        at.saturating_sub(room / 2).min(rows.saturating_sub(room))
    }

    /// One line below a list about the row that the user is on: a path, and what is around it.
    /// Always one, so that nothing moves.
    pub fn about_row(&self, before: &str, path: &str, after: &str) -> Line {
        let room = self.width.saturating_sub(4);
        let around = plain(before).width() + plain(after).width();
        // If the rest leaves no room for a path, it goes first.
        let text = match room
            .checked_sub(around)
            .filter(|left| *left >= SHORTEST / 2)
        {
            Some(left) => format!("{before}{}{after}", shorten(path, left)),
            None => shorten(path, room),
        };
        vec![plain("   "), dim(text)]
    }

    /// Below a list: what the keys do, and last in green what the next one does.
    pub fn below_list(&self, keys: &str, step: Result<String, &str>) -> Vec<Line> {
        let mut lines = self.about_keys(keys);
        if self.is_tall() {
            lines.push(Vec::new());
        }
        lines.push(self.first_step(step));
        lines
    }

    /// Dim if there is nothing to do yet.
    fn first_step(&self, step: Result<String, &str>) -> Line {
        let bar = if self.is_fancy { "┃ " } else { "" };
        match step {
            Ok(text) => vec![super::next(format!("{bar}{text}"))],
            Err(text) => vec![dim(format!("   {text}"))],
        }
    }

    /// What the keys do. A key is never on another line than what it does.
    pub fn about_keys(&self, keys: &str) -> Vec<Line> {
        let room = self.width.saturating_sub(4);
        let mut lines: Vec<String> = Vec::new();
        for key in keys.split_inclusive(", ") {
            match lines.last_mut() {
                Some(line) if width_of(line) + width_of(key.trim_end()) <= room => {
                    line.push_str(key);
                }
                _ => lines.push(key.to_owned()),
            }
        }
        let lines = lines.into_iter();
        let lines = lines.map(|line| dim(format!("   {}", line.trim_end())));
        lines.map(|line| vec![line]).collect()
    }
}
