//! Undo, undo further back, Redo, sending, hand edits, reopening and saves that stop part way, in
//! random order, against a model of what each file must hold and which files must be named.
//!
//! An undo with files names every file the undone turns changed that it leaves alone, as someone
//! else changed it: between or after those turns, or since an earlier undo put it back. Redo names
//! every file that an undo put back, or was to when it stopped, and that was changed since, named
//! before or not. What an undo that stopped was still to do to a file nobody changed counts until the
//! next one decides on it anew. Opening Switch again changes neither list, but for one case that is not
//! tried here: a file the user saves while an undo runs, whose end is then not saved, is named by that
//! undo only, and by Redo too once Switch was opened again.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::Ordering;

use super::tests::{fill_disk, stop_before};
use super::*;

const SEED: u64 = 0x5EED_2026_1225;
const CASES: u64 = 80;
const THREADS: u64 = 4;
const STEPS: usize = 30;
const FILES: usize = 4;

type Text = Option<String>;

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % n as u64) as usize
    }
}

/// What a turn did to a file.
struct Touch {
    file: usize,
    before: Text,
    after: Text,
    /// The user changed it between two writes of the turn.
    by_hand: bool,
}

struct Turn {
    anchor: String,
    touches: Vec<Touch>,
}

/// A file that the staged undo put back.
#[derive(Clone)]
struct Back {
    /// To before this turn.
    to: usize,
    left: Text,
    /// What it held before the first undo.
    origin: Text,
}

struct Case {
    seed: u64,
    rng: Rng,
    dir: tempfile::TempDir,
    undo: Option<Undo>,
    turns: Vec<Turn>,
    made: usize,
    /// What each file must hold.
    now: [Text; FILES],
    back: [Option<Back>; FILES],
    /// The first undone turn, and every file as it was before the first undo.
    staged: Option<(usize, [Text; FILES])>,
    /// Changed by the user since the first undo.
    edited: [bool; FILES],
    /// What a file held that an undo was to put back when it stopped before it.
    planned: [Text; FILES],
    steps: Vec<String>,
}

impl Drop for Case {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("seed {:#x}\n  {}", self.seed, self.steps.join("\n  "));
        }
    }
}

impl Case {
    fn new(seed: u64) -> Case {
        let dir = tempfile::tempdir().unwrap();
        let undo = Some(Undo::open(dir.path().join("u")));
        let mut case = Case {
            seed,
            rng: Rng(seed),
            dir,
            undo,
            turns: Vec::new(),
            made: 0,
            now: Default::default(),
            back: Default::default(),
            staged: None,
            edited: [false; FILES],
            planned: Default::default(),
            steps: Vec::new(),
        };
        case.by_hand(0);
        case.by_hand(1);
        case
    }

    fn undo(&self) -> &Undo {
        self.undo.as_ref().unwrap()
    }

    fn path(&self, file: usize) -> PathBuf {
        self.dir.path().join(format!("f{file}"))
    }

    fn on_disk(&self) -> [Text; FILES] {
        std::array::from_fn(|file| std::fs::read_to_string(self.path(file)).ok())
    }

    fn text(&mut self, by: &str) -> String {
        self.made += 1;
        format!("{by} {}\n", self.made)
    }

    fn by_hand(&mut self, file: usize) {
        let text = (self.now[file].is_none() || self.rng.below(4) > 0).then(|| self.text("by hand"));
        self.steps.push(format!("the user changes f{file} to {text:?}"));
        match &text {
            Some(text) => std::fs::write(self.path(file), text).unwrap(),
            None => std::fs::remove_file(self.path(file)).unwrap(),
        }
        self.now[file] = text;
        self.edited[file] = true;
    }

    fn turn(&mut self) {
        self.made += 1;
        let anchor = format!("turn {}", self.made);
        self.steps.push(anchor.clone());
        let mut touches: Vec<Touch> = Vec::new();
        for _ in 0..=self.rng.below(4) {
            let file = self.rng.below(FILES);
            if self.rng.below(8) == 0 {
                self.by_hand(file);
            }
            let (path, text) = (self.path(file), self.text("agent"));
            self.steps.push(format!("  writes f{file}: {text:?}"));
            self.undo().before_change(&anchor, &path).unwrap();
            std::fs::write(&path, &text).unwrap();
            self.undo().after_change(&anchor, &path, text.as_bytes());
            let before = self.now[file].replace(text.clone());
            match touches.iter_mut().find(|t| t.file == file) {
                Some(touch) => {
                    touch.by_hand |= touch.after != before;
                    touch.after = Some(text);
                }
                None => touches.push(Touch { file, before, after: Some(text), by_hand: false }),
            }
        }
        self.turns.push(Turn { anchor, touches });
    }

    /// What an undo to turn `to` does to a file: `None`, nothing; `Some(None)`, it keeps it; else the
    /// turn it goes back to and what it held then.
    fn goes_back(&self, file: usize, to: usize) -> Option<Option<(usize, Text)>> {
        let end = self.back[file].as_ref().map_or(self.turns.len(), |back| back.to);
        let turns = self.turns.iter().enumerate().take(end).skip(to);
        let touches: Vec<_> =
            turns.flat_map(|(i, t)| t.touches.iter().filter(|t| t.file == file).map(move |t| (i, t))).collect();
        let ((first, touch), (_, last)) = (touches.first()?, touches.last()?);
        let agents = touches.iter().all(|(_, t)| !t.by_hand)
            && touches.windows(2).all(|w| w[0].1.after == w[1].1.before)
            && last.after == self.now[file];
        Some(agents.then(|| (*first, touch.before.clone())))
    }

    fn put_back(&mut self, file: usize, to: usize, text: Text) {
        let was = self.now[file].clone();
        let origin = self.back[file].take().map_or(was, |back| back.origin);
        self.back[file] = Some(Back { to, left: text.clone(), origin });
        self.planned[file] = None;
        self.now[file] = text;
    }

    fn reopen(&mut self) {
        self.steps.push("  Switch is opened again".into());

        self.undo = None;
        let undo = Undo::open(self.dir.path().join("u"));
        undo.forget_staged_unless(|anchor| self.turns.iter().any(|t| t.anchor == anchor));
        assert_eq!(undo.staged().is_some(), self.staged.is_some());
        self.undo = Some(undo);
    }

    fn undo_to(&mut self, to: usize) {
        let files = self.rng.below(3) > 0;
        // A save that fails: the first, or the last, with Switch closed after it or not.
        let how = ["", "", "", "stops", "stops", "ends unsaved", "ends unsaved and closes", "cannot start"]
            [self.rng.below(8)];
        let anchors: Vec<_> = self.turns[to..].iter().map(|t| t.anchor.clone()).collect();
        self.steps.push(format!("undo to {}, files: {files} {how}", anchors[0]));
        let plan: Vec<_> = (0..FILES).map(|file| files.then(|| self.goes_back(file, to)).flatten()).collect();
        let left_alone = |file: &usize| plan[*file] == Some(None) || self.changed_since(*file);
        let named: Vec<_> = (0..FILES).filter(left_alone).map(|file| self.path(file)).collect();
        match how {
            "stops" => {
                let at = self.rng.below(3);
                stop_before(self.undo(), at);
            }
            "ends unsaved" | "ends unsaved and closes" => fill_disk(self.undo()),
            "cannot start" => self.undo().disk_full.store(true, Ordering::Relaxed),
            _ => {}
        }
        let result = catch_unwind(AssertUnwindSafe(|| self.undo().stage(&anchors[0], &anchors, files)));
        *self.undo().meanwhile.lock().unwrap() = None;
        self.undo().disk_full.store(false, Ordering::Relaxed);
        if how == "cannot start" {
            result.unwrap().unwrap_err();
            return;
        }
        if self.staged.is_none() {
            self.staged = Some((to, self.now.clone()));
            self.edited = [false; FILES];
            self.planned = Default::default();
        }
        self.staged.as_mut().unwrap().0 = to;
        let stopped = result.is_err();
        for file in (0..FILES).filter(|_| files) {
            if !self.changed_since(file) {
                self.planned[file] = None;
            }
        }
        let disk = self.on_disk();
        for (file, plan) in plan.iter().enumerate() {
            let Some(Some((to, text))) = plan else { continue };
            // One that the undo did not come to is still as it was.
            if stopped && disk[file] == self.now[file] {
                self.planned[file] = disk[file].clone();
            } else {
                self.put_back(file, *to, text.clone());
            }
        }
        if stopped || how == "ends unsaved and closes" {
            self.reopen();
        }
        if let Ok(staged) = result
            && files
        {
            let files = staged.unwrap().files.into_iter();
            let mut said: Vec<_> = files.filter(|f| !f.changed()).map(|f| f.path).collect();
            said.sort();
            assert_eq!(said, named, "the files the undo names");
        }
    }

    /// Whether a file was changed since an undo put it back, or was to when it stopped.
    fn changed_since(&self, file: usize) -> bool {
        match &self.back[file] {
            Some(back) => back.left != self.now[file],
            None => self.planned[file].is_some() && self.planned[file] != self.now[file],
        }
    }

    fn redo(&mut self) {
        let stops = self.rng.below(4) == 0;
        self.steps.push(format!("redo, stops: {stops}"));
        if stops {
            let at = self.rng.below(3);
            stop_before(self.undo(), at);
        }
        let named: Vec<_> = (0..FILES).filter(|f| self.changed_since(*f)).map(|f| self.path(f)).collect();
        let result = catch_unwind(AssertUnwindSafe(|| self.undo().redo(true)));
        *self.undo().meanwhile.lock().unwrap() = None;
        let disk = self.on_disk();
        for (file, disk) in disk.iter().enumerate() {
            let Some(back) = self.back[file].clone() else { continue };
            if back.left == self.now[file] && (result.is_ok() || *disk != self.now[file]) {
                self.now[file] = back.origin;
                self.back[file] = None;
                self.planned[file] = None;
            }
        }
        let Ok(said) = result else { return self.reopen() };
        let mut said = said.unwrap();
        said.sort();
        assert_eq!(said, named, "the files Redo names");
        self.back = Default::default();
        self.planned = Default::default();
        let (_, before) = self.staged.take().unwrap();
        for (file, before) in before.into_iter().enumerate().filter(|(file, _)| !self.edited[*file]) {
            assert_eq!(disk[file], before, "f{file} is as it was before the first undo");
        }
    }

    /// The next prompt makes the undo final.
    fn send(&mut self) {
        self.steps.push("the undo is made final".into());
        let (at, _) = self.staged.take().unwrap();
        let undone: Vec<_> = self.turns.drain(at..).map(|t| t.anchor).collect();
        self.undo().commit(&undone).unwrap();
        self.back = Default::default();
        self.planned = Default::default();
    }

    fn step(&mut self) {
        match (self.rng.below(10), self.staged.as_ref().map(|(at, _)| *at)) {
            (0..=1, _) => {
                let file = self.rng.below(FILES);
                self.by_hand(file);
            }
            (2, _) => self.reopen(),
            (3..=6, None) => self.turn(),
            (3..=7, Some(at)) if at > 0 => {
                // Mostly not far, so that several undos follow each other.
                let to = at - 1 - self.rng.below(at).min(self.rng.below(at));
                self.undo_to(to);
            }
            (_, None) if !self.turns.is_empty() => {
                let to = self.turns.len() - 1 - self.rng.below(self.turns.len()).min(self.rng.below(self.turns.len()));
                self.undo_to(to);
            }
            (8, Some(_)) => self.send(),
            (_, Some(_)) => self.redo(),
            _ => self.turn(),
        }
        assert_eq!(self.on_disk(), self.now, "what the files hold");
    }
}

/// `UNDO_CASES` runs more of them.
#[test]
fn files_hold_what_a_simple_model_says_after_any_undos_and_redos() {
    let cases = std::env::var("UNDO_CASES").ok().and_then(|n| n.parse().ok()).unwrap_or(CASES);
    let run = |case| {
        let mut case = Case::new(SEED + case);
        for _ in 0..STEPS {
            case.step();
        }
    };
    std::thread::scope(|scope| {
        for first in 0..THREADS {
            scope.spawn(move || (first..cases).step_by(THREADS as usize).for_each(run));
        }
    });
}
