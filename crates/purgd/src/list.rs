//! The list of what takes space, which `scan` and `clean` share: its keys, and what they do.

mod moving;
mod page;
mod table;
mod tree;

use std::collections::HashSet;
use std::mem;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use purgd_core::clean::Plan;
use purgd_core::engine::{Details, Engine, Failure, Found, Group, Order, Reason, Report};

use self::moving::{Answer, Going};
pub use self::moving::{as_json, reason};
use self::table::Rest;
use self::tree::{Tree, What};
use crate::Outcome;
use crate::explain::comparing;
use crate::keys::Key;
use crate::scan::{end_if_stopped, in_progress};
use crate::screen::picture::turn;
use crate::screen::{Line, Screen, Span, dim};
use crate::text::count;

pub struct List<'v> {
    tree: Tree<'v>,
    /// Above the list. Only the first two lines stay when the list goes.
    head: Vec<Line>,
    /// How much is in the Trash, if this comes from a scan.
    trash: Option<Line>,
    /// The names are paths in a folder, so what they are is in the line below the list.
    is_folder: bool,
    /// What the names are.
    title: &'static str,
    /// What has no row. Not if the user named the items.
    rest: Option<Rest>,
    order: Order,
    /// Among the rows.
    at: usize,
    view: View,
    /// What was ticked and can't go, until the next key.
    refused: Vec<(PathBuf, Reason)>,
    /// Why a key did nothing, until the next one.
    notice: Option<&'static str>,
    /// What the user named and can't go.
    left: Vec<(PathBuf, Reason)>,
    /// If so, the second line of the head says that it can be scanned again.
    is_plan: bool,
    /// What needs a look is ticked too, only for the question that this starts with.
    is_for_all: bool,
    /// Without them, it is only to look at.
    has_boxes: bool,
    /// Whether it says after a clean that there are duplicates.
    hints_duplicates: bool,
}

enum View {
    List,
    Card(Result<Details, Failure>),
    Question(Going),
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
    Sort,
    /// These can take a while.
    Explain,
    Open,
    Check,
    Move,
    /// The same without what needs a look.
    MoveSafe,
}

impl<'v> List<'v> {
    /// `items` are those of a choice, with the ones that start `ticked`.
    pub fn new(
        found: &'v Found<'v>,
        report: &'v Report<'v>,
        items: &[usize],
        ticked: &HashSet<usize>,
        is_folder: bool,
    ) -> Self {
        let tree = Tree::new(found, report, items, ticked);
        Self::of(tree, "Item", is_folder, Order::Safest)
    }

    /// Of the files that the user has more than once. Nothing starts ticked.
    pub fn of_duplicates(found: &'v Found<'v>, report: &'v Report<'v>) -> Self {
        let tree = Tree::of_duplicates(found, report);
        let mut list = Self::of(tree, "File, and where it is", false, Order::Largest);
        list.turn_open(list.here(), true);
        list
    }

    fn of(tree: Tree<'v>, title: &'static str, is_folder: bool, order: Order) -> Self {
        let mut list = Self {
            tree,
            head: Vec::new(),
            trash: None,
            is_folder,
            title,
            rest: None,
            order,
            at: 0,
            view: View::List,
            refused: Vec::new(),
            notice: None,
            left: Vec::new(),
            is_plan: false,
            is_for_all: false,
            has_boxes: true,
            hints_duplicates: false,
        };
        list.sort(order);
        list
    }

    pub fn below(self, head: Vec<Line>) -> Self {
        Self { head, ..self }
    }

    pub fn with_trash(self, trash: Option<Line>) -> Self {
        Self { trash, ..self }
    }

    /// Says how much has no row.
    pub fn with_rest(self) -> Self {
        let rest = Rest::of(self.tree.report);
        Self { rest, ..self }
    }

    pub fn without_boxes(self) -> Self {
        let has_boxes = false;
        Self { has_boxes, ..self }
    }

    /// Also what is in use, and where the duplicates are.
    pub fn with_groups(mut self) -> Self {
        self.tree.add_groups();
        self
    }

    pub fn is_empty(&self) -> bool {
        self.tree.rows().is_empty()
    }

    pub fn hinting_duplicates(self) -> Self {
        let hints_duplicates = true;
        Self {
            hints_duplicates,
            ..self
        }
    }

    pub fn with_left(self, left: Vec<(PathBuf, Reason)>) -> Self {
        Self { left, ..self }
    }

    pub fn titled(self, title: &'static str) -> Self {
        Self { title, ..self }
    }

    pub fn for_plan(self) -> Self {
        let is_plan = true;
        Self { is_plan, ..self }
    }

    /// The question that this starts with also offers what needs a look.
    pub fn for_all(mut self) -> Self {
        self.tree.tick_what_needs_a_look(true);
        self.is_for_all = true;
        self
    }

    /// From now on, only the user ticks what needs a look.
    fn end_for_all(&mut self) {
        if mem::take(&mut self.is_for_all) {
            self.tree.tick_what_needs_a_look(false);
        }
    }

    /// What was refused, and is still ticked.
    fn refused(&self) -> Vec<(PathBuf, Reason)> {
        let ticked: HashSet<_> = self
            .tree
            .ticked()
            .map(|i| &self.tree.finding(i).path)
            .collect();
        let refused = self
            .refused
            .iter()
            .filter(|(path, _)| ticked.contains(path));
        refused.cloned().collect()
    }

    fn here(&self) -> usize {
        self.tree.rows()[self.at]
    }

    fn sort(&mut self, order: Order) {
        self.order = order;
        self.tree.sort(order);
        self.at = 0;
        self.look_here();
    }

    /// Opens or closes `i`, which is then the row that the user is on.
    fn turn_open(&mut self, i: usize, is_open: bool) {
        match is_open {
            true => self.tree.open(i),
            false => self.tree.close(i),
        }
        let mut rows = self.tree.rows().iter();
        self.at = rows.position(|row| *row == i).unwrap_or(0);
    }

    /// For the line below the list.
    fn look_here(&mut self) {
        if let Some(i) = self.tree.rows().get(self.at) {
            self.tree.count_inside(*i);
        }
    }

    pub fn is_ticked(&self) -> bool {
        self.tree.ticked().next().is_some()
    }

    /// Until the user leaves or everything moved. If `is_asked`, it starts with the question.
    pub fn open(
        &mut self,
        is_asked: bool,
        engine: &Engine,
        screen: &mut Screen,
    ) -> Result<End, Failure> {
        let mut press = None;
        if is_asked {
            self.check(false, engine, screen)?;
        }
        while !screen.is_stopped {
            press = match press {
                None => screen.pick(self, &Self::picture, &Self::press),
                press => press,
            };
            match press.take() {
                None | Some(Press::Leave) => return Ok(End::Left),
                Some(Press::ScanAgain) => return Ok(End::ScanAgain),
                Some(Press::Sort) => {
                    self.sort(match self.order {
                        Order::Safest => Order::Largest,
                        Order::Largest => Order::Oldest,
                        Order::Oldest => Order::Safest,
                    });
                }
                Some(Press::Explain) => self.explain(engine, screen),
                Some(Press::Open) => self.open_row(engine, screen),
                Some(Press::Check) => self.check(true, engine, screen)?,
                Some(Press::Move) => {
                    let View::Question(going) = &self.view else {
                        continue;
                    };
                    return Ok(End::Cleaned(self.clean(going, engine, screen)?));
                }
                Some(Press::MoveSafe) => {
                    self.end_for_all();
                    let going = self.checked(false, true, engine, screen)?;
                    if screen.is_stopped {
                        return Ok(End::Left);
                    } else if !going.is_empty() {
                        return Ok(End::Cleaned(self.clean(&going, engine, screen)?));
                    }
                    self.view = View::List;
                }
            }
        }
        Ok(End::Left)
    }

    fn press(&mut self, key: Key) -> Option<Press> {
        match (&mut self.view, key) {
            (_, Key::Char('q')) => return Some(Press::Leave),
            (View::List | View::Question(_), Key::Char('r')) => return Some(Press::ScanAgain),
            (View::List, _) => {
                // It was about what was ticked before.
                self.refused.clear();
                self.notice = None;
                return self.press_in_list(key);
            }
            (View::Card(Ok(_)), Key::Char(' ')) => {
                let i = self.here();
                if self.tree.space(i) {
                    self.view = View::List;
                }
            }
            (View::Card(_), Key::Escape | Key::Enter | Key::Left) => self.view = View::List,
            (View::Card(_), _) => {}
            (View::Question(going), Key::Up | Key::Down) => going.moves.scroll(key == Key::Down),
            (View::Question(_), Key::Escape) => {
                self.end_for_all();
                self.refused = self.refused();
                self.view = View::List;
            }
            (View::Question(going), _) => {
                let answers = going.answers();
                return match answers[turn(&mut going.button, answers.len(), key)?] {
                    Answer::Safe => Some(Press::MoveSafe),
                    Answer::All => Some(Press::Move),
                    Answer::None => Some(Press::Leave),
                };
            }
        }
        None
    }

    fn press_in_list(&mut self, key: Key) -> Option<Press> {
        let i = self.here();
        match key {
            Key::Enter | Key::Right | Key::Char(' ') if self.tree.is_duplicates(i) => {
                self.notice = Some("Choose them with purgd clean duplicates");
            }
            Key::Enter if self.tree.is_all_in_use(i) => {
                self.notice = Some("Programs have them open, so they stay for now.");
            }
            Key::Escape => return Some(Press::Leave),
            Key::Char('c') if self.is_ticked() => return Some(Press::Check),
            Key::Up => self.at = self.at.saturating_sub(1),
            Key::Down => self.at = (self.at + 1).min(self.tree.rows().len() - 1),
            Key::Right => return self.open_or_wait(i),
            Key::Left => {
                let open = if self.tree.node(i).is_open {
                    Some(i)
                } else {
                    self.tree.outer(i)
                };
                let open = open?;
                self.turn_open(open, false);
            }
            Key::Enter => return Some(Press::Explain),
            Key::Char(' ') if self.tree.is_last_copy(i) => self.notice = Some("One has to stay."),
            Key::Char(' ') => {
                let can_tick = self.tree.space(i);
                self.notice = (!can_tick).then_some("This can't be ticked. Enter says why.");
            }
            Key::Char('s') => return Some(Press::Sort),
            _ => {}
        }
        self.look_here();
        None
    }

    fn open_or_wait(&mut self, i: usize) -> Option<Press> {
        if self.tree.needs_parts(i) {
            return Some(Press::Open);
        }
        if self.tree.node(i).opens {
            self.turn_open(i, true);
        }
        None
    }

    /// There can be millions of files in it.
    fn open_row(&mut self, engine: &Engine, screen: &mut Screen) {
        let i = self.here();
        let list = &*self;
        let picture =
            |sign: Span, screen: &Screen| list.page(Some(sign), list.keys(screen), screen);
        let parts = screen.during(&engine.stop, &picture, || match &list.tree.node(i).what {
            What::Item(item) => list.tree.found.parts(&list.tree.report.items[*item]),
            What::Part(part) => list.tree.found.parts_in(part),
            _ => Ok(Vec::new()),
        });
        match parts {
            Ok(parts) => {
                self.tree.add_parts(i, parts);
                self.turn_open(i, true);
            }
            Err(why) => self.view = View::Card(Err(why)),
        }
    }

    fn explain(&mut self, engine: &Engine, screen: &mut Screen) {
        let (i, found) = (self.here(), self.tree.found);
        let details = match &self.tree.node(i).what {
            What::Part(part) => found.explain_part(part),
            What::Same(_) | What::InUse(_) | What::Duplicates(_) => Ok(Details::default()),
            What::Item(_) | What::Best(_) => {
                let item = found.item(self.tree.finding(i));
                comparing(engine, screen, &item, |progress| {
                    found.explain(&item, progress)
                })
            }
        };
        if details.is_ok() {
            self.tree.set_seen(i);
        }
        self.view = View::Card(details);
    }

    /// The question is only there if some of what is ticked can go.
    fn check(
        &mut self,
        has_list: bool,
        engine: &Engine,
        screen: &mut Screen,
    ) -> Result<(), Failure> {
        let going = self.checked(has_list, true, engine, screen)?;
        if self.is_for_all {
            let locked = self.locked();
            self.refused.extend(locked);
        }
        if !going.has_choice {
            self.end_for_all();
        }
        self.view = match going.is_empty() {
            true => {
                self.refused = self.refused();
                View::List
            }
            false => View::Question(going),
        };
        Ok(())
    }

    /// What belongs to the apps and can't be ticked, without what is inside of that.
    fn locked(&self) -> Vec<(PathBuf, Reason)> {
        let items = self.tree.report.items.iter();
        let items = items.filter(|item| item.finding.app.is_some() && item.group != Group::App);
        let locked: Vec<_> = items
            .filter_map(|item| Some((&item.finding.path, self.tree.found.why_not(item)?)))
            .collect();
        let is_inside = |path: &PathBuf| {
            let mut around = path.ancestors().skip(1);
            around.any(|folder| locked.iter().any(|(other, _)| *other == folder))
        };
        let outer = locked.iter().filter(|(path, _)| !is_inside(path));
        outer
            .map(|(path, why)| ((*path).clone(), Failure::new(why.clone(), "").into()))
            .collect()
    }

    /// Plans what is ticked, and keeps what of it can't go.
    fn checked(
        &mut self,
        has_list: bool,
        is_asked: bool,
        engine: &Engine,
        screen: &mut Screen,
    ) -> Result<Going, Failure> {
        let (list, files) = (&*self, AtomicUsize::new(0));
        let picture = |sign: Span, screen: &Screen| {
            let files = dim(count(files.load(Ordering::Relaxed), "file"));
            let progress = in_progress(sign, "Checking what can go", &[vec![files]], screen);
            match has_list {
                true => {
                    // As many lines as the keys had, so that the rows stay where they are.
                    let progress = progress.into_iter().filter(|line| !line.is_empty());
                    let mut below: Vec<_> = progress.collect();
                    below.resize(list.keys(screen).len(), Vec::new());
                    list.page(None, below, screen)
                }
                false if screen.has_room_for_more() => [list.head(screen), progress].concat(),
                false => progress,
            }
        };
        let on_file = || {
            files.fetch_add(1, Ordering::Relaxed);
        };
        let plan = screen.during(&engine.stop, &picture, || {
            Ok::<_, Failure>(list.plan(is_asked, &on_file))
        })?;
        let (going, refused) = self.going(plan, screen);
        self.refused = refused;
        Ok(going)
    }

    /// Without a question. Returns whether everything moved.
    pub fn clean_now(&mut self, engine: &Engine, screen: &mut Screen) -> Outcome {
        let going = self.checked(false, false, engine, screen)?;
        end_if_stopped(engine)?;
        self.clean(&going, engine, screen)
    }

    fn plan(&self, is_asked: bool, on_file: &dyn Fn()) -> Plan {
        let (mut whole, mut parts) = (HashSet::new(), Vec::new());
        for i in self.tree.ticked() {
            match &self.tree.node(i).what {
                What::Item(item) => drop(whole.insert(*item)),
                What::Part(part) => parts.push(&part.finding),
                What::Best(best) => parts.push(best),
                What::Same(_) | What::InUse(_) | What::Duplicates(_) => {}
            }
        }
        let found = self.tree.found;
        found.plan_with_parts(&whole, &parts, is_asked, on_file)
    }
}
