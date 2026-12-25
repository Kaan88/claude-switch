//! The order of the Agents and Shells cards: what runs or waits first, newest first, then what
//! ended, newest first. Subagents, workflows and worker jobs are one list. The reader's place is
//! kept when something new starts above it.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use crate::opencode_chat::panels::{Child, PanelSnapshot};

use super::RailRow;

/// What a card is, so it is known again in the next frame.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(in crate::view::opencode) enum Key {
    Child(String),
    /// A native chat's workflow, by its id.
    Flow(String),
    Worker(String),
    Shell(String),
}

/// One card and its place.
#[derive(Clone, Debug)]
pub(super) struct Entry {
    pub key: Key,
    pub active: bool,
    index: usize,
}

impl Entry {
    pub fn row(&self) -> RailRow {
        match self.key {
            Key::Child(_) => RailRow::Child(self.index),
            Key::Flow(_) => RailRow::Flow(self.index),
            Key::Worker(_) => RailRow::Worker(self.index),
            Key::Shell(..) => RailRow::Shell(self.index),
        }
    }
}

/// The first observed time of entries which have not reported their real start.
#[derive(Default)]
pub(super) struct Order {
    seen: HashMap<Key, i64>,
}

/// The subagents with a card of their own, each with its place in `panels.children`. A workflow's
/// agents stand in the rows of its card, so they are not listed a second time.
pub(super) fn own_cards(panels: &PanelSnapshot) -> impl Iterator<Item = (usize, &Child)> {
    let in_flows: HashSet<&str> = panels
        .flows
        .iter()
        .flat_map(|f| &f.run.phases)
        .flat_map(|phase| &phase.agents)
        .filter(|a| a.has_transcript)
        .map(|a| a.id.as_str())
        .collect();
    panels.children.iter().enumerate().filter(move |(_, c)| !in_flows.contains(c.id.as_str()))
}

impl Order {
    /// Changes with what the cards say, and with what a subagent does only while its box is `open`.
    pub fn agents_revision(panels: &PanelSnapshot, open: &BTreeSet<Key>) -> u64 {
        let mut hash = DefaultHasher::new();
        // The box of the shown conversation has no Open.
        panels.viewing.hash(&mut hash);
        panels.children.len().hash(&mut hash);
        for c in panels.children.iter() {
            (&c.id, &c.title, c.state as u8, c.started, c.ended, c.workflow_managed).hash(&mut hash);
            if open.iter().any(|key| matches!(key, Key::Child(id) if *id == c.id)) {
                (&c.work.last_tool, &c.work.start, c.work.result.is_some()).hash(&mut hash);
            }
        }
        panels.workers.len().hash(&mut hash);
        for w in &panels.workers {
            (&w.job, w.live(), w.started, w.started_ms(), w.ended_ms()).hash(&mut hash);
            if let Some(j) = w.state.as_deref() {
                (j.state_word(), &j.model, &j.effort, j.owner, j.child_pid, j.takes_messages).hash(&mut hash);
            }
        }
        // An open workflow's rows hold what its steps and agents say, so all of it counts.
        if !panels.flows.is_empty() {
            format!("{:?}", panels.flows).hash(&mut hash);
        }
        hash.finish()
    }

    pub fn shells_revision(panels: &PanelSnapshot) -> u64 {
        let mut hash = DefaultHasher::new();
        panels.shells.len().hash(&mut hash);
        for s in &panels.shells {
            (&s.id, s.state.active(), s.started, s.ended).hash(&mut hash);
        }
        hash.finish()
    }
    /// The Agents tab: subagents and worker jobs as one list.
    pub fn agents(&mut self, panels: &PanelSnapshot, now: i64) -> Vec<Entry> {
        let children = own_cards(panels).map(|(index, c)| {
            let key = Key::Child(c.id.clone());
            (Entry { key, active: c.state.active(), index }, (c.started > 0).then_some(c.started), c.ended)
        });
        // The call's time, not the file's: a queued job keeps its place when it starts running.
        let workers = panels.workers.iter().enumerate().map(|(index, w)| {
            let key = Key::Worker(w.job.clone());
            (
                Entry { key, active: w.live(), index },
                w.started.filter(|&t| t > 0).or_else(|| w.started_ms().filter(|&t| t > 0)),
                w.ended_ms(),
            )
        });
        let flows = panels.flows.iter().enumerate().map(|(index, f)| {
            let key = Key::Flow(f.run.run_id.clone());
            (Entry { key, active: f.state.active(), index }, f.run.start_ms.filter(|&t| t > 0), f.run.end_ms)
        });
        self.sorted(children.chain(flows).chain(workers).collect(), now)
    }

    pub fn shells(&mut self, panels: &PanelSnapshot, now: i64) -> Vec<Entry> {
        let mut list = Vec::with_capacity(panels.shells.len());
        for (index, s) in panels.shells.iter().enumerate() {
            let key = Key::Shell(s.id.clone());
            list.push((Entry { key, active: s.state.active(), index }, s.started.filter(|&t| t > 0), s.ended));
        }
        self.sorted(list, now)
    }

    fn sorted(&mut self, list: Vec<(Entry, Option<i64>, Option<i64>)>, now: i64) -> Vec<Entry> {
        let mut timed: Vec<(i64, Entry)> = list
            .into_iter()
            .map(|(entry, started, ended)| {
                let at = if let Some(started) = started {
                    self.seen.remove(&entry.key);
                    started
                } else if entry.active {
                    *self.seen.entry(entry.key.clone()).or_insert(now)
                } else {
                    self.seen.remove(&entry.key);
                    ended.unwrap_or(0)
                };
                (at, entry)
            })
            .collect();
        // Stable: entries of one moment keep the order they came in.
        timed.sort_by_key(|(at, e)| (!e.active, Reverse(*at)));
        timed.into_iter().map(|(_, e)| e).collect()
    }
}

/// The cards of the last frame, to find the reader's place among this frame's.
#[derive(Default)]
pub(super) struct Placed(Vec<(Key, bool, f32, f32)>);

impl Placed {
    pub fn new(cards: impl Iterator<Item = (Entry, f32, f32)>) -> Placed {
        Placed(cards.map(|(e, y, h)| (e.key, e.active, y, h)).collect())
    }

    /// The top and the bottom of a card with what its box holds.
    pub fn of(&self, key: &Key) -> Option<(f32, f32)> {
        self.0.iter().find(|(k, ..)| k == key).map(|(_, _, y, h)| (*y, y + h))
    }

    /// How far the first card on screen moved from here to `next`, with the list scrolled to
    /// `offset`. A card that ended meanwhile moved for that reason: the next one is the anchor.
    /// At the top there is no place to keep, so what starts there shows.
    pub fn shift(&self, next: &Placed, offset: f32, height: f32) -> f32 {
        if offset <= 0. {
            return 0.;
        }
        self.0
            .iter()
            .filter(|(_, _, y, h)| y + h > offset && *y < offset + height)
            .find_map(|(key, active, y, _)| {
                let now = next.0.iter().find(|(k, a, ..)| k == key && a == active)?;
                Some(now.2 - y)
            })
            .unwrap_or(0.)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::opencode_chat::panels::{Child, ChildState, Shell, WorkerRun};
    use claude_switch_core::bridge::WorkerCall;

    fn child(id: &str, state: ChildState, started: i64) -> Child {
        Child { id: id.into(), state, started, ended: None, ..Child::default() }
    }

    fn shell(title: &str, state: ChildState, started: Option<i64>) -> Shell {
        Shell { id: title.into(), state, ended: None, script: false, is_call: false, title: title.into(), started }
    }

    fn names(list: &[Entry]) -> Vec<&str> {
        list.iter()
            .map(|e| match &e.key {
                Key::Child(s) | Key::Flow(s) | Key::Worker(s) | Key::Shell(s) => s.as_str(),
            })
            .collect()
    }

    #[test]
    fn what_runs_is_first_and_subagents_and_jobs_are_one_list() {
        let job = |id: &str, started| WorkerRun {
            job: id.into(),
            call: id.into(),
            input: WorkerCall::default(),
            started: Some(started),
            state: None,
        };
        let panels = PanelSnapshot {
            children: Arc::new(vec![
                child("old done", ChildState::Finished, 10),
                child("old running", ChildState::Running, 20),
                child("new done", ChildState::Failed, 40),
                child("new running", ChildState::Waiting, 50),
            ]),
            workers: vec![job("job 30", 30), job("job 60", 60)],
            ..PanelSnapshot::default()
        };
        let list = Order::default().agents(&panels, 100);
        assert_eq!(names(&list), ["new running", "old running", "job 60", "new done", "job 30", "old done"]);
    }

    #[test]
    fn a_running_shell_is_above_the_ended_ones_whatever_order_they_come_in() {
        let shells = vec![
            shell("a", ChildState::Finished, Some(10)),
            shell("b", ChildState::Finished, Some(20)),
            shell("c", ChildState::Running, Some(15)),
        ];
        let mut panels = PanelSnapshot { shells, ..PanelSnapshot::default() };
        assert_eq!(names(&Order::default().shells(&panels, 100)), ["c", "b", "a"]);
        panels.shells.reverse();
        assert_eq!(names(&Order::default().shells(&panels, 100)), ["c", "b", "a"]);
    }

    #[test]
    fn a_reported_start_replaces_the_observed_fallback() {
        let mut order = Order::default();
        let mut panels = PanelSnapshot {
            shells: vec![shell("known", ChildState::Running, Some(50)), shell("none", ChildState::Running, None)],
            ..PanelSnapshot::default()
        };
        assert_eq!(names(&order.shells(&panels, 100)), ["none", "known"]);
        assert_eq!(names(&order.shells(&panels, 150)), ["none", "known"]);
        // Something newer starts, and the start of the other turns out to be earlier than "known".
        panels.shells.push(shell("newer", ChildState::Running, Some(200)));
        panels.shells[1].started = Some(40);
        assert_eq!(names(&order.shells(&panels, 300)), ["newer", "known", "none"]);
        // An ended one that never had any time is last, not first.
        panels.shells.push(shell("lost", ChildState::Unknown, None));
        assert_eq!(names(&order.shells(&panels, 400)), ["newer", "known", "none", "lost"]);
    }
}
