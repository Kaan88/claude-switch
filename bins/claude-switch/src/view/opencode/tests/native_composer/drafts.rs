//! Drafts that an old prompt (Up, Ctrl+R, a starter) took the place of. Whatever the user typed
//! stays reachable with Ctrl+Z and Ctrl+Y, with its cards, files and pictures.

use std::time::{Duration, Instant};

use claude_switch_core::transcript::Picture;
use mdshared_ui::keys::{KeyName, Mods};

use super::{FakePort, OpenCodePane, Update, ctrl, pane_with_prompts, press};
use crate::opencode_chat::types::PromptText;
use crate::opencode_chat_tab::ChatPane;

const LINES: &str = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl";

fn undo(pane: &mut OpenCodePane) -> String {
    press(pane, KeyName::Char('z'), ctrl());
    pane.composer.text().to_owned()
}

fn redo(pane: &mut OpenCodePane) -> String {
    press(pane, KeyName::Char('y'), ctrl());
    pane.composer.text().to_owned()
}

/// "draft one" is set aside: the old prompt that took its place was sent.
fn first_draft_set_aside() -> (OpenCodePane, FakePort) {
    let (mut pane, port) = pane_with_prompts(&["old prompt"]);
    pane.text("draft one", Instant::now());
    press(&mut pane, KeyName::Up, Mods::default());
    press(&mut pane, KeyName::Enter, Mods::default());
    assert_eq!(pane.composer.text(), "");
    (pane, port)
}

#[test]
fn redo_brings_back_a_newer_draft_after_undo_went_on_to_an_older_one() {
    let (mut pane, _port) = first_draft_set_aside();
    pane.text("draft two", Instant::now());
    assert_eq!(undo(&mut pane), "");
    assert_eq!(undo(&mut pane), "draft one");
    redo(&mut pane);
    assert_eq!(redo(&mut pane), "draft two");
}

/// The edited old prompt is refused and comes back. Taken out again with Ctrl+Z, it is not lost.
#[test]
fn a_refused_prompt_is_still_there_after_undo_went_on_to_the_draft() {
    let (mut pane, port) = first_draft_set_aside();
    port.push(Update::PutBack { id: "m1".into(), text: "refused prompt".into() });
    pane.drain();
    assert_eq!(pane.composer.text(), "refused prompt");
    assert_eq!(undo(&mut pane), "");
    assert_eq!(undo(&mut pane), "draft one");
    redo(&mut pane);
    assert_eq!(redo(&mut pane), "refused prompt");
}

#[test]
fn redo_brings_back_the_edit_of_a_recalled_prompt() {
    let (mut pane, _port) = pane_with_prompts(&["old prompt"]);
    pane.text("draft one", Instant::now());
    press(&mut pane, KeyName::Up, Mods::default());
    pane.text("rewritten ", Instant::now());
    assert_eq!(undo(&mut pane), "old prompt");
    assert_eq!(undo(&mut pane), "draft one");
    assert_eq!(redo(&mut pane), "old prompt");
    assert_eq!(redo(&mut pane), "rewritten old prompt");
}

/// An edit after Ctrl+Z went on to an older draft must not drop the newer one.
#[test]
fn an_edit_of_an_older_draft_keeps_the_newer_one_with_its_cards() {
    let (mut pane, _port) = first_draft_set_aside();
    pane.text("draft two ", Instant::now());
    let _ = pane.paste(LINES, None, Instant::now());
    let picture = Picture::inline("image/png", vec![1, 2, 3]);
    pane.composer.put_back(&PromptText { pictures: vec![picture].into(), ..Default::default() });
    let two = pane.composer.prompt();
    assert_eq!((two.pastes.len(), two.pictures.len()), (1, 1));
    press(&mut pane, KeyName::Home, ctrl());
    press(&mut pane, KeyName::Up, Mods::default());
    assert_eq!(pane.composer.text(), "old prompt");
    press(&mut pane, KeyName::Escape, Mods::default());
    assert_eq!(pane.composer.prompt(), two);
    let mut steps = 0;
    while undo(&mut pane) != "draft one" {
        steps += 1;
        assert!(steps < 20, "{:?}", pane.composer.text());
    }
    pane.text("x", Instant::now());
    assert!(pane.composer.text().contains('x') && pane.composer.text().len() == "draft one".len() + 1);
    let mut found = false;
    for key in ['z', 'y'] {
        for _ in 0..30 {
            press(&mut pane, KeyName::Char(key), ctrl());
            found |= pane.composer.prompt() == two;
        }
    }
    assert!(found, "the newer draft with its card and picture is gone");
}

#[test]
fn a_draft_keeps_its_undo_steps_over_up_and_escape() {
    let (mut pane, _port) = pane_with_prompts(&["old prompt"]);
    pane.text("first", Instant::now());
    let _ = pane.paste(" second", None, Instant::now());
    let _ = pane.paste(" third", None, Instant::now());
    assert_eq!(undo(&mut pane), "first second");
    press(&mut pane, KeyName::Up, Mods::default());
    if pane.composer.text() != "old prompt" {
        press(&mut pane, KeyName::Up, Mods::default());
    }
    assert_eq!(pane.composer.text(), "old prompt");
    press(&mut pane, KeyName::Escape, Mods::default());
    assert_eq!(pane.composer.text(), "first second");
    assert_eq!(undo(&mut pane), "first");
    assert_eq!(redo(&mut pane), "first second");
    assert_eq!(redo(&mut pane), "first second third");
}

/// What a dropped file is gets known while an old prompt is shown. The draft it belongs to takes
/// the path, or the failure, as the box itself does.
#[test]
fn a_file_dropped_before_up_reaches_the_draft_that_was_set_aside() {
    let dir = std::env::temp_dir().join(format!("cs-aside-file-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (notes, broken) = (dir.join("aside-notes.txt"), dir.join("broken.png"));
    std::fs::write(&notes, "notes").unwrap();
    std::fs::write(&broken, b"\x89PNG\r\n\x1a\nnot a valid png body").unwrap();
    for (file, fails) in [(notes, false), (broken, true)] {
        let (mut pane, _port) = pane_with_prompts(&["old prompt"]);
        pane.text("read this", Instant::now());
        pane.composer.attach_files(std::slice::from_ref(&file));
        pane.key(Some(&KeyName::Up), Mods::default(), None, false, Instant::now());
        assert_eq!(pane.composer.text(), "old prompt");
        let deadline = Instant::now() + Duration::from_secs(3);
        while pane.composer.unsaved_pictures() && Instant::now() < deadline {
            pane.composer.collect_pictures();
            std::thread::yield_now();
        }
        pane.key(Some(&KeyName::Escape), Mods::default(), None, false, Instant::now());
        assert!(!pane.composer.unsaved_pictures(), "fails={fails}: the chip is looked at for ever");
        let saved = ChatPane::draft(&pane).unwrap().prompt;
        assert!(saved.full.contains("read this"));
        if fails {
            assert!(pane.composer.picture_issue().is_some_and(|why| why.starts_with("Remove")));
            assert!(pane.composer.limit_notice().is_some(), "the reason is said with the draft");
        } else {
            assert_eq!(pane.composer.picture_issue(), None);
            assert!(saved.full.contains("aside-notes.txt"), "{:?}", saved.full);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Redo must not put another draft where an old prompt is shown: leaving the old prompt would
/// drop it. However the old prompt is left, both drafts are still there.
#[test]
fn redo_while_an_old_prompt_is_shown_does_not_lose_the_newer_draft() {
    for (redo_by_menu, leave) in
        [(false, "escape"), (true, "escape"), (false, "down"), (false, "undo"), (false, "back")]
    {
        let (mut pane, port) = first_draft_set_aside();
        pane.text("draft two ", Instant::now());
        let _ = pane.paste(LINES, None, Instant::now());
        let picture = Picture::inline("image/png", vec![1, 2, 3]);
        pane.composer.put_back(&PromptText { pictures: vec![picture].into(), ..Default::default() });
        let two = pane.composer.prompt();
        for _ in 0..10 {
            if undo(&mut pane) == "draft one" {
                break;
            }
        }
        assert_eq!(pane.composer.text(), "draft one");
        press(&mut pane, KeyName::Home, ctrl());
        press(&mut pane, KeyName::Up, Mods::default());
        assert_eq!(pane.composer.text(), "old prompt");
        for _ in 0..4 {
            if redo_by_menu {
                pane.composer.menu_undo(false);
            } else {
                redo(&mut pane);
            }
        }
        assert_eq!(pane.composer.text(), "old prompt", "{leave}");
        match leave {
            "escape" => press(&mut pane, KeyName::Escape, Mods::default()),
            "down" => {
                press(&mut pane, KeyName::End, ctrl());
                press(&mut pane, KeyName::Down, Mods::default());
            }
            "undo" => {
                undo(&mut pane);
            }
            _ => {
                port.push(Update::PutBack { id: "m9".into(), text: "came back".into() });
                pane.drain();
                assert_eq!(undo(&mut pane), "draft one", "{leave}");
                // The message that came back is a newer step of draft one; go on to draft two.
                redo(&mut pane);
            }
        }
        assert!(pane.composer.text().starts_with("draft one"), "{leave}");
        let mut found = false;
        for key in ['y', 'z', 'y'] {
            for _ in 0..12 {
                press(&mut pane, KeyName::Char(key), ctrl());
                found |= pane.composer.prompt() == two;
            }
        }
        assert!(found, "{leave}: the newer draft with its card and picture is gone");
    }
}

/// Undo and Redo leave an old prompt that is still loading: it must not take the box afterwards.
#[test]
fn undo_and_redo_give_up_an_old_prompt_that_is_still_loading() {
    for (back, by_menu) in [(true, false), (false, false), (true, true), (false, true)] {
        let (mut pane, port) = pane_with_prompts(&["old prompt"]);
        let mut status = super::native_status();
        status.session = Some("sess-drafts".into());
        status.has_earlier = true;
        port.push_status(status);
        pane.drain();
        let _ = pane.paste("first", None, Instant::now());
        let _ = pane.paste(" second", None, Instant::now());
        let _ = pane.paste(" third", None, Instant::now());
        undo(&mut pane);
        press(&mut pane, KeyName::Home, ctrl());
        press(&mut pane, KeyName::Up, Mods::default());
        press(&mut pane, KeyName::Up, Mods::default());
        assert!(pane.composer.recall_waiting());
        // Back in the draft: the page is asked for again from there.
        press(&mut pane, KeyName::Escape, Mods::default());
        pane.composer.wait_for_earlier(0, u64::MAX - 1);
        assert!(pane.composer.recall_waiting());
        if by_menu {
            pane.composer.menu_undo(back);
        } else {
            press(&mut pane, KeyName::Char(if back { 'z' } else { 'y' }), ctrl());
        }
        assert_eq!(pane.composer.text(), if back { "first" } else { "first second third" });
        assert!(!pane.composer.recall_waiting(), "back={back}, menu={by_menu}");
    }
}

/// A path starts with `/` on Linux and macOS, as a command does. With no command to offer, the menu
/// leaves Up to the earlier prompts.
#[test]
fn up_recalls_a_prompt_from_a_draft_that_is_only_a_path() {
    let (mut pane, _) = pane_with_prompts(&["old prompt"]);
    let path = "/tmp/no-such-command-folder/notes.txt";
    let _ = pane.paste(path, None, Instant::now());
    press(&mut pane, KeyName::Home, ctrl());
    press(&mut pane, KeyName::Up, Mods::default());
    assert_eq!(pane.composer.text(), "old prompt");
    press(&mut pane, KeyName::Escape, Mods::default());
    assert_eq!(pane.composer.text(), path);
}

mod model {
    //! What the message box has to keep, written out plainly: every text, card, picture and file
    //! has a name of its own, and a draft is the steps that brought them in.
    use std::collections::BTreeSet;

    pub type Names = BTreeSet<String>;

    #[derive(Clone, Default, Debug)]
    pub struct Draft {
        /// The old prompt this draft was made from.
        pub base: Names,
        pub steps: Vec<Names>,
        pub done: usize,
        /// Dropped files, which are no steps.
        pub loose: Names,
    }

    impl Draft {
        pub fn shown(&self) -> Names {
            self.base.iter().chain(self.steps[..self.done].iter().flatten()).chain(&self.loose).cloned().collect()
        }

        fn kept(&self) -> bool {
            !self.base.is_empty() || !self.steps.is_empty() || !self.loose.is_empty()
        }
    }

    #[derive(Default, Debug)]
    pub struct Boxed {
        pub draft: Draft,
        /// The old prompt shown in place of `draft`: which one, `None` for one from Ctrl+R.
        pub old: Option<(Option<usize>, Names)>,
        pub before: Vec<Draft>,
        pub after: Vec<Draft>,
    }

    impl Boxed {
        pub fn shown(&self) -> Names {
            self.old.as_ref().map_or_else(|| self.draft.shown(), |(_, names)| names.clone())
        }

        /// The text in the box changes, or is sent: an old prompt becomes a draft of its own.
        fn own(&mut self) {
            self.before.append(&mut self.after);
            if let Some((_, base)) = self.old.take() {
                let aside = std::mem::replace(&mut self.draft, Draft { base, ..Draft::default() });
                self.before.extend(aside.kept().then_some(aside));
            }
        }

        pub fn step(&mut self, names: Names) {
            self.own();
            let done = self.draft.done;
            self.draft.steps.truncate(done);
            self.draft.steps.push(names);
            self.draft.done += 1;
        }

        pub fn attach(&mut self, name: String) {
            self.own();
            self.draft.loose.insert(name);
        }

        pub fn come_back(&mut self, text: Names, picture: Option<String>) {
            self.old = None;
            if text.is_empty() {
                // The text did not change: what Redo had, it still has.
                self.draft.steps.insert(self.draft.done, picture.into_iter().collect());
                self.draft.done += 1;
            } else {
                self.step(text.into_iter().chain(picture).collect());
            }
        }

        pub fn sent(&mut self) -> Names {
            let names = self.shown();
            self.own();
            self.draft = Draft::default();
            names
        }

        pub fn undo(&mut self) {
            if self.old.take().is_some() {
            } else if self.draft.done > 0 {
                self.draft.done -= 1;
            } else if let Some(d) = self.before.pop() {
                let now = std::mem::replace(&mut self.draft, d);
                self.after.extend(now.kept().then_some(now));
            }
        }

        pub fn redo(&mut self) {
            if self.old.is_some() {
            } else if self.draft.done < self.draft.steps.len() {
                self.draft.done += 1;
            } else if let Some(d) = self.after.pop() {
                let now = std::mem::replace(&mut self.draft, d);
                self.before.extend(now.kept().then_some(now));
            }
        }
    }
}

/// Every draft the user did not send stays in exactly one place, whole, whatever keys come in
/// whatever order, and Ctrl+Z and Ctrl+Y still reach it.
#[test]
fn randomised_drafts_are_never_lost() {
    let dir = std::env::temp_dir().join(format!("cs-draft-files-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for seed in 0..300 {
        drafts_run(seed, &dir);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Which of `names` a draft holds: in its text, as a picture or as a file not looked at yet.
fn found(names: &[String], (prompt, paths): (PromptText, Vec<std::path::PathBuf>)) -> model::Names {
    let has = |n: &&String| {
        prompt.full.contains(n.as_str())
            || paths.iter().any(|p| p.to_string_lossy().contains(n.as_str()))
            || prompt.pictures.iter().any(|p| p.bytes() == Some(n.as_bytes()))
    };
    names.iter().filter(has).cloned().collect()
}

fn drafts_run(seed: u64, dir: &std::path::Path) {
    use model::{Boxed, Names};
    const OLD: [&str; 3] = ["o901z", "o902z", "o903z"];
    let (mut pane, port) = pane_with_prompts(&OLD);
    let (mut state, mut names, mut trace) = (seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1, Vec::new(), Vec::new());
    names.extend(OLD.map(str::to_owned));
    let mut roll = |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) % n
    };
    let key = |pane: &mut OpenCodePane, name: KeyName, mods: Mods| {
        pane.key(Some(&name), mods, None, false, Instant::now());
    };
    let settle = |pane: &mut OpenCodePane| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while pane.composer.unsaved_pictures() {
            pane.composer.collect_pictures();
            assert!(Instant::now() < deadline, "a dropped file is looked at for ever");
            std::thread::yield_now();
        }
    };
    let picture = |name: &str| Picture::inline("image/png", name.as_bytes().to_vec());
    let one = |name: &String| Names::from([name.clone()]);
    let mut model = Boxed::default();
    // Undo and Redo come in bursts: one key alone seldom gets from one draft to another.
    let (mut burst, mut last) = (0, 0);
    for step in 0..60 {
        let name = |kind: char| format!("{kind}{step:03}z");
        let op = if burst > 0 { last } else { roll(18) };
        burst = if burst > 0 {
            burst - 1
        } else if (12..=15).contains(&op) {
            roll(7)
        } else {
            0
        };
        last = op;
        trace.push(op);
        match op {
            0..=3 => {
                let word = name('w');
                let _ = pane.paste(&format!(" {word}"), None, Instant::now());
                model.step(one(&word));
                names.push(word);
            }
            4 => {
                let card = name('c');
                let _ = pane.paste(&format!("{card}\n{LINES}"), None, Instant::now());
                model.step(one(&card));
                names.push(card);
            }
            5 => {
                let file = name('f');
                let path = dir.join(format!("{seed}-{file}.txt"));
                std::fs::write(&path, "notes").unwrap();
                pane.composer.attach_files(&[path]);
                model.attach(file.clone());
                names.push(file);
            }
            6 => {
                // A message comes back: with text, with a picture, or with both.
                let (text, pic) = (name('r'), name('p'));
                let kind = roll(3);
                let words = if kind == 1 { String::new() } else { text.clone() };
                let pictures = if kind == 0 { Vec::new() } else { vec![picture(&pic)] };
                let back = PromptText { full: words.clone(), pictures: pictures.into(), ..Default::default() };
                port.push(Update::PutBack { id: format!("back-{step}"), text: back });
                pane.drain();
                let text_names = if words.is_empty() { Names::new() } else { one(&text) };
                model.come_back(text_names, (kind != 0).then(|| pic.clone()));
                names.extend([text, pic]);
            }
            7 | 8 => {
                key(&mut pane, KeyName::Home, ctrl());
                key(&mut pane, KeyName::Up, Mods::default());
                let at = match &model.old {
                    Some((Some(i), _)) => i.saturating_sub(1),
                    _ => OLD.len() - 1,
                };
                model.old = Some((Some(at), Names::from([OLD[at].to_owned()])));
            }
            9 => {
                key(&mut pane, KeyName::End, ctrl());
                key(&mut pane, KeyName::Down, Mods::default());
                model.old = match model.old.take() {
                    Some((Some(i), _)) if i + 1 < OLD.len() => {
                        Some((Some(i + 1), Names::from([OLD[i + 1].to_owned()])))
                    }
                    _ => None,
                };
            }
            10 => {
                key(&mut pane, KeyName::Escape, Mods::default());
                model.old = None;
            }
            11 => {
                key(&mut pane, KeyName::Char('r'), ctrl());
                key(&mut pane, KeyName::Enter, Mods::default());
                model.old = Some((None, Names::from([OLD[2].to_owned()])));
            }
            12 | 13 => {
                if op == 12 {
                    key(&mut pane, KeyName::Char('z'), ctrl());
                } else {
                    pane.composer.menu_undo(true);
                }
                model.undo();
            }
            14 | 15 => {
                if op == 14 {
                    key(&mut pane, KeyName::Char('y'), ctrl());
                } else {
                    pane.composer.menu_undo(false);
                }
                model.redo();
            }
            _ => {
                settle(&mut pane);
                let refused = op == 17;
                let sent = pane.composer.prompt();
                if model.shown().is_empty() {
                    continue;
                }
                port.set_reject_sends(refused);
                key(&mut pane, KeyName::Enter, Mods::default());
                port.set_reject_sends(false);
                let had = model.sent();
                if refused {
                    let (pics, text): (Names, Names) = had.into_iter().partition(|n| n.starts_with('p'));
                    assert_eq!(pics.len(), sent.pictures.len());
                    if text.is_empty() {
                        model.draft.steps.push(pics);
                        model.draft.done += 1;
                    } else {
                        model.step(text.into_iter().chain(pics).collect());
                    }
                }
                let mut status = super::native_status();
                status.session = Some("sess-drafts".into());
                status.acknowledged_operation = u64::MAX;
                port.push_status(status);
                pane.drain();
            }
        }
        let what = format!("seed {seed}, step {step}, operations {trace:?}");
        assert_eq!(found(&names, pane.composer.in_the_box()), model.shown(), "the box: {what}");
        let (hidden, others) = pane.composer.set_aside();
        assert_eq!(
            hidden.map(|d| found(&names, d)),
            model.old.as_ref().map(|_| model.draft.shown()),
            "behind the old prompt: {what}"
        );
        let (mut others, mut wanted): (Vec<_>, Vec<_>) = (
            others.into_iter().map(|d| found(&names, d)).collect(),
            model.before.iter().chain(&model.after).map(model::Draft::shown).collect(),
        );
        others.sort();
        wanted.sort();
        assert_eq!(others, wanted, "set aside: {what}");
        assert!(wanted.len() < 32, "beyond what is kept");
    }
    // What a restart brings back is the user's own draft, and the keys still reach the others.
    settle(&mut pane);
    let saved = ChatPane::draft(&pane).map(|d| d.prompt.full).unwrap_or_default();
    assert!(model.draft.shown().iter().all(|n| n.starts_with('p') || saved.contains(n.as_str())), "seed {seed}");
    let mut wanted: Vec<Names> =
        model.before.iter().chain(&model.after).chain([&model.draft]).map(|d| d.shown()).collect();
    let mut see = |pane: &OpenCodePane| {
        let now = found(&names, pane.composer.in_the_box());
        wanted.retain(|w| *w != now);
    };
    key(&mut pane, KeyName::Escape, Mods::default());
    see(&pane);
    for z in ['z', 'y', 'z'] {
        for _ in 0..200 {
            key(&mut pane, KeyName::Char(z), ctrl());
            see(&pane);
        }
    }
    assert!(wanted.is_empty(), "seed {seed}: the keys no longer reach {wanted:?}");
}
