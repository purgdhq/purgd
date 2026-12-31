//! What a list with keys shows, at any depth: what is open, what is ticked, and the row that the
//! user is on. What is inside something can come once the user opens it.

use std::ops::{Index, IndexMut};

use crate::keys::Key;
use crate::screen::rows::Place;

pub struct Outline<T> {
    nodes: Vec<Node<T>>,
    top: Vec<usize>,
    /// The nodes that are visible, from top to bottom.
    rows: Vec<usize>,
    /// Among the rows.
    at: usize,
}

pub struct Node<T> {
    pub what: T,
    /// What this is right inside of.
    pub outer: Option<usize>,
    pub depth: usize,
    pub opens: bool,
    /// `None` until somebody looked.
    pub parts: Option<Vec<usize>>,
    pub is_open: bool,
    pub is_on: bool,
}

impl<T> Node<T> {
    pub fn place(&self) -> Place {
        Place {
            depth: self.depth,
            opens: self.opens,
            is_open: self.is_open,
        }
    }
}

/// What a key did that moves in the list, or opens and closes something.
pub enum Step {
    Done,
    /// What is in the row that the user is on has to be looked at first, which can take a while.
    Look,
}

impl<T> Outline<T> {
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            top: Vec::new(),
            rows: Vec::new(),
            at: 0,
        }
    }

    /// Returns its number. `lay_out` shows what was added.
    pub fn add(&mut self, what: T, opens: bool) -> usize {
        self.top.push(self.nodes.len());
        self.push(what, None, opens)
    }

    /// Everything that is in `i`, each with whether it opens.
    pub fn add_parts(&mut self, i: usize, parts: impl IntoIterator<Item = (T, bool)>) {
        let parts = parts.into_iter();
        let parts = parts.map(|(what, opens)| self.push(what, Some(i), opens));
        self.nodes[i].parts = Some(parts.collect());
        self.nodes[i].opens = true;
    }

    fn push(&mut self, what: T, outer: Option<usize>, opens: bool) -> usize {
        self.nodes.push(Node {
            what,
            outer,
            depth: outer.map_or(0, |outer| self.nodes[outer].depth + 1),
            opens,
            parts: None,
            is_open: false,
            is_on: false,
        });
        self.nodes.len() - 1
    }

    pub fn nodes(&self) -> &[Node<T>] {
        &self.nodes
    }

    pub fn rows(&self) -> &[usize] {
        &self.rows
    }

    pub fn top(&self) -> &[usize] {
        &self.top
    }

    pub fn at(&self) -> usize {
        self.at
    }

    /// The node on the row that the user is on.
    pub fn here(&self) -> usize {
        self.rows[self.at]
    }

    /// The visible nodes from the row that the user is on: down to the end, then those above.
    pub fn nearest(&self) -> impl Iterator<Item = usize> {
        let (above, below) = self.rows.split_at(self.at);
        below.iter().chain(above.iter().rev()).copied()
    }

    /// Puts the user on the row of `i`.
    pub fn go_to(&mut self, i: usize) {
        self.at = self.rows.iter().position(|row| *row == i).unwrap_or(0);
    }

    pub fn lay_out(&mut self) {
        let mut next: Vec<_> = self.top.iter().rev().copied().collect();
        self.rows.clear();
        while let Some(i) = next.pop() {
            self.rows.push(i);
            let node = &self.nodes[i];
            if node.is_open {
                next.extend(node.parts.iter().flatten().rev());
            }
        }
    }

    /// In a new order. The user is on the first row then.
    pub fn set_top(&mut self, top: Vec<usize>) {
        (self.top, self.at) = (top, 0);
        self.lay_out();
    }

    /// Opens or closes `i`, which is then the row that the user is on. Only what it is in stays
    /// open with it.
    pub fn turn_open(&mut self, i: usize, is_open: bool) {
        if is_open {
            self.nodes.iter_mut().for_each(|node| node.is_open = false);
            let mut outer = self.nodes[i].outer;
            while let Some(i) = outer {
                self.nodes[i].is_open = true;
                outer = self.nodes[i].outer;
            }
        }
        self.nodes[i].is_open = is_open;
        self.lay_out();
        self.go_to(i);
    }

    pub fn open_all(&mut self) {
        self.nodes.iter_mut().for_each(|node| node.is_open = true);
        self.lay_out();
    }

    /// `None` for a key that does something else.
    pub fn press(&mut self, key: Key) -> Option<Step> {
        let i = self.here();
        match key {
            Key::Up => self.at = self.at.saturating_sub(1),
            Key::Down => self.at = (self.at + 1).min(self.rows.len() - 1),
            Key::Right if self.nodes[i].opens => {
                if self.nodes[i].parts.is_none() {
                    return Some(Step::Look);
                }
                self.turn_open(i, true);
            }
            Key::Left => {
                let open = Some(i).filter(|i| self.nodes[*i].is_open);
                if let Some(open) = open.or(self.nodes[i].outer) {
                    self.turn_open(open, false);
                }
            }
            Key::Right => {}
            _ => return None,
        }
        Some(Step::Done)
    }

    /// What the keys do. Those in the middle are up to the list.
    pub fn about_keys(&self, middle: &str) -> String {
        let opens = self.rows.iter().any(|i| self.nodes[*i].opens);
        let opens = if opens { " → opens," } else { "" };
        let sorts = if self.top.len() > 1 { " s sorts," } else { "" };
        format!("↑↓ move,{opens} Space ticks, {middle},{sorts} q leaves")
    }
}

impl<T> Index<usize> for Outline<T> {
    type Output = Node<T>;

    fn index(&self, i: usize) -> &Node<T> {
        &self.nodes[i]
    }
}

impl<T> IndexMut<usize> for Outline<T> {
    fn index_mut(&mut self, i: usize) -> &mut Node<T> {
        &mut self.nodes[i]
    }
}
