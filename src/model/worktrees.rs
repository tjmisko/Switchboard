//! Git worktrees used by the agents of a session.

use std::{collections::HashSet, path::PathBuf};

pub const PER_WRITER: usize = 32;
// A repeat within this time is not a change.
const REPEAT_MS: i64 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Touch {
    Write,
    Read,
    Mention,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Used {
    pub root: PathBuf,
    pub repo: PathBuf,
    pub touch: Touch,
}

// An empty writer is the main agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub root: PathBuf,
    pub repo: PathBuf,
    pub writer: String,
    pub last_written: Option<i64>,
    pub last_read: Option<i64>,
    pub last_mentioned: Option<i64>,
}

impl Worktree {
    pub fn last_touched(&self) -> i64 {
        [self.last_written, self.last_read, self.last_mentioned]
            .into_iter()
            .flatten()
            .max()
            .unwrap_or(0)
    }

    fn slot(&mut self, touch: Touch) -> &mut Option<i64> {
        match touch {
            Touch::Write => &mut self.last_written,
            Touch::Read => &mut self.last_read,
            Touch::Mention => &mut self.last_mentioned,
        }
    }
}

#[derive(Debug, Default)]
pub struct Worktrees {
    known: Vec<Worktree>,
    unsaved: HashSet<(String, PathBuf)>,
}

impl Worktrees {
    // Returns whether anything worth publishing changed.
    pub fn touch(&mut self, writer: &str, used: &Used, at: i64) -> bool {
        let newest = self
            .known
            .iter()
            .filter(|w| w.writer == writer)
            .max_by_key(|w| w.last_touched())
            .is_some_and(|w| w.root == used.root);
        if let Some(known) = self
            .known
            .iter_mut()
            .find(|w| w.writer == writer && w.root == used.root)
        {
            let slot = known.slot(used.touch);
            if slot.is_some_and(|last| at < last || (newest && at - last < REPEAT_MS)) {
                return false;
            }
            *slot = Some(at);
            known.repo.clone_from(&used.repo);
            self.unsaved.insert((writer.to_owned(), used.root.clone()));
            return true;
        }
        let mut worktree = Worktree {
            root: used.root.clone(),
            repo: used.repo.clone(),
            writer: writer.to_owned(),
            last_written: None,
            last_read: None,
            last_mentioned: None,
        };
        *worktree.slot(used.touch) = Some(at);
        self.unsaved.insert((writer.to_owned(), used.root.clone()));
        self.known.push(worktree);
        let mine = self.known.iter().filter(|w| w.writer == writer);
        if mine.count() > PER_WRITER {
            let oldest = self
                .known
                .iter()
                .enumerate()
                .filter(|(_, w)| w.writer == writer)
                .min_by_key(|(_, w)| w.last_touched())
                .map(|(at, _)| at);
            if let Some(oldest) = oldest {
                self.known.remove(oldest);
            }
        }
        true
    }

    // Takes the worktrees that changed since the last call.
    pub fn take_unsaved(&mut self) -> Vec<Worktree> {
        let unsaved = std::mem::take(&mut self.unsaved);
        let changed = |w: &&Worktree| unsaved.contains(&(w.writer.clone(), w.root.clone()));
        if unsaved.is_empty() {
            return Vec::new();
        }
        self.known.iter().filter(changed).cloned().collect()
    }

    pub fn last_touched(&self) -> i64 {
        let last = self.known.iter().map(Worktree::last_touched);
        last.max().unwrap_or(0)
    }

    // Written first, then read, then mentioned; the newest first in each.
    pub fn ranked(&self) -> Vec<Worktree> {
        let mut out = self.known.clone();
        out.sort_by_key(|w| std::cmp::Reverse((w.last_written, w.last_read, w.last_mentioned)));
        out
    }
}
