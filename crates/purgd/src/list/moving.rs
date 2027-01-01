//! What is ticked, as the plan has it: the question about it, and its move to the Trash.

mod moved;

pub(super) use self::moved::{advise_trash, say_more_is_free};

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::env;
use std::path::{Path, PathBuf};

use purgd_core::assess::Finding;
use purgd_core::catalog::System;
use purgd_core::clean::{Plan, Step};
use purgd_core::engine::{Failure, Group, Holds, Leaving, Reason};
use purgd_core::store::Action;
use serde_json::json;

use super::List;
use super::table::folder_of;
use super::tree::What;
use crate::moves::{Moves, Row};
use crate::remove::about_data;
use crate::screen::{Line, Screen, Style, bold, plain};
use crate::text::{count, git_projects, names, size};

/// What was ticked, before it was checked and after that.
pub(super) struct Going {
    /// Before that, it has nothing.
    plan: Plan,
    is_checked: bool,
    /// For each thing in the plan that can go, where it is in the tree. Before, of all.
    nodes: Vec<usize>,
    pub(super) moves: Moves,
    pub(super) button: usize,
    /// Whether the user can leave out what needs a look.
    pub(super) has_choice: bool,
}

/// What a button of the question stands for.
#[derive(Clone, Copy)]
pub(super) enum Answer {
    /// Without what needs a look.
    Safe,
    All,
    None,
}

impl Going {
    pub(super) fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Whether the button that the user is on keeps what needs a look.
    fn is_kept(&self) -> bool {
        matches!(self.answers()[self.button], Answer::Safe)
    }

    /// In the order of the buttons.
    pub(super) fn answers(&self) -> &'static [Answer] {
        match self.has_choice {
            true => &[Answer::Safe, Answer::All, Answer::None],
            false => &[Answer::All, Answer::None],
        }
    }
}

impl List<'_> {
    /// Without a plan, what is ticked as the list has it. Also says what of the plan can't go.
    pub(super) fn going(
        &self,
        plan: Option<Plan>,
        screen: &Screen,
    ) -> (Going, Vec<(PathBuf, Reason)>) {
        let row_of = |i: usize| self.tree.goes_as(i);
        let ticked = self.tree.ticked();
        let ticked: Vec<_> = ticked.map(|i| (i, self.tree.finding(i))).collect();
        let is_checked = plan.is_some();
        let plan = plan.unwrap_or_default();
        let refused = plan.items.iter();
        let refused = refused.filter_map(|item| Some((item.path.clone(), reason(&item.step)?)));
        let refused = refused.collect();
        let ready: Vec<_> = match is_checked {
            true => {
                let nodes = ticked.iter().map(|(i, finding)| (&*finding.path, *i));
                let nodes: HashMap<&Path, usize> = nodes.collect();
                let ready = plan.ready();
                ready.map(|item| (nodes[&*item.path], item.bytes)).collect()
            }
            false => ticked
                .iter()
                .map(|(i, finding)| (*i, finding.freed))
                .collect(),
        };
        let sum = |all: &mut dyn Iterator<Item = (usize, u64)>| {
            let mut sizes: HashMap<usize, u64> = HashMap::new();
            all.for_each(|(i, bytes)| *sizes.entry(row_of(i)).or_default() += bytes);
            sizes
        };
        // By the sizes in the list, so that the rows keep their places once they are checked.
        let shown = sum(&mut ticked.iter().map(|(i, finding)| (*i, finding.freed)));
        let mut rows: Vec<_> = sum(&mut ready.iter().copied()).into_iter().collect();
        rows.sort_by_key(|(i, _)| {
            let rank = match self.tree.group(*i) {
                Group::Unknown => 4,
                Group::System => 3,
                Group::Review => 2,
                _ if self.tree.is_app(*i) => 0,
                _ => 1,
            };
            (rank, Reverse(shown[i]), &self.tree.finding(*i).path)
        });
        let nodes: Vec<_> = ready.into_iter().map(|(i, _)| i).collect();
        let unknown = rows.iter().filter(|(i, _)| self.is_unknown(*i)).count();
        let places: HashMap<_, _> = rows
            .iter()
            .enumerate()
            .map(|(at, (i, _))| (*i, at))
            .collect();
        let order = nodes.iter().map(|i| places[&row_of(*i)]).collect();
        let has = |group| nodes.iter().any(|i| self.tree.group(*i) == group);
        let going = Going {
            moves: Moves::new(self.names(rows, screen), order, unknown),
            has_choice: self.is_for_all && has(Group::App) && has(Group::Review),
            plan,
            is_checked,
            nodes,
            button: 0,
        };
        (going, refused)
    }

    fn is_unknown(&self, i: usize) -> bool {
        self.tree.group(i) == Group::Unknown
    }

    /// Two with the same name would not say which, so these are called by their paths.
    fn names(&self, rows: Vec<(usize, u64)>, screen: &Screen) -> Vec<Row> {
        let names: Vec<_> = rows
            .iter()
            .map(|(i, _)| self.path_name(*i, screen))
            .collect();
        let mut number = HashMap::new();
        for name in &names {
            *number.entry(&**name).or_insert(0) += 1;
        }
        let rows = rows.into_iter().zip(&names).map(|((i, bytes), name)| {
            let name = match number[&**name] {
                1 if !self.is_unknown(i) => name.clone(),
                _ => screen.tidy(&self.tree.finding(i).path),
            };
            Row {
                bytes,
                name,
                note: match self.tree.finding(i).system() {
                    Some(_) => "for good".to_owned(),
                    None if self.app_of(i).is_some_and(|app| app.is_by_root()) => {
                        "password, for good".to_owned()
                    }
                    None => self.kept_in(i, screen).unwrap_or_default(),
                },
                needs_look: matches!(
                    self.tree.group(i),
                    Group::Review | Group::System | Group::Unknown
                ),
            }
        });
        rows.collect()
    }

    /// Of a duplicate, where one of it stays.
    fn kept_in(&self, i: usize, screen: &Screen) -> Option<String> {
        let mut other = self.tree.finding(i).may_be_duplicate_of.as_deref()?;
        if let Some(same) = self.tree.nodes[i].outer
            && self.tree.holds(same) == Some(Holds::Copies)
        {
            let mut copies = self.tree.members(same).iter();
            let kept = copies.find(|copy| !self.tree.nodes[**copy].is_on)?;
            other = &self.tree.finding(*kept).path;
        }
        Some(format!("kept in {}", folder_of(other, screen)))
    }

    /// "Games/Witcher 3".
    fn path_name(&self, i: usize, screen: &Screen) -> String {
        if let Some(app) = self.app_of(i) {
            // All that goes with it has to be in the question.
            let others = app.others.iter();
            return others.fold(app.app.name.clone(), |text, other| {
                format!("{text}, {other}")
            });
        }
        let finding = self.tree.finding(i);
        if finding.may_be_duplicate_of.is_some() {
            return screen.in_home(&finding.path);
        }
        let is_part = matches!(self.tree.nodes[i].what, What::Part(_));
        match self.tree.nodes[i].outer.filter(|_| is_part) {
            Some(outer) => {
                format!("{}/{}", self.path_name(outer, screen), self.name(i))
            }
            None => self.name(i),
        }
    }

    /// The space that is free again if only those things move that this says yes to.
    fn bytes(&self, going: &Going, moves: impl Fn(usize) -> bool) -> u64 {
        if going.is_checked {
            return going.plan.freed(moves);
        }
        let nodes = going.nodes.iter().enumerate();
        self.freed(nodes.filter(|(number, _)| moves(*number)).map(|(_, i)| *i))
    }

    /// The same as the list has it, for each of these with a tick.
    fn freed(&self, ticked: impl Iterator<Item = usize>) -> u64 {
        let (mut whole, mut parts) = (Vec::new(), 0);
        for i in ticked {
            match self.tree.nodes[i].what {
                What::Item(item) => whole.push(item),
                _ => parts += self.tree.finding(i).freed,
            }
        }
        self.tree.found.freed(&whole) + parts
    }

    /// If this row is an app itself.
    fn app_of(&self, i: usize) -> Option<&Leaving> {
        let app = self.tree.finding(i).app.as_deref();
        app.filter(|_| self.tree.is_app(i))
    }

    /// What happens to what is ticked.
    pub(super) fn verb(&self) -> &'static str {
        match self.tree.ticked().any(|i| self.tree.is_app(i)) {
            true => "removes",
            false => "cleans",
        }
    }

    /// "18 items, 14.8 GB", before anything is checked.
    pub(super) fn ticked(&self) -> String {
        let rows = self.tree.ticked().map(|i| self.tree.goes_as(i));
        let rows: HashSet<_> = rows.collect();
        let bytes = self.freed(self.tree.ticked());
        format!("{}, {}", count(rows.len(), "item"), size(bytes))
    }

    /// Only what goes, all of it.
    pub(super) fn question(&self, going: &Going, screen: &Screen) -> Vec<Line> {
        self.asking(going, self.below_question(going, screen), screen)
    }

    /// The same picture while that is checked. It is as tall, and what is `below` is where the
    /// question will be.
    pub(super) fn checking(
        &self,
        going: &Going,
        mut below: Vec<Line>,
        screen: &Screen,
    ) -> Vec<Line> {
        below.resize(self.below_question(going, screen).len(), Vec::new());
        self.asking(going, below, screen)
    }

    fn asking(&self, going: &Going, below: Vec<Line>, screen: &Screen) -> Vec<Line> {
        let head = self.head(screen);
        let rows = going
            .moves
            .asked(going.is_kept(), head.len() + 2 + below.len(), screen);
        let gap = vec![Vec::new()];
        [head, gap.clone(), rows, gap, below].concat()
    }

    /// As tall for every button, so that nothing jumps when the user turns to another one.
    fn below_question(&self, going: &Going, screen: &Screen) -> Vec<Line> {
        let apps = match going.has_choice {
            true => {
                let apps = self.tree.found.apps.iter();
                apps.map(|leaver| leaver.app.app.name.clone()).collect()
            }
            false => self.apps_in(going),
        };
        let (yes, keep) = match apps.len() {
            0 if self.goes_for_good(going) => ("Clean", ""),
            0 => ("Move to Trash", ""),
            1 => ("Remove", "Keep its data"),
            _ => ("Remove", "Keep their data"),
        };
        let buttons = going.answers().iter().map(|answer| match answer {
            Answer::Safe => (Style::Danger, keep),
            Answer::All if going.has_choice => (Style::Danger, "Remove everything"),
            Answer::All => (Style::Danger, yes),
            Answer::None => (Style::Button, "Cancel"),
        });
        let buttons: Vec<_> = buttons.collect();
        let lines = |is_kept, gap| {
            let (question, more) = self.asks(going, &apps, is_kept, screen);
            let more = more + &"\n".repeat(gap);
            let keys = "Enter confirms, Esc edits the list";
            screen.question(&question, &more, &buttons, going.button, keys)
        };
        let is_kept = going.is_kept();
        let mut below = lines(is_kept, 0);
        let missing = match going.has_choice {
            true => lines(!is_kept, 0).len().saturating_sub(below.len()),
            false => 0,
        };
        if missing > 0 {
            below = lines(is_kept, missing + 1);
        }
        [self.notes(screen), below].concat()
    }

    /// The question and what is below it, about all of it or without what is kept.
    fn asks(
        &self,
        going: &Going,
        apps: &[String],
        is_kept: bool,
        screen: &Screen,
    ) -> (Line, String) {
        let goes = |i: usize| !is_kept || self.tree.group(i) != Group::Review;
        let bytes = size(self.bytes(going, |number| goes(going.nodes[number])));
        let files = going.nodes.iter().filter(|i| self.app_of(**i).is_none());
        let files: Vec<_> = files.filter(|i| goes(**i)).collect();
        let has_profile = |i: &&usize| self.tree.found.has_profile(self.tree.finding(**i));
        let has_profile = files.iter().any(has_profile);
        if apps.is_empty() {
            let what = format!("{}, {bytes}", count(going.moves.len(), "item"));
            let inside = self.git_projects(going, screen);
            if self.goes_for_good(going) {
                let question = vec![plain("Clean "), bold(what), plain("?")];
                let more = format!("{} {inside}", self.about_system(going));
                return (question, more.trim_end().to_owned());
            }
            let question = vec![plain("Move "), bold(what), plain(" to the Trash?")];
            let more = match has_profile {
                true => "With bookmarks and saved passwords. ",
                false => "",
            };
            return (question, format!("{more}{inside}").trim_end().to_owned());
        }
        let (app, whose, them) = match apps.len() {
            1 => ("app", "its", "it"),
            _ => ("apps", "their", "them"),
        };
        let all = names(apps, apps.len());
        let (what, end) = match going.has_choice {
            true if is_kept => (all, format!(", and keep {whose} data?")),
            true => (all + " and everything", "?".to_owned()),
            false => (all, "?".to_owned()),
        };
        let question = vec![
            plain("Remove "),
            bold(format!("{what}, {bytes}")),
            plain(end),
        ];
        let gone = going.nodes.iter().filter_map(|i| self.app_of(*i));
        let data = gone.filter_map(|app| match apps.len() {
            1 => about_data(app, "Its"),
            _ => about_data(app, &format!("{}'s", app.app.name)),
        });
        let mut more: String = data.collect();
        if !files.is_empty() {
            let whose = if apps.len() == 1 { "Its" } else { "Their" };
            let with = match has_profile {
                true => ", with bookmarks and saved passwords",
                false => "",
            };
            more += &format!("{whose} files go to the Trash{with}. ");
        }
        more += &format!("The {app} can't be restored, but you can install {them} again.");
        (question, more)
    }

    /// Those that go along with what a build tool made.
    fn git_projects(&self, going: &Going, screen: &Screen) -> String {
        let findings = going.nodes.iter().map(|i| self.tree.finding(*i));
        let text = match &going.nodes[..] {
            [only] => git_projects(&self.tree.finding(*only).git_projects, "it"),
            _ => {
                let all = findings.flat_map(|finding| {
                    let inside = finding.git_projects.iter();
                    inside.map(|inside| screen.tidy(&finding.path.join(inside)))
                });
                git_projects(&all.collect::<Vec<_>>(), "them")
            }
        };
        text.unwrap_or_default()
    }

    fn goes_for_good(&self, going: &Going) -> bool {
        let mut nodes = going.nodes.iter();
        nodes.any(|i| self.tree.finding(*i).goes_for_good())
    }

    /// How often the system asks for the password, and what can't be undone.
    fn about_system(&self, going: &Going) -> String {
        let findings = going.nodes.iter().map(|i| self.tree.finding(*i));
        let for_good: Vec<_> = findings.filter(|finding| finding.goes_for_good()).collect();
        let asked = for_good.iter().filter(|finding| finding.needs_password());
        let asked: Vec<_> = asked.filter_map(|finding| finding.system()).collect();
        let rounds: HashSet<_> = asked.iter().collect();
        let is_snap = |finding: &&&Finding| finding.system() == Some(System::Snap);
        let snaps = for_good.iter().filter(is_snap).count();
        // Without a screen of its own, polkit asks for each of them.
        let more = match env::var_os("SSH_CONNECTION") {
            Some(_) if !asked.is_empty() => snaps.saturating_sub(1),
            _ => 0,
        };
        let mut text = for_good_text(
            going.moves.len(),
            for_good.len(),
            asked.len(),
            rounds.len() + more,
        );
        if snaps > 0 {
            let snaps = if snaps == 1 {
                "The snap goes"
            } else {
                "The snaps go"
            };
            text += &format!(" {snaps} with the app data saved with it.");
        }
        if for_good.iter().any(|finding| finding.is_of_others) {
            text += " Some of the crash reports aren't yours.";
        }
        text
    }

    /// The names of the apps that go.
    fn apps_in(&self, going: &Going) -> Vec<String> {
        let apps = going.nodes.iter().filter_map(|i| self.app_of(*i));
        apps.map(|app| app.app.name.clone()).collect()
    }
}

/// Of `all` items, so many go `for_good` and need the password, which is `asked` so many times.
fn for_good_text(all: usize, for_good: usize, with_password: usize, asked: usize) -> String {
    let of_them = |number: usize| match number {
        _ if number == all => "This".to_owned(),
        1 => "One of them".to_owned(),
        _ => format!("{number} of them"),
    };
    let who = of_them(with_password);
    let need = if with_password == 1 || with_password == all {
        "needs"
    } else {
        "need"
    };
    let often = match asked {
        0 | 1 => String::new(),
        _ if asked == with_password => ", one after the other,".to_owned(),
        _ => format!(", {asked} times,"),
    };
    match with_password {
        0 => format!("{} can't be undone.", of_them(for_good)),
        _ if with_password == for_good => {
            format!("{who} {need} your password{often} and can't be undone.")
        }
        _ => {
            let often = often.trim_end_matches(',');
            format!("{who} {need} your password{often}, and {for_good} can't be undone.")
        }
    }
}

/// Why it can't go.
pub fn reason(step: &Step) -> Option<Reason> {
    match step {
        Step::Ready => None,
        Step::Run(command) => {
            let text = format!("Run this yourself: {command}");
            Some(Failure::new(text, "").into())
        }
        Step::Refused(reason) => Some(reason.clone()),
    }
}

pub fn as_json(bytes: u64, moved: &[&Action], left: &[(PathBuf, Reason)]) -> serde_json::Value {
    let left = left.iter().map(
        |(path, reason)| json!({ "path": path.to_string_lossy(), "reason": reason.to_string() }),
    );
    let left: Vec<_> = left.collect();
    json!({ "moved_bytes": bytes, "moved": moved, "left": left })
}

#[cfg(test)]
mod tests {
    use super::for_good_text;

    #[test]
    fn the_question_counts_passwords() {
        for (numbers, text) in [
            (
                (1, 1, 1, 1),
                "This needs your password and can't be undone.",
            ),
            (
                (4, 1, 1, 1),
                "One of them needs your password and can't be undone.",
            ),
            (
                (4, 3, 3, 1),
                "3 of them need your password and can't be undone.",
            ),
            (
                (4, 3, 3, 2),
                "3 of them need your password, 2 times, and can't be undone.",
            ),
            (
                (3, 3, 3, 3),
                "This needs your password, one after the other, and can't be undone.",
            ),
            (
                (3, 2, 1, 1),
                "One of them needs your password, and 2 can't be undone.",
            ),
            ((3, 1, 0, 0), "One of them can't be undone."),
        ] {
            let (all, for_good, with_password, asked) = numbers;
            assert_eq!(for_good_text(all, for_good, with_password, asked), text);
        }
    }
}
