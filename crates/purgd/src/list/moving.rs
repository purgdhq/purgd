//! What is ticked, as the plan has it: the question about it, and its move to the Trash.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use purgd_core::clean::{Plan, PlanItem, Step};
use purgd_core::engine::{Engine, Failure, Group, Reason};
use purgd_core::store::{Action, Status};
use serde_json::json;

use super::List;
use super::tree::What;
use crate::Outcome;
use crate::moves::{Moves, Row};
use crate::screen::{Line, Screen, Span, Style, bold, dim, green, next, plain, red};
use crate::text::{count, size};

/// What was ticked, once that was checked.
pub(super) struct Going {
    plan: Plan,
    /// For each thing in the plan that can go, where it is in the tree.
    nodes: Vec<usize>,
    pub(super) moves: Moves,
    pub(super) button: usize,
}

impl Going {
    pub(super) fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

impl List<'_> {
    /// Also says what of it can't go.
    pub(super) fn going(&self, plan: Plan, screen: &Screen) -> (Going, Vec<(PathBuf, Reason)>) {
        let nodes: HashMap<&Path, usize> = self
            .tree
            .ticked()
            .map(|i| (&*self.tree.finding(i).path, i))
            .collect();
        let refused = plan.items.iter();
        let refused = refused.filter_map(|item| Some((item.path.clone(), reason(&item.step)?)));
        let refused = refused.collect();
        let nodes: Vec<_> = plan.ready().map(|item| nodes[&*item.path]).collect();
        // Parts of what purgd offers go as one.
        let row_of = |i: &usize| match self.tree.outer(*i) {
            Some(outer) if self.tree.is_offered(*i) => outer,
            _ => *i,
        };
        let mut sizes: HashMap<usize, u64> = HashMap::new();
        for (item, i) in plan.ready().zip(&nodes) {
            *sizes.entry(row_of(i)).or_default() += item.bytes;
        }
        let mut rows: Vec<_> = sizes.into_iter().collect();
        rows.sort_by(|(one, a), (other, b)| {
            let path = |i: &usize| &self.tree.finding(*i).path;
            (b, path(one)).cmp(&(a, path(other)))
        });
        let places: HashMap<_, _> = rows
            .iter()
            .enumerate()
            .map(|(at, (i, _))| (*i, at))
            .collect();
        let order = nodes.iter().map(|i| places[&row_of(i)]).collect();
        let going = Going {
            moves: Moves::new(self.names(rows, screen), order),
            plan,
            nodes,
            button: 0,
        };
        (going, refused)
    }

    /// Two with the same name would not say which, so these are called by their paths.
    fn names(&self, rows: Vec<(usize, u64)>, screen: &Screen) -> Vec<Row> {
        let names: Vec<_> = rows.iter().map(|(i, _)| self.path_name(*i)).collect();
        let mut number = HashMap::new();
        for name in &names {
            *number.entry(&**name).or_insert(0) += 1;
        }
        let rows = rows.into_iter().zip(&names).map(|((i, bytes), name)| Row {
            bytes,
            name: match number[&**name] {
                1 => name.clone(),
                _ => screen.tidy(&self.tree.finding(i).path),
            },
        });
        rows.collect()
    }

    /// "Games/Witcher 3".
    fn path_name(&self, i: usize) -> String {
        match self.tree.outer(i) {
            Some(outer) => format!("{}/{}", self.path_name(outer), self.name(i)),
            None => self.name(i),
        }
    }

    /// The space that is free again if only those things move that this says yes to.
    fn bytes(&self, going: &Going, moves: impl Fn(usize) -> bool) -> u64 {
        let (mut whole, mut parts) = (Vec::new(), 0);
        let units = going.plan.ready().zip(&going.nodes).enumerate();
        for (_, (PlanItem { bytes, .. }, i)) in units.filter(|(number, _)| moves(*number)) {
            match self.tree.node(*i).what {
                What::Item(item) => whole.push((item, *bytes)),
                What::Part(_) => parts += bytes,
            }
        }
        self.tree.found.bytes(&whole) + parts
    }

    /// "18 items, 14.8 GB", before anything is checked.
    pub(super) fn ticked(&self) -> String {
        let (mut whole, mut parts, mut offered) = (Vec::new(), 0, Vec::new());
        let mut items = 0;
        for i in self.tree.ticked() {
            match self.tree.node(i).what {
                What::Item(item) => whole.push((item, self.tree.finding(i).freed)),
                What::Part(_) => parts += self.tree.finding(i).freed,
            }
            match self.tree.outer(i).filter(|_| self.tree.is_offered(i)) {
                Some(outer) => offered.push(outer),
                None => items += 1,
            }
        }
        offered.sort_unstable();
        offered.dedup();
        let bytes = self.tree.found.bytes(&whole) + parts;
        format!("{}, {}", count(items + offered.len(), "item"), size(bytes))
    }

    /// Only what goes, all of it.
    pub(super) fn question(&self, going: &Going, screen: &Screen) -> Vec<Line> {
        let (head, below) = (self.head(screen), self.below_question(going, screen));
        let rows = going.moves.asked(head.len() + 2 + below.len(), screen);
        let gap = vec![Vec::new()];
        [head, gap.clone(), rows, gap, below].concat()
    }

    fn below_question(&self, going: &Going, screen: &Screen) -> Vec<Line> {
        let bytes = size(self.bytes(going, |_| true));
        let what = format!("{}, {bytes}", count(going.moves.len(), "item"));
        let question = [plain("Move "), bold(what), plain(" to the Trash?")];
        let buttons = [(Style::Danger, "Move to Trash"), (Style::Button, "Cancel")];
        let width = screen.width.saturating_sub(1);
        let mut lines = Vec::new();
        if let Some(note) = &self.note {
            lines.extend(screen.fold(note.clone(), width));
            lines.push(Vec::new());
        }
        lines.extend(self.notes(screen));
        lines.extend(screen.with_buttons(&question, &buttons, going.button));
        lines.extend(screen.about_keys("Enter confirms, Esc goes back to the list"));
        lines
    }

    /// Moves what was planned. Returns whether all of it moved.
    pub(super) fn clean(&self, going: &Going, engine: &Engine, screen: &mut Screen) -> Outcome {
        let has_list = screen.has_room_for_more();
        let (plan, moves) = (&going.plan, &going.moves);
        let others = |screen: &Screen| {
            let below = self.below_question(going, screen);
            self.head[..2].len() + 2 + below.len()
        };
        let gap = || vec![Vec::new()];
        let picture = |sign: Span, screen: &Screen| {
            let progress = vec![moves.progress(sign, "Moving to the Trash", screen)];
            if !has_list {
                return progress;
            }
            let rows = moves.moving(others(screen), screen);
            [self.head[..2].to_vec(), gap(), rows, gap(), progress].concat()
        };
        let results = screen.during(&engine.stop, &picture, || {
            let mut number = 0;
            engine.clean(plan, &mut |action| {
                moves.set(number, &action.result);
                number += 1;
            })
        })?;
        let is_done = |number: usize| {
            let result = results.get(number).map(|action| &action.result);
            matches!(result, Some(Status::Done))
        };
        let (bytes, items) = (self.bytes(going, is_done), moves.moved(is_done));
        let refused = self.left.iter().chain(&self.refused).cloned();
        let failed = results.iter().filter_map(|action| match &action.result {
            Status::Failed(why) => Some((action.path.clone(), why.clone().into())),
            _ => None,
        });
        let is_whole = self.left.is_empty()
            && self.refused.is_empty()
            && results.iter().all(|action| action.result == Status::Done);
        let not_tried = plan.ready().skip(results.len());
        if screen.options.json {
            let stopped = || Reason::from(Failure::new("Stopped.", ""));
            let not_tried = not_tried.map(|item| (item.path.clone(), stopped()));
            let left: Vec<_> = refused.chain(failed).chain(not_tried).collect();
            let done = results
                .iter()
                .filter(|action| action.result == Status::Done);
            screen.json(&as_json(bytes, &done.collect::<Vec<_>>(), &left));
            return Ok(is_whole);
        }
        let result = match items {
            0 => vec![bold("Nothing was moved.")],
            _ => {
                let text = format!(
                    "Moved {}, {} to the Trash",
                    size(bytes),
                    count(items, "item")
                );
                vec![green("✓  "), bold(text)]
            }
        };
        if has_list {
            let refused = refused.map(|(path, why)| (self.row_of_path(&path, screen), why));
            let rows = moves.ended(refused.collect(), others(screen), screen);
            let rows = if rows.is_empty() {
                rows
            } else {
                [rows, gap()].concat()
            };
            screen.record(&[self.head[..2].to_vec(), gap(), rows, vec![result]].concat());
        } else {
            screen.print(result);
            let failed = refused.chain(failed);
            let failed =
                failed.map(|(path, why)| format!("{} left as is. {why}", screen.tidy(&path)));
            screen.few(&red("✕  "), failed.collect(), "left as is.");
        }
        match not_tried.count() {
            0 => {}
            1 => screen.warn("Stopped. 1 item stays where it was."),
            left => screen.warn(format!(
                "Stopped. {} stay where they were.",
                count(left, "item")
            )),
        }
        screen.warn_unlogged(&results);
        if items > 0 && plan.may_free_more && !screen.options.quiet {
            let text = "Some of the moved files share space with other files, so more than";
            screen.print([dim(format!("{text} {} may be freed.", size(bytes)))]);
        }
        let mut nodes = going.nodes.iter().enumerate();
        // They are often large, and the user moved them for the space.
        if nodes.any(|(number, i)| is_done(number) && self.tree.item(*i).group == Group::Unknown) {
            let title = plain("To free the space, empty the Trash with");
            screen.advise_with(next, &[title], "purgd trash");
        }
        Ok(is_whole)
    }

    /// For what was named or ticked and didn't go.
    fn row_of_path(&self, path: &Path, screen: &Screen) -> Row {
        let mut ticked = self.tree.ticked();
        if let Some(i) = ticked.find(|i| self.tree.finding(*i).path == path) {
            let name = self.path_name(i);
            let bytes = self.tree.finding(i).freed;
            return Row { bytes, name };
        }
        let mut items = self.tree.report.items.iter();
        let item = items.find(|item| item.finding.path == path);
        Row {
            bytes: item.map_or(0, |item| item.finding.freed),
            name: item.map_or_else(|| screen.tidy(path), |item| item.finding.entry.name.clone()),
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
