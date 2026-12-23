//! The files named in a conversation held in memory (a native tab's), for its links: the check and
//! the rules of a transcript's (`file_refs`), on a thread of its own, as the window never probes a
//! path. What the conversation's writes allow is kept here on the window's side as well, so that
//! an undo counts at once, however long a check takes.
use std::sync::Mutex;
use std::time::{Duration, Instant};

use claude_switch_core::transcript::{ResultDetails, ToolCard};

use super::*;

/// An answer that grows is looked at this often, not at every piece.
const PAUSE: Duration = Duration::from_millis(500);

pub(super) struct Links {
    cwd: PathBuf,
    /// The conversation the items are of, counted afresh when all are replaced.
    pub(super) view: u64,
    /// The files outside `cwd` its writes and edits allow, by the call.
    grants: BTreeMap<ItemId, PathBuf>,
    waiting: Arc<Mutex<Waiting>>,
}

/// The items not looked at yet: of each only the newest, so a slow disk makes no backlog.
#[derive(Default)]
struct Waiting {
    view: u64,
    /// They are the whole conversation.
    fresh: bool,
    /// The thread knows there are some.
    told: bool,
    items: BTreeMap<ItemId, Item>,
    /// When each answer was last looked at.
    looked: BTreeMap<ItemId, Instant>,
}

impl Waiting {
    /// Takes the items due at `now`, and says when to ask again for those that are not.
    fn take(&mut self, now: Instant) -> (Vec<(ItemId, Item)>, Option<Duration>) {
        self.told = false;
        let (mut due, mut later, mut next) = (Vec::new(), BTreeMap::new(), None::<Duration>);
        for (id, item) in std::mem::take(&mut self.items) {
            if matches!(item.kind, ItemKind::Assistant { .. }) {
                let left =
                    self.looked.get(&id).map_or(Duration::ZERO, |&at| (at + PAUSE).saturating_duration_since(now));
                if !left.is_zero() {
                    next = Some(next.map_or(left, |n| n.min(left)));
                    later.insert(id, item);
                    continue;
                }
                self.looked.insert(id, now);
            }
            due.push((id, item));
        }
        self.items = later;
        (due, next)
    }
}

impl Links {
    /// Serves `commands` until the model is gone.
    pub(super) fn start(
        cwd: PathBuf,
        commands: mpsc::Receiver<Command>,
        events: mpsc::Sender<Event>,
        queued: Arc<AtomicBool>,
        wake: super::super::Wake,
    ) -> Self {
        let waiting = Arc::<Mutex<Waiting>>::default();
        let links = Self { cwd: cwd.clone(), view: 0, grants: BTreeMap::new(), waiting: waiting.clone() };
        let _ = std::thread::Builder::new()
            .name("conversation-files".into())
            .spawn(move || serve(&cwd, &commands, &events, &queued, &waiting, &wake));
        links
    }

    /// The conversation is `items` now. True when the thread has to be told, as in [`Self::change`].
    pub(super) fn replace(&mut self, items: &BTreeMap<ItemId, Item>) -> bool {
        self.view += 1;
        self.grants = items.iter().filter_map(|(&id, item)| Some((id, file_refs::granted(item, &self.cwd)?))).collect();
        let mut waiting = self.waiting.lock().unwrap();
        *waiting =
            Waiting { view: self.view, fresh: true, told: waiting.told, items: items.clone(), looked: BTreeMap::new() };
        !std::mem::replace(&mut waiting.told, true)
    }

    /// One item is new or changed, or gone.
    pub(super) fn change(&mut self, id: ItemId, item: Option<Item>) -> bool {
        match item.as_ref().and_then(|item| file_refs::granted(item, &self.cwd)) {
            Some(path) => drop(self.grants.insert(id, path)),
            None => drop(self.grants.remove(&id)),
        }
        let gone = || ItemKind::Notice { kind: NoticeKind::Thought, text: String::new() };
        let item = item.unwrap_or_else(|| Item { timestamp: None, kind: gone() });
        let mut waiting = self.waiting.lock().unwrap();
        waiting.items.insert(id, item);
        !std::mem::replace(&mut waiting.told, true)
    }

    pub(super) fn allows(&self, file: &NamedFile) -> bool {
        !file.needs_grant(&self.cwd) || self.grants.values().any(|path| path == file.path())
    }
}

fn serve(
    cwd: &Path,
    commands: &mpsc::Receiver<Command>,
    events: &mpsc::Sender<Event>,
    queued: &AtomicBool,
    waiting: &Mutex<Waiting>,
    wake: &super::super::Wake,
) {
    let mut refs = file_refs::FileRefs::default();
    let mut next = None;
    loop {
        let first = match next {
            None => commands.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            Some(pause) => commands.recv_timeout(pause),
        };
        if matches!(first, Err(mpsc::RecvTimeoutError::Disconnected)) {
            return;
        }
        let mut poll = false;
        for command in first.into_iter().chain(commands.try_iter()) {
            if matches!(command, Command::Poll) {
                poll = true;
                queued.store(false, Ordering::Release);
            }
        }
        let (view, fresh, items) = {
            let mut waiting = waiting.lock().unwrap();
            let (items, later) = waiting.take(Instant::now());
            next = later;
            (waiting.view, std::mem::take(&mut waiting.fresh), items)
        };
        if items.is_empty() && !fresh && !poll {
            continue;
        }
        let saved = items.iter().map(|(id, item)| (*id, saved_paths(item))).collect::<BTreeMap<_, _>>();
        let extra = |id| saved.get(&id).cloned().unwrap_or_default();
        // Files come and go without a record: all are looked at again, but only on a poll.
        let files = refs.update(fresh, &items, cwd, extra, if poll { usize::MAX } else { 0 });
        if !files.is_empty() {
            if events.send(Event::Files(view, files)).is_err() {
                return;
            }
            wake();
        }
    }
}

/// The files a finished call says it saved, in the part of its output that is shown.
fn saved_paths(item: &Item) -> Vec<String> {
    match &item.kind {
        ItemKind::Tool { state: ToolState::Ok, card: Some(ToolCard::Shell { result, .. }), .. } => {
            ResultDetails { text: result.join("\n"), timestamp: None }.saved_paths().map(str::to_owned).collect()
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(text: &str) -> Item {
        Item { timestamp: None, kind: ItemKind::Assistant { markdown: text.into(), thought: false } }
    }

    #[test]
    fn a_growing_answer_is_looked_at_now_and_then_and_whole_at_the_end() {
        let start = Instant::now();
        let id = ItemId { offset: 1, block: 0 };
        let mut waiting = Waiting::default();
        let (mut looks, mut text) = (Vec::new(), String::new());
        // Two seconds of pieces, one every 10 ms, each taken at once.
        for piece in 0..200 {
            text.push_str("piece ");
            waiting.items.insert(id, answer(&text));
            looks.extend(waiting.take(start + Duration::from_millis(piece * 10)).0);
            assert!(waiting.items.len() <= 1);
        }
        assert_eq!(looks.len(), 4, "once every {PAUSE:?}");
        let now = start + Duration::from_millis(1_990);
        let (none, next) = waiting.take(now);
        assert!(none.is_empty());
        assert_eq!(waiting.take(now + next.unwrap()).0, [(id, answer(&text))], "the end is not missed");
        assert!(waiting.take(now + PAUSE * 4).1.is_none());

        // A call is never held back: its write may allow a link, or its undo take one away.
        let call = || Item { timestamp: None, kind: ItemKind::Notice { kind: NoticeKind::Thought, text: "x".into() } };
        for _ in 0..2 {
            waiting.items.insert(ItemId { offset: 2, block: 0 }, call());
            assert_eq!(waiting.take(now).0.len(), 1);
        }
    }

    #[test]
    fn a_new_piece_does_not_look_at_the_other_items_again() {
        let dir = crate::testing::Scratch::created("cs-links-recheck");
        std::fs::write(dir.join("notes.md"), "x").unwrap();
        let (one, two) = (ItemId { offset: 1, block: 0 }, ItemId { offset: 2, block: 0 });
        let mut refs = file_refs::FileRefs::default();
        let none = |_| Vec::new();
        assert_eq!(refs.update(true, &[(one, answer("See `notes.md`."))], &dir, none, 0).len(), 1);
        std::fs::remove_file(dir.join("notes.md")).unwrap();
        assert!(refs.update(false, &[(two, answer("More"))], &dir, none, 0).is_empty());
        assert_eq!(refs.update(false, &[], &dir, none, usize::MAX), [(one, Files::new())]);
    }
}
