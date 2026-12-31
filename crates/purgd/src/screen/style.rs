//! Pieces of a line, each in one of the terminal's own colours.

use crate::text::{shorten, width_of};

#[derive(Clone)]
pub struct Span(pub Style, pub String);

pub type Line = Vec<Span>;

/// Without the spaces that `paint` puts around a label.
pub fn width_of_line(line: &[Span]) -> usize {
    line.iter().map(Span::width).sum()
}

macro_rules! styles {
    ($($style:ident $code:literal $($name:ident)?,)*) => {
        /// One of the terminal's own colours, so that purgd follows the user's theme.
        #[derive(Clone, Copy)]
        pub enum Style {
            $($style,)*
        }

        impl Style {
            pub(super) fn code(self) -> &'static str {
                match self {
                    $(Self::$style => $code,)*
                }
            }
        }

        $($(pub fn $name(text: impl Into<String>) -> Span {
            Span(Style::$style, text.into())
        })?)*
    };
}

// A line that starts with Here is the row that the user is on, and all of it gets the shade. Labels
// are headings. Hints are green for a next step, yellow for what needs a look first, and red for
// mistakes and what can't be undone. The last two are for the button that Enter presses.
styles! {
    Plain "" plain, Bold "1" bold, Dim "2" dim, Green "32" green, Yellow "33" yellow,
    Red "31" red, Here "1" here, Next "1;32" next, Look "1;33" look_first, Alarm "1;31" alarm,
    Label "1;7" label, Button "1;7", Danger "1;7;31",
}

impl Span {
    pub fn width(&self) -> usize {
        width_of(&self.1)
    }

    /// Fills up with spaces, or shortens in the middle.
    pub fn left(self, width: usize) -> Self {
        let text = shorten(&self.1, width);
        let space = " ".repeat(width - width_of(&text));
        Self(self.0, text + &space)
    }

    /// All lists on a screen share this column. `lay_out` makes it as wide as its widest text.
    pub fn tab(self, most: usize) -> Self {
        Self(self.0, shorten(&self.1, most) + "\t")
    }

    pub fn right(self, width: usize) -> Self {
        let space = " ".repeat(width.saturating_sub(width_of(&self.1)));
        Self(self.0, space + &self.1).left(width)
    }
}

pub fn bar(part: u64, whole: u64, cells: usize) -> [Span; 2] {
    let full = (part as f64 / whole.max(1) as f64 * cells as f64).round() as usize;
    let full = full.clamp(usize::from(part > 0), cells);
    [green("━".repeat(full)), dim("─".repeat(cells - full))]
}
