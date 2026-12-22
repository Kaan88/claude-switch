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
