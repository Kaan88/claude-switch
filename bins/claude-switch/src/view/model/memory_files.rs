//! The files named in a conversation held in memory (a native tab's), for its links: the check and
//! the rules of a transcript's (`file_refs`), on a thread of its own, as the window never probes a
//! path. The same thread reads a file for the viewer.
use claude_switch_core::transcript::{ResultDetails, ToolCard};

use super::*;

/// Serves `commands` until the model is gone.
pub(super) fn start(
    cwd: PathBuf,
    commands: mpsc::Receiver<Command>,
    events: mpsc::Sender<Event>,
    queued: Arc<AtomicBool>,
    wake: super::super::Wake,
) {
    let _ = std::thread::Builder::new().name("conversation-files".into()).spawn(move || {
        let mut refs = file_refs::FileRefs::default();
        let mut view = 0;
        while let Ok(first) = commands.recv() {
            let mut reset = false;
            let mut items = BTreeMap::new();
            // An answer arrives in many pieces: only the newest of each item is checked.
            for command in std::iter::once(first).chain(commands.try_iter()) {
                match command {
                    Command::Items(of, fresh, batch) => {
                        view = of;
                        if fresh {
                            reset = true;
                            items.clear();
                        }
                        items.extend(batch);
                    }
                    Command::Poll => queued.store(false, Ordering::Release),
                    Command::Markdown(g, ticket, file) => {
                        if events.send(Event::Markdown(g, ticket, documents::read(&file))).is_err() {
                            return;
                        }
                        wake();
                    }
                    _ => {}
                }
            }
            let saved = items.iter().map(|(&id, item)| (id, saved_paths(item))).collect::<BTreeMap<_, _>>();
            let items = items.into_iter().collect::<Vec<_>>();
            let files = refs.update(reset, &items, &cwd, |id| saved.get(&id).cloned().unwrap_or_default());
            if !files.is_empty() {
                if events.send(Event::Files(view, files)).is_err() {
                    return;
                }
                wake();
            }
        }
    });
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
