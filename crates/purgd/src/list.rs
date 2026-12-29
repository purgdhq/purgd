//! The list of what can go, which `scan` and `clean` share: its keys, and what they do.

mod entry;
mod moving;
mod page;
mod table;

use std::collections::HashSet;
use std::path::PathBuf;

use purgd_core::catalog::Clean;
use purgd_core::clean::Plan;
use purgd_core::engine::{Details, Engine, Failure, Found, Group, Item, Reason, Report};

use self::entry::{Entry, Tick};
pub use self::moving::{as_json, reason};
use crate::explain::comparing;
use crate::keys::Key;
use crate::screen::picture::turn;
use crate::screen::{Line, Screen, Span, plain};

pub struct List<'v> {
    found: &'v Found<'v>,
    report: &'v Report<'v>,
    /// Above the list. A low window only has the first two lines.
    head: Vec<Line>,
    /// Between the list and the keys, until something moves.
    note: Option<Line>,
    entries: Vec<Entry>,
    /// The names are paths in a folder, so what they are has its own column.
    is_folder: bool,
    /// Among the rows.
    at: usize,
    button: usize,
    view: View<'v>,
    /// Those that the user looked at just now.
    opened: HashSet<usize>,
    /// Of what is ticked, once that was checked.
    plan: Option<Plan>,
    /// What the user named and can't go.
    left: Vec<(PathBuf, Reason)>,
    /// If so, the second line of the head says that it can be scanned again.
    is_plan: bool,
}

enum View<'v> {
    List,
    Card(Result<Details<'v>, Failure>),
    Question,
}

/// How the user left the list.
pub enum End {
    Left,
    ScanAgain,
    /// Whether everything that was ticked moved.
    Cleaned(bool),
}

enum Press {
    Leave,
    ScanAgain,
    /// This is a possible copy, and comparing takes a while.
    Compare(usize),
    Check,
    Move,
}

impl<'v> List<'v> {
    pub fn new(
        found: &'v Found<'v>,
        report: &'v Report<'v>,
        items: &[usize],
        ticked: &HashSet<usize>,
        is_folder: bool,
    ) -> Self {
        let items = items.iter();
        let entries = items.map(|item| Entry::new(*item, ticked.contains(item), found, report));
        Self {
            found,
            report,
            head: Vec::new(),
            note: None,
            entries: entries.collect(),
            is_folder,
            at: 0,
            button: 0,
            view: View::List,
            opened: HashSet::new(),
            plan: None,
            left: Vec::new(),
            is_plan: false,
        }
    }

    pub fn below(self, head: Vec<Line>) -> Self {
        Self { head, ..self }
    }

    pub fn with(self, note: Option<Line>, left: Vec<(PathBuf, Reason)>) -> Self {
        Self { note, left, ..self }
    }

    pub fn for_plan(self) -> Self {
        Self {
            is_plan: true,
            ..self
        }
    }

    fn item(&self, entry: &Entry) -> &'v Item<'v> {
        &self.report.items[entry.item]
    }

    /// Each with the number of its entry, and of its piece.
    fn rows(&self) -> Vec<(usize, Option<usize>)> {
        let rows = self.entries.iter().enumerate().flat_map(|(i, entry)| {
            let pieces = if entry.is_open { entry.pieces.len() } else { 0 };
            let pieces = (0..pieces).map(move |piece| (i, Some(piece)));
            [(i, None)].into_iter().chain(pieces)
        });
        rows.collect()
    }

    fn here(&self) -> (usize, Option<usize>) {
        self.rows()[self.at]
    }

    /// Safety rule 3. Some items have to be opened first, and some never go.
    fn may_tick(&self, entry: &Entry, piece: Option<usize>) -> bool {
        let item = self.item(entry);
        if item.group == Group::Yours {
            return piece.is_some_and(|piece| entry.pieces[piece].cannot_move().is_none());
        }
        let is_enough = || {
            let ticked = [entry.item].into();
            let confirmed = self.report.confirmed_by_tick(&ticked, &self.opened);
            confirmed.contains(&entry.item)
        };
        item.finding.clean == Some(Clean::Trash) && (item.group == Group::Safe || is_enough())
    }

    pub fn is_ticked(&self) -> bool {
        self.entries.iter().any(|entry| entry.tick() != Tick::None)
    }

    /// Until the user leaves or everything moved. If `is_asked`, it starts with the question.
    pub fn open(
        &mut self,
        is_asked: bool,
        engine: &Engine,
        screen: &mut Screen,
    ) -> Result<End, Failure> {
        let mut press = is_asked.then_some(Press::Check);
        loop {
            let next = match press.take() {
                Some(press) => Some(press),
                None => screen.pick(self, &Self::picture, &Self::press),
            };
            match next {
                None | Some(Press::Leave) => return Ok(End::Left),
                Some(Press::ScanAgain) => return Ok(End::ScanAgain),
                Some(Press::Compare(item)) => self.compare(item, engine, screen),
                Some(Press::Check) => self.check(engine, screen)?,
                Some(Press::Move) => {
                    return Ok(End::Cleaned(self.clean(engine, screen)?));
                }
            }
            if screen.is_stopped {
                return Ok(End::Left);
            }
        }
    }

    fn press(&mut self, key: Key) -> Option<Press> {
        if !matches!(self.view, View::Question) {
            // It was about what was ticked before.
            self.plan = None;
        }
        match (&self.view, key) {
            (_, Key::Char('q')) => return Some(Press::Leave),
            (View::List | View::Question, Key::Char('r')) => return Some(Press::ScanAgain),
            (View::List, Key::Escape) => return Some(Press::Leave),
            (View::List, Key::Char('c')) if self.is_ticked() => return Some(Press::Check),
            (View::List, _) => return self.press_in_list(key),
            (View::Card(Ok(_)), Key::Char(' ')) => {
                let (entry, _) = self.here();
                if self.may_tick(&self.entries[entry], None) {
                    self.entries[entry].turn();
                    self.view = View::List;
                }
            }
            (View::Card(_), Key::Escape | Key::Enter | Key::Left) => self.view = View::List,
            (View::Card(_), _) => {}
            (View::Question, Key::Up | Key::Down) => {
                self.view = View::List;
                self.go(key);
            }
            (View::Question, Key::Escape) => self.view = View::List,
            (View::Question, _) => match turn(&mut self.button, 2, key) {
                true if self.button == 0 => return Some(Press::Move),
                true => self.view = View::List,
                false => {}
            },
        }
        None
    }

    fn go(&mut self, key: Key) {
        self.at = match key {
            Key::Up => self.at.saturating_sub(1),
            _ => (self.at + 1).min(self.rows().len() - 1),
        };
    }

    fn press_in_list(&mut self, key: Key) -> Option<Press> {
        let (i, piece) = self.here();
        match key {
            Key::Up | Key::Down => self.go(key),
            Key::Right => self.entries[i].is_open = !self.entries[i].pieces.is_empty(),
            Key::Left => {
                self.entries[i].is_open = false;
                self.at = self.rows().iter().position(|row| *row == (i, None))?;
            }
            Key::Enter => return self.explain(i),
            Key::Char(' ') if !self.may_tick(&self.entries[i], piece) => {
                let entry = &mut self.entries[i];
                match (self.report.items[entry.item].group, piece) {
                    (Group::Yours, Some(_)) => {}
                    (Group::Yours, None) if !entry.pieces.is_empty() => entry.is_open = true,
                    _ => return self.explain(i),
                }
            }
            Key::Char(' ') => match piece {
                Some(piece) => self.entries[i].pieces[piece].is_on ^= true,
                None => self.entries[i].turn(),
            },
            _ => {}
        }
        None
    }

    fn explain(&mut self, entry: usize) -> Option<Press> {
        let item = self.entries[entry].item;
        if self.report.items[item].finding.may_be_copy_of.is_some() {
            return Some(Press::Compare(item));
        }
        let details = self.found.explain(&self.report.items[item], &|_| {});
        self.show_card(item, details);
        None
    }

    fn compare(&mut self, item: usize, engine: &Engine, screen: &mut Screen) {
        let (found, about) = (self.found, &self.report.items[item]);
        let details = comparing(engine, screen, about, |progress| {
            found.explain(about, progress)
        });
        self.show_card(item, details);
    }

    fn show_card(&mut self, item: usize, details: Result<Details<'v>, Failure>) {
        let about = &self.report.items[item];
        if details.is_ok() && about.group == Group::Review {
            self.opened.insert(item);
            // Only for the next time. Without it they look once more.
            let _ = self.found.review(about);
        }
        self.view = View::Card(details);
    }

    /// Plans what is ticked. The question is only there if some of that can go.
    pub fn check(&mut self, engine: &Engine, screen: &mut Screen) -> Result<(), Failure> {
        self.view = View::List;
        let list = &*self;
        let has_list = screen.can_ask || screen.has_room_for_more();
        let picture = |sign: Span, screen: &Screen| {
            let below = vec![Vec::new(), vec![sign, plain("  Checking what is in use")]];
            match has_list {
                true => list.page(None, below, screen),
                false => below,
            }
        };
        let plan = screen.during(&engine.stop, &picture, || Ok::<_, Failure>(list.plan()))?;
        let has_some = plan.ready().next().is_some();
        self.plan = Some(plan);
        self.button = 0;
        if has_some {
            self.view = View::Question;
        }
        Ok(())
    }

    fn plan(&self) -> Plan {
        let whole = self.entries.iter();
        let whole = whole.filter(|entry| entry.tick() == Tick::All);
        let whole: HashSet<_> = whole.map(|entry| entry.item).collect();
        let some = self.entries.iter();
        let some: Vec<_> = some.filter(|entry| entry.tick() == Tick::Some).collect();
        let ticked = some.iter().map(|entry| entry.item).chain(whole.clone());
        let confirmed = self
            .report
            .confirmed_by_tick(&ticked.collect(), &self.opened);
        let parts = some.iter().flat_map(|entry| {
            let pieces = entry.pieces.iter().filter(|piece| piece.is_on);
            let parts = pieces.flat_map(|piece| &piece.parts);
            parts.map(|part| (entry.item, part))
        });
        let parts: Vec<_> = parts.collect();
        self.found.plan_with_parts(&whole, &confirmed, &parts)
    }
}
