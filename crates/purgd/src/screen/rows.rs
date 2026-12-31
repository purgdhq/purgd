//! The rows of a list that the user moves in: a box, the size, the name and when.

use std::ops::Range;

use super::{Line, NAME, Screen, Style, bold, dim, here, plain, width_of_line};
use crate::screen::Span;
use crate::text::{shorten, shorten_name, shorten_start, size, width_of};

/// Where the names start.
pub const START: usize = 17;
/// Between a size and a name. The sign of a folder is in the middle of it.
pub const GAP: &str = "   ";
/// Room for names, so that short ones don't bring the last column close.
const SHORTEST: usize = 28;
/// "Last changed ↓", which is wider than "12 months ago".
pub const AGE: usize = 14;

/// How wide the names and the last column are. The same for every state of a list, so that nothing
/// moves to the side.
pub struct Columns {
    name: usize,
    last: usize,
}

/// Where a row is in a list whose folders open.
#[derive(Clone, Copy, Default)]
pub struct Place {
    /// How many folders of the list it is in.
    pub depth: usize,
    pub opens: bool,
    pub is_open: bool,
}

pub struct Row {
    /// The box, or nothing for what has none.
    pub mark: Span,
    pub bytes: u64,
    pub place: Place,
    pub name: String,
    pub last: String,
    /// It stays, so it is dim.
    pub is_kept: bool,
}

/// What a list is sorted by.
#[derive(Clone, Copy, PartialEq)]
pub enum Sorted {
    Size,
    Safety,
    /// The newest or the oldest first, for a window without a column for it.
    Time(&'static str),
    /// The same where the last column says something else.
    Unseen(&'static str),
}

/// The part of a list that is in the window.
pub struct Shown {
    pub rows: Range<usize>,
    all: usize,
}

impl Columns {
    /// For names that are at most `widest`, and texts in the last column that are at most `last`.
    pub fn new(widest: usize, last: usize, screen: &Screen) -> Self {
        if screen.is_piped() {
            let name = widest.max(SHORTEST) + 2;
            return Self {
                name,
                last: last + 2,
            };
        }
        let room = room_for_names(screen);
        let name = widest.clamp(SHORTEST, NAME) + 2;
        let both = room_for_both(screen);
        // What is wider than an age is also said elsewhere.
        let last = if both < SHORTEST + last { AGE } else { last };
        match name + last <= both {
            true => Self { name, last },
            false if both >= SHORTEST + last => Self {
                name: both - last,
                last,
            },
            false => Self {
                name: room,
                last: 0,
            },
        }
    }

    /// For texts in the last column that have to be there. If there is no room for both, the names
    /// get shorter, down to half of it.
    pub fn with_both(widest: usize, last: usize, screen: &Screen) -> Self {
        Self::with_names(room_for_both(screen) / 2, widest, last, screen)
    }

    /// The same for commands, which nobody can type if they aren't whole.
    pub fn with_commands(widest: usize, last: usize, screen: &Screen) -> Self {
        Self::with_names(least_beside_command(screen), widest, last, screen)
    }

    fn with_names(least: usize, widest: usize, last: usize, screen: &Screen) -> Self {
        if screen.is_piped() {
            return Self::new(widest, last, screen);
        }
        let both = room_for_both(screen);
        let name = widest.clamp(SHORTEST, NAME) + 2;
        let least = least.min(widest + 2);
        let name = name.min(both.saturating_sub(last).max(least));
        let last = last.min(both - name);
        Self { name, last }
    }

    /// As much of a text as the last column has room for.
    pub fn end_of(&self, text: &str) -> String {
        shorten_start(text, self.last)
    }

    pub fn has_room(&self, last: &str) -> bool {
        width_of(last) <= self.last
    }

    /// `item` is what the names are. Also says how the list is sorted.
    pub fn titles(&self, item: &str, last: &str, sorted: Sorted) -> Line {
        let has_time = self.last > 0;
        let sign = |is_it: bool| if is_it { " ↓" } else { "" };
        let gap = format!("{:<3}", sign(sorted == Sorted::Size));
        let item = match sorted {
            Sorted::Safety if item == "Item" => "Item, safest first".to_owned(),
            Sorted::Time(first) if !has_time => format!("{item}, {first}"),
            Sorted::Unseen(first) => format!("{item}, {first}"),
            _ => item.to_owned(),
        };
        let last = match self.last {
            0 => String::new(),
            _ => format!(
                "{last}{}",
                sign(has_time && matches!(sorted, Sorted::Time(_)))
            ),
        };
        let start = plain(" ".repeat(6));
        let item = dim(item).left(self.name);
        vec![start, dim("Size").right(8), dim(gap), item, dim(last)]
    }

    pub fn row(&self, is_here: bool, row: Row) -> Line {
        let Row { place, .. } = row;
        let room = self.name.saturating_sub(2);
        // In a narrow window the deepest ones stand no further in, so that their names have room.
        let depth = place.depth.min(room.saturating_sub(SHORTEST / 2) / 2);
        let mut guides = GAP.to_owned() + &"│ ".repeat(depth);
        let mut arrow = "";
        if place.opens {
            // Right before the name, where the guide of the folder around it would be.
            guides = guides.chars().take(GAP.len() + 2 * depth - 2).collect();
            arrow = if place.is_open { "▼ " } else { "▶ " };
        }
        let name = shorten_name(&row.name, room - 2 * depth);
        let name = if place.is_open {
            bold(name)
        } else {
            plain(name)
        };
        let last = shorten_name(&row.last, self.last);
        let mut line = vec![
            if is_here { here(" › ") } else { plain("   ") },
            row.mark.left(3),
            plain(size(row.bytes)).right(8),
            dim(guides),
            plain(arrow),
            name.left(self.name - 2 * depth),
            dim(last).left(self.last),
        ];
        if row.is_kept {
            line[1..].iter_mut().for_each(|span| span.0 = Style::Dim);
        }
        line
    }

    /// Where the arrows are.
    pub fn edge(&self) -> usize {
        START + self.name + if self.last > 0 { self.last + 2 } else { 0 }
    }
}

/// The arrows are two cells after the last column.
fn room_for_both(screen: &Screen) -> usize {
    room_for_names(screen).saturating_sub(2)
}

/// See [`Columns::with_commands`].
pub fn widest_command(screen: &Screen) -> usize {
    room_for_both(screen).saturating_sub(least_beside_command(screen))
}

fn least_beside_command(screen: &Screen) -> usize {
    (room_for_both(screen) / 3).max(SHORTEST / 2)
}

/// A picture never uses the last column, and the one before it is for the arrows.
pub fn room_for_names(screen: &Screen) -> usize {
    screen.width.saturating_sub(START + 2)
}

impl Shown {
    pub fn new(rows: Range<usize>, all: usize) -> Self {
        Self { rows, all }
    }

    pub fn has_end(&self) -> bool {
        self.rows.end == self.all
    }

    /// ↑ beside the first of these `lines` if there is more above, and ↓ beside the last one if
    /// there is more below. The row that the user is on is as wide as the arrows go.
    pub fn with_arrows(&self, mut lines: Vec<Line>, edge: usize) -> Vec<Line> {
        let (is_more_above, is_more_below) = (self.rows.start > 0, !self.has_end());
        let last = lines.len().saturating_sub(1);
        let mut add = |at: usize, sign: &str| {
            if let Some(line) = lines.get_mut(at) {
                let space = edge.saturating_sub(width_of_line(line));
                line.push(dim(" ".repeat(space) + sign));
            }
        };
        match last {
            0 if is_more_above && is_more_below => add(0, "↕"),
            _ => {
                if is_more_above {
                    add(0, "↑");
                }
                if is_more_below {
                    add(last, "↓");
                }
            }
        }
        for line in &mut lines {
            if matches!(line.first(), Some(Span(Style::Here, _))) {
                line.push(plain(
                    " ".repeat((edge + 1).saturating_sub(width_of_line(line))),
                ));
            }
        }
        lines
    }
}

impl Screen {
    /// Where nobody can move to a row to see more: with where it is, beside it or below.
    pub fn row_with_path(&self, mut row: Line, path: &str) -> Vec<Line> {
        let room = match self.is_piped() {
            true => usize::MAX,
            false => self.width.saturating_sub(width_of_line(&row) + 3),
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

    /// Of `all` rows those that are shown, with the one `at` which the user is among them.
    pub fn shown(&self, at: usize, all: usize, others: usize) -> Shown {
        let room = self.room(others);
        let first = at.saturating_sub(room / 2).min(all.saturating_sub(room));
        Shown::new(first..all.min(first + room), all)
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

    /// Below a list: what the keys do, and last in green what the next one does. Without a `step`
    /// its line is empty, so that nothing moves once there is one.
    pub fn below_list(&self, keys: &str, step: Option<String>) -> Vec<Line> {
        let mut lines = self.about_keys(keys);
        if self.is_tall() {
            lines.push(Vec::new());
        }
        let bar = if self.is_fancy { "┃ " } else { "" };
        let step = step.map(|text| vec![super::next(format!("{bar}{text}"))]);
        lines.push(step.unwrap_or_default());
        lines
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Output;

    #[test]
    fn the_arrows_have_room_at_every_width() {
        for columns in 40..=120 {
            let screen = Screen::new(Box::new(Output::default()), columns, true);
            for (widest, last) in (1..60).flat_map(|name| [(name, AGE), (name, 21), (name, 70)]) {
                let widths = Columns::new(widest, last, &screen);
                let row = Row {
                    mark: plain("[ ]"),
                    bytes: 1,
                    place: Place::default(),
                    name: "n".repeat(widest),
                    last: "p".repeat(last),
                    is_kept: false,
                };
                let row = widths.row(false, row);
                let rows = Shown::new(1..3, 4).with_arrows(vec![row.clone(), row], widths.edge());
                for (row, arrow) in rows.iter().zip(['↑', '↓']) {
                    let width = width_of_line(row);
                    assert!(row.last().unwrap().1.ends_with(arrow));
                    // A picture never uses the last column.
                    assert!(
                        width < screen.width,
                        "{width} at {columns}: {widest}, {last}"
                    );
                    assert_eq!(width, widths.edge() + 1);
                }
            }
        }
    }
}
