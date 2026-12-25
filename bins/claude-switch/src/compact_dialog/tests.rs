use super::*;
use crate::dialogs;

thread_local! {
    /// What `copy_text` last put on the clipboard.
    pub(super) static COPIED: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

#[test]
fn a_regeneration_that_cannot_be_saved_keeps_the_previous_paid_copy() {
    let mut st = app();
    let mut dialog = Compact::new(&st, st.selected_session().unwrap().clone(), None);
    let scratch = crate::testing::Scratch::created("regenerate-save-failure");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    st.source = Source::Real(roots.clone());
    dialog.apply(&mut st, Ok(Update::Preview("first paid summary".into())));
    let first = dialog.arrived.clone().unwrap();
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(first.parent().unwrap().join("retention.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    dialog.apply(&mut st, Ok(Update::Preview("replacement".into())));
    assert_eq!(compact::unopened(&roots).unwrap(), [(dialog.session.id.clone(), first)]);
}

#[test]
fn preview_names_the_continuation_without_editing_markdown_and_refuses_a_blank_name() {
    let mut st = app();
    let now = Instant::now();
    let source = st.selected_session().unwrap().clone();
    assert!(st.marks.rename(&source.id, &source.file, "Custom source"));
    let mut dialog = Compact::new(&st, source, None);
    dialog.apply(&mut st, Ok(Update::Preview("## Goal\n\nContinue the work.".into())));
    assert_eq!(dialog.new_name.text(), "Custom source");
    dialog.key(&KeyName::Tab, Mods::default(), None);
    dialog.text_input("My edited name 😺");
    assert_eq!(dialog.new_name.text(), "My edited name 😺");
    assert_eq!(dialog.preview.text(), "## Goal\n\nContinue the work.");
    dialog.new_name.select_all();
    dialog.key(&KeyName::Backspace, Mods::default(), None);
    assert!(dialog.click(&mut st, now, OK, 0.0), "invalid names leave the editor open");
    assert!(dialog.message.as_ref().unwrap().1);
    dialog.text_input("A valid name");
    assert!(!dialog.click(&mut st, now, OK, 0.0));
    assert!(st.tabs.list.is_empty(), "demo does not launch Claude");
}
#[test]
fn saved_agent_is_preselected_and_can_be_overridden_with_plain_claude() {
    let mut st = app();
    st.config.compact.set_default_agent("main-reviewer").unwrap();
    let mut dialog = Compact::new(&st, st.selected_session().unwrap().clone(), Some("main"));
    dialog.apply(&mut st, Ok(Update::Preview("handover".into())));
    assert_eq!(dialog.agent_name(), Some("main-reviewer"), "even before discovery");
    let now = Instant::now();
    dialog.click(&mut st, now, AGENT, 0.0);
    assert_eq!(dialog.count(), 2, "the discovered entry replaces the settings-only entry");
    assert_eq!(dialog.key(&KeyName::Enter, Mods::default(), None), Some(OPTION + 1));
    assert!(dialog.agents[0].description.contains("Synthetic"));
    dialog.click(&mut st, now, OPTION, 0.0);
    assert_eq!(dialog.agent_name(), None, "Default (Claude) explicitly adds no flag");
    dialog.click(&mut st, now, ACCOUNT, 0.0);
    dialog.click(&mut st, now, OPTION + 1, 0.0);
    assert_eq!(dialog.agent_name(), Some("main-reviewer"), "an account change resets to Settings");
    dialog.click(&mut st, now, AGENT, 0.0);
    assert_eq!(dialog.count(), 2, "the other account lacks it: not offered");
    assert_eq!(dialog.agent_name(), None, "and not passed");
    let (notice, error) = dialog.message.clone().unwrap();
    assert!(notice.contains("“main-reviewer”") && notice.contains("plain Claude") && !error, "{notice}");
}

#[test]
fn a_missing_saved_agent_is_checked_before_launch_even_without_opening_the_picker() {
    let mut st = app();
    st.config.compact.set_default_agent("deepseek-flash").unwrap();
    let mut dialog = Compact::new(&st, st.selected_session().unwrap().clone(), Some("main"));
    assert_eq!(dialog.agent_name(), Some("deepseek-flash"));
    let notice = dialog.check_agents_now(&st).unwrap();
    assert!(notice.contains("deepseek-flash"), "{notice}");
    assert_eq!(dialog.agent_name(), None);
    assert_eq!(dialog.check_agents_now(&st), None, "checked once");
    st.config.compact.set_default_agent("main-reviewer").unwrap();
    let mut dialog = Compact::new(&st, st.selected_session().unwrap().clone(), Some("main"));
    assert_eq!(dialog.check_agents_now(&st), None);
    assert_eq!(dialog.agent_name(), Some("main-reviewer"), "a present default is kept");
}

#[test]
fn creating_a_handover_dialog_reads_another_windows_saved_default() {
    let scratch = crate::testing::Scratch::new("cs-agent-default");
    let root = scratch.to_path_buf();
    let roots = claude_switch_core::Roots { home: root.join("home"), appdata: root.join("appdata") };
    let mut st = app();
    let session = st.selected_session().unwrap().clone();
    st.source = Source::Real(roots.clone());
    assert!(st.config.compact.default_agent.is_none());
    claude_switch_core::config::update_compact(&roots, |p| p.set_default_agent("reviewer")).unwrap();
    // The history route constructs the same picker without finding or running OpenCode.
    st.ask_compact_for(session, None, true);
    assert_eq!(compact(&st).agent_name(), Some("reviewer"));
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn preview_offers_default_first_and_changing_account_clears_the_explicit_agent() {
    let mut st = app();
    let now = Instant::now();
    let Some(Dialog::Compact(mut dialog)) = st.dialog.take() else { panic!("expected handover dialog") };
    dialog.apply(&mut st, Ok(Update::Preview("An editable handover".into())));
    assert_eq!(dialog.agent_label(), "Default (Claude)");
    assert_eq!(dialog.agent_name(), None);
    dialog.click(&mut st, now, AGENT, 0.0);
    assert_eq!(dialog.count(), 2);
    assert_eq!(dialog.key(&KeyName::Enter, Mods::default(), None), Some(OPTION));
    dialog.key(&KeyName::Down, Mods::default(), None);
    let chosen = dialog.key(&KeyName::Enter, Mods::default(), None).unwrap();
    dialog.click(&mut st, now, chosen, 0.0);
    assert_eq!(dialog.agent_name(), Some("main-reviewer"));
    dialog.click(&mut st, now, ACCOUNT, 0.0);
    dialog.click(&mut st, now, OPTION + 1, 0.0);
    assert_eq!(dialog.agent_name(), None);
    dialog.click(&mut st, now, AGENT, 0.0);
    assert_eq!(dialog.agents[0].name, "work-reviewer");
    assert_eq!(dialog.preview.text(), "An editable handover");
}

fn app() -> AppState {
    let mut st = AppState::new(Source::Demo, Some(false), Default::default());
    st.apply_scan(crate::demo::scan(&st.config));
    st.select_first();
    st.command(Instant::now(), COMMAND, None);
    st
}

fn compact(st: &AppState) -> &Compact {
    let Some(Dialog::Compact(dialog)) = &st.dialog else { panic!("expected handover dialog") };
    dialog
}

#[test]
fn a_handover_is_saved_on_arrival_and_discarding_it_deletes_the_copy() {
    let scratch = crate::testing::Scratch::new("cs-preview-cancel");
    let root = scratch.to_path_buf();
    std::fs::create_dir(&root).unwrap();
    let roots = claude_switch_core::Roots { home: root.clone(), appdata: root.clone() };
    let mut st = app();
    let Some(Dialog::Compact(mut dialog)) = st.dialog.take() else { panic!("expected handover dialog") };
    let id = dialog.session.id.clone();
    st.source = Source::Real(roots.clone());
    dialog.apply(&mut st, Ok(Update::Preview("first version".into())));
    // Saved the moment it arrived, listed with the session's handovers, marked unopened.
    let first = dialog.saved.clone().unwrap();
    assert_eq!(compact::list(&roots, &id).unwrap(), std::slice::from_ref(&first));
    assert_eq!(compact::unopened(&roots).unwrap(), [(id.clone(), first.clone())]);
    // Written again: the new one replaces the unopened copy of the first.
    dialog.apply(&mut st, Ok(Update::Preview("second version".into())));
    let second = dialog.saved.clone().unwrap();
    assert_eq!(compact::list(&roots, &id).unwrap(), std::slice::from_ref(&second));
    assert_eq!(std::fs::read_to_string(&second).unwrap(), "second version");
    // Closing the review parks it, still kept; dismissing it deletes the copy.
    st.dialog = Some(Dialog::Compact(dialog));
    dialogs::click(&mut st, Instant::now(), CANCEL, 0.0);
    assert!(st.dialog.is_none());
    assert_eq!(compact::list(&roots, &id).unwrap(), std::slice::from_ref(&second));
    let job = st.compact.jobs.list[0].id;
    st.handover_act(job, crate::handover_jobs::Act::Dismiss, Instant::now());
    assert!(compact::list(&roots, &id).unwrap().is_empty());
    assert!(compact::unopened(&roots).unwrap().is_empty());

    // Back to setup and close also parks the review, including edits.
    let session = st.sessions.iter().find(|s| s.id == id).unwrap().clone();
    st.ask_compact_for(session, None, true);
    let Some(Dialog::Compact(mut dialog)) = st.dialog.take() else { panic!("expected handover dialog") };
    dialog.apply(&mut st, Ok(Update::Preview("third".into())));
    dialog.preview.set_text("edited third");
    assert!(dialog.click(&mut st, Instant::now(), BACK, 0.0));
    st.compact_closed(dialog, Instant::now());
    let parked = &st.compact.jobs.list[0].dialog;
    assert_eq!(parked.preview.text(), "edited third");
    assert_eq!(compact::list(&roots, &id).unwrap().len(), 1);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn opening_a_handover_in_place_leaves_its_mark_to_the_tab_until_it_is_delivered() {
    let scratch = crate::testing::Scratch::new("cs-open-in-place-mark");
    let root = scratch.to_path_buf();
    std::fs::create_dir(&root).unwrap();
    let roots = claude_switch_core::Roots { home: root.clone(), appdata: root.clone() };
    let mut st = app();
    let Some(Dialog::Compact(mut dialog)) = st.dialog.take() else { panic!("expected handover dialog") };
    let id = dialog.session.id.clone();
    st.source = Source::Real(roots.clone());
    dialog.apply(&mut st, Ok(Update::Preview("continues in its tab".into())));
    let saved = dialog.saved.clone().unwrap();
    // Open started a handover in the session's tab with this very file.
    let blank = crate::tabs::NewTab { label: "t".into(), color: [0; 3], session: None, account: None };
    let tab = st.tabs.open(blank, crate::term::Term::empty((8, 4)));
    st.tabs.get_mut(tab).unwrap().in_place = Some(crate::handover_in_place::InPlace {
        from_session: id.clone(),
        from_name: "Old".into(),
        name: "Old · continued".into(),
        prompt: "continues in its tab".into(),
        saved: saved.clone(),
        file_prompt: false,
        cwd: PathBuf::from("."),
        basis: 0,
        pending_auto: None,
        auto_basis: None,
        reused: false,
        stage: crate::handover_in_place::Stage::Clear,
        since: Instant::now(),
        delete_original: false,
        linked: None,
        goal: None,
        token: crate::handover_in_place::token(),
        seen: Default::default(),
    });
    dialog.opened(&st);
    assert_eq!(compact::unopened(&roots).unwrap(), [(id.clone(), saved.clone())], "a crash now offers it again");
    // The dialog closes without deleting the file the tab is about to send.
    dialog.discard_arrival(&st);
    assert!(saved.is_file());
    // Opened in a new tab instead (no handover under way in a tab): the mark goes at once.
    st.tabs.get_mut(tab).unwrap().in_place = None;
    dialog.opened(&st);
    assert!(compact::unopened(&roots).unwrap().is_empty() && saved.is_file());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_unopened_handover_is_offered_at_the_next_start_and_never_opened_by_itself() {
    let scratch = crate::testing::Scratch::new("cs-unopened-offer");
    let root = scratch.to_path_buf();
    std::fs::create_dir(&root).unwrap();
    let roots = claude_switch_core::Roots { home: root.clone(), appdata: root.clone() };
    let mut st = app();
    st.dialog = None;
    let id = st.sessions[0].id.clone();
    // The run before wrote it. While that window runs the handover is its own to offer, in its
    // strip; then it crashed.
    let file = compact::save_unopened(&roots, &id, "## Goal\n\nFrom the run before.").unwrap();
    assert!(compact::unopened_left(&roots).unwrap().is_empty());
    compact::release_owner(&roots);
    st.source = Source::Real(roots.clone());
    // A second window leaves it to the first.
    st.restore.second_window = true;
    assert!(!st.offer_unopened_handovers(Instant::now()));
    st.restore.second_window = false;
    let tabs = st.tabs.list.len();
    assert!(st.offer_unopened_handovers(Instant::now()));
    assert!(!st.offer_unopened_handovers(Instant::now()), "once a run");
    // Waiting in the strip, as a review closed without acting on it: not shown, nothing started.
    assert_eq!(st.compact.jobs.list.len(), 1);
    assert_eq!(st.compact.jobs.list[0].state, crate::handover_jobs::State::Ready);
    assert!(st.dialog.is_none() && !st.open_finished_handover(Instant::now()));
    assert_eq!(st.tabs.list.len(), tabs);
    // Review shows it; opening it (here refused: no Claude Code) would keep the same file.
    let job = st.compact.jobs.list[0].id;
    st.handover_act(job, crate::handover_jobs::Act::Review, Instant::now());
    assert_eq!(compact(&st).preview_text(), "## Goal\n\nFrom the run before.");
    assert_eq!(compact(&st).saved.as_deref(), Some(file.as_path()));
    std::fs::remove_dir_all(root).unwrap();
}

/// Review F27: of two unopened handovers of one session, the newer is offered.
#[test]
fn of_two_unopened_handovers_of_one_session_the_newer_is_offered() {
    let scratch = crate::testing::Scratch::new("cs-unopened-newest");
    let root = scratch.to_path_buf();
    std::fs::create_dir(&root).unwrap();
    let roots = claude_switch_core::Roots { home: root.clone(), appdata: root.clone() };
    let mut st = app();
    st.dialog = None;
    let id = st.sessions[0].id.clone();
    compact::save_unopened(&roots, &id, "## Goal\n\nOlder.").unwrap();
    let newer = compact::save_unopened(&roots, &id, "## Goal\n\nNewer.").unwrap();
    compact::release_owner(&roots);
    st.source = Source::Real(roots.clone());
    assert!(st.offer_unopened_handovers(Instant::now()));
    assert_eq!(st.compact.jobs.list.len(), 1, "one per session");
    let job = st.compact.jobs.list[0].id;
    st.handover_act(job, crate::handover_jobs::Act::Review, Instant::now());
    assert_eq!(compact(&st).preview_text(), "## Goal\n\nNewer.");
    assert_eq!(compact(&st).saved.as_deref(), Some(newer.as_path()));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn demo_requires_provider_consent_and_preview_before_the_open_action() {
    let mut st = app();
    let now = Instant::now();
    let click = |st: &mut AppState, id| dialogs::click(st, now, id, 0.0);
    assert!(compact(&st).phase == Phase::Setup);
    assert!(compact(&st).focus.text.starts_with("No code here."));
    assert!(compact(&st).focus_label().contains("non-code work, picked for this session"));
    let mut edited = compact(&st).focus.text.clone();
    edited.push_str(" Keep the glossary.");
    if let Some(Dialog::Compact(dialog)) = &mut st.dialog {
        dialog.focus.set(edited);
    }
    assert_eq!(compact(&st).focus_label(), "Focus: your own", "an edit makes it the user's own");
    click(&mut st, MODEL);
    click(&mut st, OPTION + 2);
    assert_eq!(st.config.compact.model, "demo/summary-thorough");
    assert!(st.config.compact.consents.is_empty());
    click(&mut st, ACCOUNT);
    click(&mut st, OPTION + 1);
    click(&mut st, OK);
    assert!(compact(&st).phase == Phase::Consent);
    assert!(st.config.compact.consents.is_empty());
    assert!(st.tabs.list.is_empty());
    click(&mut st, OK);
    assert!(compact(&st).phase == Phase::Preview);
    assert_eq!(compact(&st).accounts[compact(&st).account].0, "work");
    assert!(st.config.compact.consents.contains("demo"));
    assert!(compact(&st).job.is_none());
    let before = claude_switch_core::compact::size(compact(&st).preview.text());
    dialogs::text_input(&mut st, "edit ");
    assert_eq!(claude_switch_core::compact::size(compact(&st).preview.text()).0, before.0 + 5);
    assert!(st.tabs.list.is_empty());
    click(&mut st, OK);
    assert!(st.dialog.is_none());
    assert!(st.tabs.list.is_empty(), "demo never starts Claude");
    st.forget_handover_consents();
    assert!(st.config.compact.consents.is_empty());
}

#[test]
fn delete_the_original_is_on_each_time_and_toggles_by_click_or_alt_d() {
    let mut st = app();
    let now = Instant::now();
    let source = st.selected_session().unwrap().clone();
    let mut dialog = Compact::new(&st, source.clone(), None);
    assert!(dialog.delete_original, "on by default: a handover leaves no duplicate");
    dialog.apply(&mut st, Ok(Update::Preview("## Goal\n\nContinue.".into())));
    assert!(dialog.click(&mut st, now, DELETE_ORIGINAL, 0.0));
    assert!(!dialog.delete_original, "kept when unticked");
    assert!(dialog.click(&mut st, now, DELETE_ORIGINAL, 0.0));
    assert!(dialog.delete_original);
    let alt = Mods { alt: true, ..Mods::default() };
    assert_eq!(dialog.key(&KeyName::Char('d'), alt, None), Some(DELETE_ORIGINAL));
    // The demo opens nothing and deletes nothing, and says so.
    assert!(!dialog.click(&mut st, now, OK, 0.0));
    assert!(st.by_id.contains_key(&source.id));
    assert!(st.toasts.find(|t| t.contains("nothing was")).is_some());
    let mut again = Compact::new(&st, source, None);
    again.delete_original = false;
    again.reopened(&st, None);
    assert!(!again.delete_original, "a review shown again keeps the untick");
    assert!(Compact::new(&st, again.session.clone(), None).delete_original, "a new review starts ticked");
}

/// The review at `w` x `h` and `scale`: the footer's buttons, by id, as drawn.
fn draw_review(dialog: &mut Compact, w: f32, h: f32, scale: f32, shot: Option<&str>) -> Vec<(Rect, Target)> {
    paint_review(dialog, w, h, scale, shot, mdshared_ui::theme::DARK)
}

fn paint_review(
    dialog: &mut Compact,
    w: f32,
    h: f32,
    scale: f32,
    shot: Option<&str>,
    pal: mdshared_ui::theme::Palette,
) -> Vec<(Rect, Target)> {
    use mdshared_text::Bitmap;
    use mdshared_ui::gfx::{Gfx, Painter};
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new((w * scale) as u32, (h * scale) as u32);
    let mut hits = Vec::new();
    {
        let mut p = Painter::new(&mut bmp, &mut gfx, scale);
        p.fill(Rect::new(0.0, 0.0, w, h), pal.page);
        let mut d = dialogs::Draw::for_test(&mut hits, pal);
        dialog.draw(&mut d, &mut p, w, h);
    }
    if let (Some(shot), Ok(dir)) = (shot, std::env::var("CS_SHOT_DIR")) {
        bmp.write_png(&std::path::Path::new(&dir).join(format!("{shot}.png"))).unwrap();
    }
    hits
}

#[test]
fn review_places_the_editable_summary_above_destinations_and_keeps_actions_reachable() {
    use mdshared_ui::theme::{DARK, LIGHT};
    let mut st = app();
    let mut dialog = Compact::new(&st, st.selected_session().unwrap().clone(), None);
    dialog.apply(&mut st, Ok(Update::Preview("## Goal\n\nFix the export.\n\nTest the midnight boundary.".into())));
    dialog.offers = crate::codex_open::Offers { codex: true, chatgpt: true };
    for (theme, pal) in [("light", LIGHT), ("dark", DARK)] {
        for (width, w, h) in
            [("normal", 680.0, 607.0), ("narrow", 368.0, 607.0), ("short", 368.0, 480.0), ("wide-short", 760.0, 480.0)]
        {
            for scale in [1.0, 1.5, 2.0] {
                let shot = (scale == 1.0).then(|| format!("review-handover-{theme}-{width}"));
                let hits = paint_review(&mut dialog, w, h, scale, shot.as_deref(), pal);
                let hit = |id| hits.iter().find(|(_, t)| *t == Target::Dialog(id)).unwrap().0;
                assert!(hit(NAME_FIELD).bottom() < hit(EDITOR).y);
                assert!(hit(EDITOR).bottom() + 16.0 <= hit(CLAUDE_DESTINATION).y, "{w}x{h}: no room for the label");
                assert!(hit(ACCOUNT).bottom() < hit(OK).y);
                for id in [OK, CANCEL, BACK] {
                    let r = hit(id);
                    assert!(r.x >= 0.0 && r.right() <= w && r.bottom() <= h, "{id}: {r:?}");
                }
                if w < 400.0 {
                    // Clear of the footer, which starts 20 above its buttons, and of the last tick
                    // with the note between them.
                    assert!(hit(MORE).bottom() + 6.0 <= hit(OK).y - 20.0, "{width}");
                    assert!(hit(DELETE_ORIGINAL).bottom() + 18.0 <= hit(MORE).y, "{width}: the note is cut off");
                }
            }
        }
    }
    // A message, and the longest note, take their room from the summary, never from each other.
    for (theme, pal) in [("light", LIGHT), ("dark", DARK)] {
        for (name, message, agent) in [
            ("message", true, ""),
            ("agent", false, "main-reviewer"),
            ("both", true, "main-reviewer"),
            ("long-agent", false, "a-reviewer-with-a-name-that-is-much-too-long-for-one-line-and-even-for-two-of-them"),
        ] {
            for (width, h) in [("narrow", 607.0), ("short", 480.0)] {
                dialog.message = message.then(|| ("Could not save the handover: access is denied.".into(), true));
                dialog.session_agent = (!agent.is_empty()).then(|| agent.into());
                let shot = format!("review-handover-{theme}-{width}-{name}");
                let hits = paint_review(&mut dialog, 368.0, h, 1.0, Some(&shot), pal);
                let hit = |id| hits.iter().find(|(_, t)| *t == Target::Dialog(id)).unwrap().0;
                assert!(crate::fieldmouse::text_area(hit(NAME_FIELD)).h >= 19.0, "the name is cut off");
                assert!(hit(EDITOR).bottom() + 16.0 <= hit(CLAUDE_DESTINATION).y, "{shot}: no room for the label");
                assert!(hit(MORE).bottom() + 6.0 <= hit(OK).y - 20.0, "{shot}");
            }
        }
    }
    (dialog.message, dialog.session_agent) = (None, None);
    draw_review(&mut dialog, 368.0, 607.0, 1.0, None);
    assert!(dialog.click(&mut st, Instant::now(), MORE, 0.0));
    let Some((crate::state::MenuKind::HandoverMore, menu)) = &st.menu else { panic!("More opens its menu") };
    assert_eq!(menu.items.iter().map(|item| item.id).collect::<Vec<_>>(), [COPY, SAVE, CHATGPT]);
}

#[test]
fn destination_changes_and_back_keep_the_edited_summary_and_name() {
    let mut st = app();
    let now = Instant::now();
    let mut dialog = Compact::new(&st, st.selected_session().unwrap().clone(), None);
    dialog.apply(&mut st, Ok(Update::Preview("Initial summary.".into())));
    dialog.offers.codex = true;
    dialog.preview.select_all();
    dialog.text_input("Edited summary.\nSecond line.");
    draw_review(&mut dialog, 680.0, 607.0, 1.0, None);
    dialog.key(&KeyName::Tab, Mods::default(), None);
    dialog.text_input("Edited name");
    dialog.key(&KeyName::Tab, Mods::default(), None);
    dialog.key(&KeyName::Tab, Mods::default(), None);
    dialog.key(&KeyName::Right, Mods::default(), None);
    assert_eq!(dialog.destination, CODEX_DESTINATION);
    assert!(!dialog.json_enabled());
    assert!(st.tabs.list.is_empty(), "selecting Codex does not start it");
    assert!(dialog.click(&mut st, now, BACK, 0.0));
    assert!(dialog.parkable(), "closing setup should park the existing review");
    assert!(dialog.click(&mut st, now, RESUME_REVIEW, 0.0));
    assert_eq!(dialog.new_name.text(), "Edited name");
    assert_eq!(dialog.preview.text(), "Edited summary.\nSecond line.");
}

#[test]
fn footer_buttons_narrow_to_their_labels_before_they_overflow() {
    let sizes = [(120.0, 80.0), (96.0, 60.0), (96.0, 50.0)];
    assert_eq!(dialogs::fit(&sizes, 400.0, 8.0), vec![120.0, 96.0, 96.0], "room: natural widths");
    let narrowed = dialogs::fit(&sizes, 250.0, 8.0);
    assert!(narrowed.iter().sum::<f32>() + 16.0 <= 250.0, "{narrowed:?}");
    assert!(narrowed.iter().zip(&sizes).all(|(w, s)| *w >= s.1 && *w <= s.0));
    assert_eq!(dialogs::fit(&sizes, 10.0, 8.0), vec![80.0, 60.0, 50.0], "never below a label");
}

#[test]
fn a_restart_for_an_update_waits_for_a_compact_dialogs_running_job() {
    let mut st = app();
    let mut dialog = Compact::new(&st, st.selected_session().unwrap().clone(), None);
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    dialog.job = Some(
        Job::start(
            || {},
            move |_, _| {
                let _ = rx.recv();
                Err("stopped".into())
            },
        )
        .unwrap(),
    );
    st.dialog = Some(Dialog::Compact(Box::new(dialog)));
    assert!(st.compact_dialog_working());
    assert!(st.switch_restart_allowed().unwrap_err().contains("background work"));
    tx.send(()).unwrap();
    let until = Instant::now() + std::time::Duration::from_secs(5);
    while st.compact_dialog_working() {
        assert!(Instant::now() < until);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(st.switch_restart_allowed().is_ok());
}

/// Owner, 2026-12-04: a manual handover into a new tab keeps the agent the session ran as, before
/// the Settings default; where the target account has no such agent, it says so and starts plain.
#[test]
fn the_sessions_own_agent_is_kept_before_the_settings_default_and_its_loss_is_said() {
    let mut st = app();
    st.config.compact.set_default_agent("deepseek-flash").unwrap();
    let mut dialog = Compact::new(&st, st.selected_session().unwrap().clone(), Some("main"));
    dialog.session_agent = Some("main-reviewer".into());
    dialog.reset_agents();
    dialog.apply(&mut st, Ok(Update::Preview("handover".into())));
    assert_eq!(dialog.agent_name(), Some("main-reviewer"), "the session's agent, not the Settings one");
    assert_eq!(dialog.check_agents_now(&st), None, "the main account has it");
    assert_eq!(dialog.agent_name(), Some("main-reviewer"));
    assert!(dialog.agent_note().contains("Keeps the session's agent “main-reviewer”"), "{}", dialog.agent_note());
    assert!(!dialog.agent_note().contains("OpenCode"));
    // Another account lacks it: plain Claude, and both the notice and the note say why.
    let now = Instant::now();
    dialog.click(&mut st, now, ACCOUNT, 0.0);
    dialog.click(&mut st, now, OPTION + 1, 0.0);
    assert_eq!(dialog.agent_name(), Some("main-reviewer"), "reset to the session's agent");
    let notice = dialog.check_agents_now(&st).unwrap();
    assert!(notice.contains("ran as the agent “main-reviewer”") && notice.contains("plain Claude"), "{notice}");
    assert_eq!(dialog.agent_name(), None);
    assert!(dialog.agent_note().contains("was not found"), "{}", dialog.agent_note());
    // In place keeps the process, and with it the agent.
    dialog.in_place = true;
    assert!(dialog.agent_note().contains("keeps its process and the agent “main-reviewer”"));
    // A plain session keeps the earlier behaviour.
    dialog.session_agent = None;
    dialog.in_place = false;
    assert!(dialog.agent_note().contains("CLI-only"));
}

/// Owner, 2026-12-04: New session's one-off "Open in JSON mode" box on the handover dialog: off
/// each time, only while Chat talks through the terminal, and quiet when it continues in place.
#[test]
fn the_json_box_is_offered_for_a_new_tab_only_and_starts_off() {
    use claude_switch_core::config::ChatEngine;
    let mut st = app();
    st.config.chat.engine = Some(ChatEngine::Terminal);
    let mut dialog = Compact::new(&st, st.selected_session().unwrap().clone(), Some("main"));
    dialog.apply(&mut st, Ok(Update::Preview("handover".into())));
    assert!(dialog.json_offered && !dialog.json, "offered, off");
    let now = Instant::now() + std::time::Duration::from_secs(5);
    let alt = Mods { alt: true, ..Mods::default() };
    assert_eq!(dialog.key(&KeyName::Char('j'), alt, None), Some(JSON_BOX));
    dialog.click(&mut st, now, JSON_BOX, 0.0);
    assert!(dialog.json_wanted());
    dialog.in_place = true;
    assert!(!dialog.json_enabled() && !dialog.json_wanted(), "in place: quiet and ignored");
    assert_eq!(dialog.key(&KeyName::Char('j'), alt, None), None);
    dialog.click(&mut st, now, JSON_BOX, 0.0);
    assert!(dialog.json, "a quiet box does not change");
    // On JSON, a new tab opens in JSON mode anyway: no box.
    st.config.chat.engine = Some(ChatEngine::Json);
    let dialog = Compact::new(&st, st.selected_session().unwrap().clone(), Some("main"));
    assert!(!dialog.json_offered && !dialog.json_wanted());
}

/// Review: Open checks again where the handover continues; a ticked box shown for a new tab is
/// not dropped silently (here the stale in-place flag is cleared, as no tab runs the session).
#[test]
fn open_judges_in_place_again_before_using_the_json_box() {
    use claude_switch_core::config::ChatEngine;
    let mut st = app();
    st.config.chat.engine = Some(ChatEngine::Terminal);
    let mut dialog = Compact::new(&st, st.selected_session().unwrap().clone(), Some("main"));
    dialog.apply(&mut st, Ok(Update::Preview("handover".into())));
    dialog.in_place = true;
    dialog.json = true;
    assert!(dialog.open(&mut st, Instant::now()).is_ok());
    assert!(!dialog.in_place, "judged again at Open");
}

#[test]
fn in_native_agent_opens_a_native_tab_with_the_handover_and_keeps_the_original() {
    use claude_switch_core::config::{Endpoint as NativeEndpoint, NativeFormat, NativeModel};
    let mut st = app();
    let now = Instant::now();
    let source = st.selected_session().unwrap().clone();
    let dialog = Compact::new(&st, source.clone(), None);
    assert!(!dialog.destination_available(NATIVE_DESTINATION), "no endpoint yet");
    st.config.native_agent.endpoints.push(NativeEndpoint {
        name: "Claude".into(),
        format: NativeFormat::Anthropic,
        base_url: "http://gw".into(),
        key_env: None,
        env_origin_unverified: false,
        chatgpt: false,
        models: vec![NativeModel {
            id: "sonnet".into(),
            window: Default::default(),
            efforts: Vec::new(),
            image_input: None,
            gateway_provider: None,
            default_effort: None,
        }],
        cold_minutes: None,
        speed_tiers: Default::default(),
        provider: None,
    });
    let mut dialog = Compact::new(&st, source.clone(), None);
    assert!(dialog.destination_available(NATIVE_DESTINATION));
    dialog.apply(&mut st, Ok(Update::Preview("## Goal\n\nContinue.".into())));
    let before = st.tabs.list.len();
    assert!(dialog.click(&mut st, now, NATIVE_DESTINATION, 0.0));
    assert_eq!(st.tabs.list.len(), before, "selecting a destination does not open it");
    assert!(!dialog.click(&mut st, now, OK, 0.0));
    assert_eq!(st.tabs.list.len(), before + 1, "a native tab opened");
    assert!(st.tabs.list.iter().any(|t| t.native.is_some()));
    assert!(st.by_id.contains_key(&source.id));
    assert!(st.toasts.find(|t| t == NATIVE_KEEPS).is_some(), "says the original was kept");
}

#[test]
fn a_native_endpoint_writes_the_handover_after_its_own_consent() {
    use claude_switch_core::config::{Endpoint as NativeEndpoint, NativeFormat, NativeModel};
    let mut st = app();
    st.config.native_agent.endpoints.push(NativeEndpoint {
        name: "Claude".into(),
        format: NativeFormat::Anthropic,
        base_url: "http://gw".into(),
        key_env: None,
        env_origin_unverified: false,
        chatgpt: false,
        models: vec![NativeModel {
            id: "sonnet[1m]".into(),
            window: Default::default(),
            efforts: Vec::new(),
            image_input: None,
            gateway_provider: None,
            default_effort: None,
        }],
        cold_minutes: None,
        speed_tiers: Default::default(),
        provider: None,
    });
    let source = st.selected_session().unwrap().clone();
    let mut dialog = Compact::new(&st, source, None);
    let entry = format!("{NATIVE_ENTRY}Claude\tsonnet[1m]");
    let at = dialog.models.iter().position(|m| *m == entry).expect("listed");
    assert_eq!(dialog.writer(at), "sonnet[1m] · Claude (native agent)");
    assert_eq!(claude_switch_core::compact::provider(&entry), None, "never taken for an OpenCode model");
    dialog.job = None;
    dialog.model = at;
    dialog.make(&mut st, false);
    assert!(matches!(dialog.phase, Phase::Consent), "asks first");
    dialog.make(&mut st, true);
    assert!(dialog.is_review());
    assert!(st.config.compact.consents.contains("native:Claude"));
}

#[test]
fn without_opencode_claude_writes_and_the_dialog_says_so() {
    let mut st = app();
    st.config.helpers = Default::default();
    let source = st.selected_session().unwrap().clone();
    let mut dialog = Compact::new(&st, source, None);
    dialog.job = None;
    dialog.program = None;
    assert_eq!(dialog.models, [CLAUDE_ENTRY], "Claude is always there");
    assert_eq!(dialog.make_blocked(), None);
    assert!(dialog.note.as_deref().is_some_and(|n| n.contains("Claude writes") && n.contains("owns the session")));
    let hits = draw_review(&mut dialog, 900.0, 640.0, 1.0, None);
    assert!(hits.iter().any(|(_, t)| *t == Target::Dialog(OK)), "Hand over is enabled");
    // Claude needs no provider consent: the demo writes at once.
    dialog.make(&mut st, false);
    assert!(dialog.is_review());
    assert!(!dialog.tried_opencode);
    assert!(st.config.compact.consents.is_empty());
}

#[test]
fn a_full_focus_row_is_drawn_without_its_hanging_space_so_no_word_is_cut() {
    use mdshared_text::Bitmap;
    use mdshared_ui::gfx::{Face, Gfx, Painter};
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new(200, 100);
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    let cell = p.measure(Face::Mono, 13.0, "M");
    let (columns, width) = (12, 12.0 * cell);
    let mut e = Editor::default();
    e.set("German audio plus back to back support styles".into());
    e.wrap(columns);
    let mut hung = false;
    for row in &e.rows {
        let text = &e.text[row.clone()];
        assert!(p.measure(Face::Mono, 13.0, text.trim_end()) <= width + 0.5, "{text:?}");
        hung |= p.measure(Face::Mono, 13.0, text) > width + 0.5;
    }
    assert!(hung, "a row's trailing space is what used to push it past the edge");
}

#[test]
fn codex_and_chatgpt_are_offered_only_when_installed() {
    let mut st = app();
    let now = Instant::now();
    let mut dialog = Compact::new(&st, st.selected_session().unwrap().clone(), None);
    dialog.apply(
        &mut st,
        Ok(Update::Preview(
            "## Goal

Continue."
                .into(),
        )),
    );
    let shown = |hits: &[(Rect, Target)], id| hits.iter().any(|(_, t)| *t == Target::Dialog(id));
    let hits = draw_review(&mut dialog, 1400.0, 900.0, 1.0, None);
    assert!(!shown(&hits, CODEX_DESTINATION) && !shown(&hits, CHATGPT));
    assert!(dialog.click(&mut st, now, CODEX_DESTINATION, 0.0), "a stray id does nothing");
    dialog.offers = crate::codex_open::Offers { codex: true, chatgpt: true };
    let hits = draw_review(&mut dialog, 1400.0, 900.0, 1.0, None);
    assert!(shown(&hits, CODEX_DESTINATION) && shown(&hits, CHATGPT));
}

#[test]
fn in_codex_and_in_chatgpt_never_delete_the_original() {
    for id in [CODEX, CHATGPT] {
        let mut st = app();
        let now = Instant::now();
        let source = st.selected_session().unwrap().clone();
        let mut dialog = Compact::new(&st, source.clone(), None);
        dialog.offers = crate::codex_open::Offers { codex: true, chatgpt: true };
        dialog.apply(&mut st, Ok(Update::Preview("## Goal\n\nContinue.".into())));
        // The box is on by default now; make sure it is ticked whatever the default.
        dialog.delete_original = true;
        assert!(!dialog.click(&mut st, now, id, 0.0), "opened and closed");
        assert!(st.by_id.contains_key(&source.id));
        assert!(st.toasts.find(|t| t == ELSEWHERE_KEEPS).is_some(), "says the original was kept");
    }
}

#[test]
fn an_imported_session_tells_the_summary_its_paths_fixes_the_note_and_keeps_the_original() {
    let mut st = app();
    let now = Instant::now();
    let source = st.selected_session().unwrap().clone();
    let mut dialog = Compact::new(&st, source, None);
    dialog.focus.set("Keep the plan.".into());
    dialog.picked = Some((None, "Keep the plan.".into()));
    let pairs = vec![
        claude_switch_core::import::Pair { old: r"C:\Users\anna\tiles".into(), new: "/home/kaan/tiles".into() },
        claude_switch_core::import::Pair { old: r"C:\Users\anna".into(), new: "/home/kaan".into() },
    ];
    dialog.set_import(pairs, false);
    dialog.set_import(dialog.import.clone().unwrap().0, false);
    assert!(dialog.focus.text.starts_with("Keep the plan.\n\nThis session was imported"));
    assert_eq!(dialog.focus.text.matches("imported from another machine").count(), 1, "told once");
    assert!(dialog.focus.text.contains(r"`C:\Users\anna\tiles` is now `/home/kaan/tiles`"));
    dialog.apply(&mut st, Ok(Update::Preview(r"Edit C:\Users\anna\tiles\src\main.rs and E:\data\x.bin".into())));
    assert_eq!(
        dialog.preview.text(),
        concat!(
            r"Imported from Windows: `C:\Users\anna\tiles` is now `/home/kaan/tiles`; ",
            "other Windows paths may not exist here.\n\n",
            r"Edit /home/kaan/tiles/src/main.rs and E:\data\x.bin"
        )
    );
    assert!(!dialog.delete_original);
    assert!(dialog.click(&mut st, now, DELETE_ORIGINAL, 0.0));
    assert!(!dialog.delete_original, "the copied original is never deleted");
}

#[test]
fn codex_offers_probe_runs_off_the_window_thread_and_updates_open_and_parked_reviews() {
    let scratch = crate::testing::Scratch::created("cs-codex-offers-bg");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    let mut st = app();
    st.source = Source::Real(roots);
    let source = st.selected_session().unwrap().clone();
    // Constructing the dialog never probes PATH synchronously on the window thread.
    let open = Compact::new(&st, source.clone(), None);
    let parked = Compact::new(&st, source, None);
    assert_eq!(open.offers, crate::codex_open::Offers::default());
    st.dialog = Some(Dialog::Compact(Box::new(open)));
    st.compact.jobs.list.push(crate::handover_jobs::Background {
        id: 1,
        dialog: Box::new(parked),
        started: Instant::now(),
        state: crate::handover_jobs::State::Ready,
    });

    let (release, wait) = mpsc::channel::<()>();
    let (worker_tx, worker_rx) = mpsc::channel();
    let window = std::thread::current().id();
    let t0 = Instant::now();
    st.probe_codex_offers_with(move || {
        worker_tx.send(std::thread::current().id()).unwrap();
        let _ = wait.recv();
        crate::codex_open::Offers { codex: true, chatgpt: true }
    });
    assert!(t0.elapsed() < std::time::Duration::from_secs(2));
    assert_ne!(worker_rx.recv().unwrap(), window, "Offers::detect runs off the window thread");
    assert!(!st.take_compact_jobs(), "still probing while the worker is blocked");
    release.send(()).unwrap();
    let end = Instant::now() + std::time::Duration::from_secs(10);
    while !st.take_compact_jobs() {
        assert!(Instant::now() < end, "offers probe did not finish");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let expected = crate::codex_open::Offers { codex: true, chatgpt: true };
    assert_eq!(st.compact.offers, Some(expected), "cached for future reviews");
    assert_eq!(compact(&st).offers, expected, "updated the open review");
    assert_eq!(st.compact.jobs.list[0].dialog.offers, expected, "updated parked reviews too");
    // A subsequent Compact::new reads the cached value immediately without re-blocking.
    let next = Compact::new(&st, st.selected_session().unwrap().clone(), None);
    assert_eq!(next.offers, expected);
}

#[test]
fn in_codex_marks_handover_opened_only_after_attach_and_returns_to_review_on_failure() {
    let scratch = crate::testing::Scratch::created("cs-codex-handover-review");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    let mut st = app();
    st.source = Source::Real(roots.clone());
    let now = Instant::now();
    let mut source = st.selected_session().unwrap().clone();
    // Missing folder guarantees the background worker fails without starting a real Codex binary.
    source.cwd = scratch.join("missing-session-folder");
    let claude = st.tabs.open(
        crate::tabs::NewTab {
            label: "source".into(),
            color: [1, 2, 3],
            session: Some(source.id.clone()),
            account: Some("main".into()),
        },
        crate::term::Term::empty(st.grid),
    );
    let mut dialog = Compact::new(&st, source.clone(), None);
    dialog.offers = crate::codex_open::Offers { codex: true, chatgpt: false };
    dialog.apply(&mut st, Ok(Update::Preview("## Goal\n\nCarry on in Codex.".into())));
    dialog.delete_original = true;
    let saved = dialog.arrived.clone().expect("saved unopened on arrival");
    assert_eq!(compact::unopened(&roots).unwrap(), [(source.id.clone(), saved.clone())]);

    // Click "In Codex CLI" through the real dialog dispatch (`dialogs::click` -> `compact_closed`).
    st.dialog = Some(Dialog::Compact(Box::new(dialog)));
    dialogs::click(&mut st, now, CODEX, 0.0);
    assert!(st.dialog.is_none(), "modal closes while Codex starts");
    assert_eq!(st.codex_openings.len(), 1);
    assert!(st.codex_openings[0].review.is_some(), "review rides with the opening");
    assert_eq!(
        compact::unopened(&roots).unwrap(),
        [(source.id.clone(), saved.clone())],
        "not marked opened while starting"
    );
    assert!(st.toasts.find(|t| t == ELSEWHERE_KEEPS).is_none(), "no success toast before attach");

    // Background worker fails on missing folder -> queued as Finished so typing is never
    // interrupted; once the keyboard rests, open_finished_handover returns the review with error
    // and kicks off a fresh offers re-probe while keeping cached offers visible immediately.
    st.compact.offers = Some(crate::codex_open::Offers { codex: true, chatgpt: false });
    st.compact.jobs.typed = Some(now);
    let end = Instant::now() + std::time::Duration::from_secs(10);
    while !st.take_codex_openings(now) {
        assert!(Instant::now() < end, "codex opening did not settle");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(st.tabs.list.len() == 1, "no Codex tab created on failure");
    assert!(!st.open_finished_handover(now), "held back while the user is typing");
    assert!(st.dialog.is_none(), "modal did not pop over active typing");
    let rested = now + crate::handover_jobs::TYPING_HOLD;
    assert!(st.open_finished_handover(rested), "reopens once the keyboard rests");
    assert!(st.compact.offers_job.is_some(), "reopening a review re-probes offers in the background");
    let returned = compact(&st);
    assert!(returned.is_review(), "returned to the handover review UI");
    assert!(returned.parkable(), "remains retryable and parkable");
    assert!(returned.offers.codex, "cached offers shown immediately while re-probing");
    assert!(
        returned.notice_text().is_some_and(|t| t.contains("not available")),
        "shows the spawn failure in the review: {:?}",
        returned.notice_text()
    );
    assert_eq!(
        compact::unopened(&roots).unwrap(),
        [(source.id.clone(), saved)],
        "startup offer stays intact after spawn failure"
    );

    // Now simulate a successful retry: once the Codex tab attaches, mark opened and toast.
    let folder = crate::testing::Scratch::created("cs-codex-handover-ok");
    let Some(Dialog::Compact(retry_dialog)) = st.dialog.take() else { panic!("expected returned review") };
    st.push_codex_test_success(folder.to_path_buf(), Some(source.id.clone()), retry_dialog);
    let end = Instant::now() + std::time::Duration::from_secs(10);
    while !st.take_codex_openings(now) {
        assert!(Instant::now() < end, "retry opening did not settle");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let tab = st.tabs.shown().expect("Codex tab attached");
    assert!(tab.codex);
    let ids: Vec<_> = st.tabs.list.iter().map(|t| t.id).collect();
    let at = ids.iter().position(|&id| id == claude).unwrap();
    assert_eq!(ids[at + 1], tab.id, "attached beside the source session's tab");
    assert!(compact::unopened(&roots).unwrap().is_empty(), "marked opened only once the tab attached");
    assert!(st.toasts.find(|t| t == ELSEWHERE_KEEPS).is_some(), "keeps-original toast shown on attach");
}

#[test]
fn quitting_does_not_attach_codex_or_clear_unopened_and_cancelled_exit_returns_review_to_strip() {
    let scratch = crate::testing::Scratch::created("cs-codex-quit-keep");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    let folder = crate::testing::Scratch::created("cs-codex-quit-folder");
    let mut st = app();
    st.source = Source::Real(roots.clone());
    let now = Instant::now();
    let source = st.selected_session().unwrap().clone();
    let mut dialog = Compact::new(&st, source.clone(), None);
    dialog.offers = crate::codex_open::Offers { codex: true, chatgpt: false };
    dialog.apply(&mut st, Ok(Update::Preview("## Goal\n\nKeep across quit.".into())));
    dialog.delete_original = true;
    let saved = dialog.arrived.clone().expect("saved unopened");
    assert_eq!(compact::unopened(&roots).unwrap(), [(source.id.clone(), saved.clone())]);

    // 1. Opening completes while `st.quit` is true (e.g. waiting on another job): never attach or
    //    clear the unopened marker, and park the review in the strip in case exit is cancelled.
    st.push_codex_test_success(folder.to_path_buf(), Some(source.id.clone()), Box::new(dialog));
    st.quit = true;
    let end = Instant::now() + std::time::Duration::from_secs(10);
    while !st.take_codex_openings(now) {
        assert!(Instant::now() < end);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(st.tabs.list.is_empty(), "never attaches Codex while quitting");
    assert!(st.toasts.find(|t| t == ELSEWHERE_KEEPS).is_none(), "no opened toast while quitting");
    assert_eq!(
        compact::unopened(&roots).unwrap(),
        [(source.id.clone(), saved.clone())],
        "unopened marker stays on disk for next startup"
    );
    // Simulate exit cancellation (`st.quit = false`): the review is right in the strip as Ready.
    st.quit = false;
    assert_eq!(st.compact.jobs.list.len(), 1);
    assert_eq!(st.compact.jobs.list[0].state, crate::handover_jobs::State::Ready);
    assert!(st.compact.jobs.list[0].dialog.parkable());

    // 2. An opening cancelled during quit that finishes after exit is cancelled also parks back in
    //    the strip without attaching or clearing the unopened marker.
    let parked = st.compact.jobs.list.pop().unwrap().dialog;
    st.push_codex_test_success(folder.to_path_buf(), Some(source.id.clone()), parked);
    st.codex_openings[0].job.cancel();
    let end = Instant::now() + std::time::Duration::from_secs(10);
    while !st.take_codex_openings(now) {
        assert!(Instant::now() < end);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(st.tabs.list.is_empty(), "cancelled opening does not attach after exit is cancelled");
    assert_eq!(compact::unopened(&roots).unwrap(), [(source.id, saved)]);
    assert_eq!(st.compact.jobs.list.len(), 1);
    assert_eq!(st.compact.jobs.list[0].state, crate::handover_jobs::State::Ready);
}

#[test]
fn failed_open_then_chatgpt_covers_and_settles_original_unopened_revision() {
    let scratch = crate::testing::Scratch::created("cs-opencode-fail-chatgpt-covers");
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    let mut st = app();
    st.source = Source::Real(roots.clone());
    let mut source = st.selected_session().unwrap().clone();
    // Point the session folder at a non-existent path so opening fails after saving.
    source.cwd = scratch.join("missing-folder");
    let mut dialog = Compact::new(&st, source.clone(), None);
    dialog.apply(&mut st, Ok(Update::Preview("## Goal\n\nOriginal arrival.".into())));
    let original = dialog.arrived.clone().expect("original saved unopened");
    assert_eq!(compact::unopened(&roots).unwrap(), [(source.id.clone(), original.clone())]);

    // Edit the preview and try a native tab: the edited file is saved and covers `original`, then
    // opening fails.
    dialog.preview.set_text("## Goal\n\nEdited before opening.");
    assert!(dialog.open_in_native(&mut st, None).is_err());
    let edited = dialog.arrived.clone().unwrap();
    assert_ne!(edited, original);
    assert_eq!(dialog.saved.as_ref(), Some(&edited));
    assert_eq!(compact::unopened(&roots).unwrap(), [(source.id.clone(), edited.clone())]);

    // Now submit to ChatGPT (`keep_for_elsewhere`): the newly marked file must cover both
    // earlier ones and retire their marks immediately, and settling it leaves nothing unopened.
    dialog.preview.set_text("## Goal\n\nEdited again for ChatGPT.");
    let submitted = dialog.keep_for_elsewhere(&mut st).unwrap();
    assert_ne!(submitted, edited);
    assert_eq!(compact::unopened(&roots).unwrap(), [(source.id.clone(), submitted.clone())]);
    compact::settle_opened(&roots, &submitted).unwrap();
    assert!(compact::unopened(&roots).unwrap().is_empty(), "settling retires the whole covered set");
}

#[test]
fn signed_out_plan_is_not_a_handover_writer() {
    let mut st = app();
    st.config.native_agent.endpoints = crate::native_chat_tab::signed_out_first();
    let dialog = Compact::new(&st, st.selected_session().unwrap().clone(), None);
    assert_eq!(dialog.models, [CLAUDE_ENTRY, "native:gateway\tlocal"]);
}

fn native_ids(dialog: &Compact) -> Vec<String> {
    dialog.native_targets.list.iter().map(|m| format!("{}/{}", m.provider, m.id)).collect()
}

#[test]
fn signed_out_plan_is_not_a_handover_target() {
    let mut st = app();
    st.config.native_agent.endpoints = crate::native_chat_tab::signed_out_first();
    let dialog = Compact::new(&st, st.selected_session().unwrap().clone(), None);
    assert_eq!(native_ids(&dialog), ["gateway/local"]);
}

/// Finding: the review's native list named gateway models without their backend, offered floating
/// aliases, and had no faster versions.
#[test]
fn the_native_targets_are_the_ones_of_a_native_tabs_picker() {
    use mdshared_ui::theme::{DARK, LIGHT};
    let mut st = app();
    st.config.native_agent.endpoints = crate::native_chat_tab::listed_endpoints();
    let mut dialog = Compact::new(&st, st.selected_session().unwrap().clone(), None);
    dialog.apply(&mut st, Ok(Update::Preview("## Goal\n\nFix the export.".into())));
    let shown: Vec<_> = (0..dialog.native_targets.list.len()).filter_map(|i| dialog.native_label(i)).collect();
    let want = [
        ("claude-opus-4-8 · Claude · Gateway".to_owned(), None),
        ("gpt-6-luna · Codex · Gateway".to_owned(), None),
        ("gpt-6.2-sol · ChatGPT plan".to_owned(), None),
        ("gpt-6.2-sol-fast · ChatGPT plan".to_owned(), Some("2x speed, increased usage")),
    ];
    assert_eq!(shown, want);

    let now = Instant::now();
    dialog.select_destination(NATIVE_DESTINATION);
    for (theme, pal) in [("light", LIGHT), ("dark", DARK)] {
        for (width, w, h) in [("", 680.0, 607.0), ("-narrow", 368.0, 480.0)] {
            dialog.click(&mut st, now, NATIVE_MODEL, 0.0);
            let list = format!("review-handover-{theme}-native-list{width}");
            let hits = paint_review(&mut dialog, w, h, 1.0, Some(&list), pal);
            let first = hits.iter().find(|(_, t)| *t == Target::Dialog(OPTION)).unwrap().0;
            let title = 24.0 + 51.0;
            assert!(first.y >= title + 50.0, "{list}: the heading runs into the session's name");
            dialog.click(&mut st, now, OPTION + 3, 0.0);
            paint_review(&mut dialog, w, h, 1.0, Some(&format!("review-handover-{theme}-native-fast{width}")), pal);
        }
    }
    // Another endpoint before it does not move the choice; a model that is gone is no choice.
    st.config.native_agent.endpoints.reverse();
    dialog.reopened(&st, None);
    assert_eq!(dialog.native_label(dialog.native_targets.at).unwrap().0, want[3].0);
    assert_eq!(dialog.message, None);
    st.config.native_agent.endpoints.remove(0);
    dialog.reopened(&st, None);
    assert_eq!(dialog.native_label(dialog.native_targets.at).unwrap().0, want[0].0);
    let said = format!("{} is not available now. {} is selected.", want[3].0, want[0].0);
    assert_eq!(dialog.message, Some((said, false)), "Continue would go to another model");
    dialog.message = None;
    dialog.reopened(&st, None);
    assert_eq!(dialog.message, None, "nobody picked the one that is selected now");
}

/// Finding: the summary writers named gateway models without their backend and offered floating
/// aliases. The saved one stays offered, also when the list is read again, and can write.
#[test]
fn the_native_writers_are_the_models_of_the_picker_and_a_saved_alias_stays() {
    let mut st = app();
    st.config.native_agent.endpoints = crate::native_chat_tab::listed_endpoints();
    let shown = |dialog: &Compact| -> Vec<String> {
        (1..dialog.models.len()).map(|i| dialog.writer(i).trim_end_matches(" (native agent)").to_owned()).collect()
    };
    let models = ["claude-opus-4-8 · Claude · Gateway", "gpt-6-luna · Codex · Gateway", "gpt-6.2-sol · ChatGPT plan"];
    let source = st.selected_session().unwrap().clone();
    let mut dialog = Compact::new(&st, source.clone(), None);
    assert_eq!(shown(&dialog), models, "no alias and no faster version");
    dialog.apply(&mut st, Ok(Update::Loaded(None, Ok(vec!["fast/one".into()]))));
    assert_eq!(shown(&dialog), [&["fast/one"][..], &models].concat());

    st.config.compact.model = format!("{NATIVE_ENTRY}Gateway\topus");
    let mut dialog = Compact::new(&st, source, None);
    dialog.job = None;
    let with_alias = [&["opus · Claude · Gateway"][..], &models].concat();
    assert_eq!(shown(&dialog), with_alias);
    dialog.model = 1;
    dialog.apply(&mut st, Ok(Update::Loaded(None, Ok(Vec::new()))));
    assert!(shown(&dialog) == with_alias && dialog.model == 1, "still selected");
    for (width, w, h) in [("normal", 680.0, 607.0), ("narrow", 368.0, 480.0)] {
        for (theme, pal) in [("light", mdshared_ui::theme::LIGHT), ("dark", mdshared_ui::theme::DARK)] {
            paint_review(&mut dialog, w, h, 1.0, Some(&format!("handover-writer-{theme}-{width}")), pal);
            dialog.choice = Some(Choice::Model);
            paint_review(&mut dialog, w, h, 1.0, Some(&format!("handover-writers-{theme}-{width}")), pal);
            dialog.choice = None;
        }
    }
    dialog.make(&mut st, true);
    assert!(dialog.is_review(), "and it writes");
}

#[test]
fn signed_out_plan_is_not_a_reopened_handover_target() {
    let mut st = app();
    let mut dialog = Compact::new(&st, st.selected_session().unwrap().clone(), None);
    st.config.native_agent.endpoints = crate::native_chat_tab::signed_out_first();
    dialog.reopened(&st, None);
    assert_eq!(native_ids(&dialog), ["gateway/local"]);
}

#[test]
fn a_held_enter_does_nothing_and_a_new_press_uses_the_focused_button() {
    let mut st = app();
    let now = Instant::now();
    let mut dialog = Compact::new(&st, st.selected_session().unwrap().clone(), None);
    dialog.apply(&mut st, Ok(Update::Preview("Continue.".into())));
    dialog.focus_review(OK);
    st.dialog = Some(Dialog::Compact(Box::new(dialog)));
    dialogs::key_press(&mut st, now, &KeyName::Enter, Mods::default(), None, true);
    assert!(st.dialog.is_some(), "a repeating Enter started the handover");
    dialogs::key_press(&mut st, now, &KeyName::Enter, Mods::default(), None, false);
    assert!(st.dialog.is_none(), "a press of its own continues");
}

/// A review over a scratch home whose summary was saved on arrival, open in the window.
fn saved_review(scratch: &std::path::Path) -> (AppState, claude_switch_core::Roots, PathBuf) {
    let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    let mut st = app();
    st.source = Source::Real(roots.clone());
    let mut dialog = Compact::new(&st, st.selected_session().unwrap().clone(), None);
    dialog.apply(&mut st, Ok(Update::Preview("## Goal\n\nSaved.".into())));
    let saved = dialog.arrived.clone().expect("saved on arrival");
    st.dialog = Some(Dialog::Compact(Box::new(dialog)));
    (st, roots, saved)
}

/// The open review as it is while Claude Desktop opens; what is sent ends the job.
fn opening_desktop(st: &mut AppState) -> mpsc::Sender<Result<String, String>> {
    let (tx, rx) = mpsc::channel();
    let Some(Dialog::Compact(mut dialog)) = st.dialog.take() else { panic!("the review") };
    copy_text(dialog.preview_text());
    dialog.hand_to_desktop(st, "Main");
    st.dialog = Some(Dialog::Compact(dialog));
    st.desktop_job = Some(Job::start(|| {}, move |_, _| rx.recv().unwrap()).unwrap());
    tx
}

fn end_desktop(st: &mut AppState, tx: &mpsc::Sender<Result<String, String>>, opens: bool) {
    tx.send(if opens { Ok("Opened.".into()) } else { Err("Desktop did not open.".into()) }).unwrap();
    let end = Instant::now() + std::time::Duration::from_secs(10);
    while !st.take_desktop_job(Instant::now()) {
        assert!(Instant::now() < end, "the Desktop job did not end");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Leaves the opening review with Escape and opens it again from the strip.
fn leave_and_reopen(st: &mut AppState) {
    let now = Instant::now();
    dialogs::key(st, now, &KeyName::Escape, Mods::default(), None);
    let id = st.compact.jobs.list[0].id;
    st.handover_act(id, crate::handover_jobs::Act::Review, now);
}

fn compact_mut(st: &mut AppState) -> &mut Compact {
    let Some(Dialog::Compact(dialog)) = &mut st.dialog else { panic!("the review is not open") };
    dialog
}

/// Finding: what was edited after Claude Desktop took the text went when Desktop had opened.
#[test]
fn edits_made_while_claude_desktop_opens_outlive_the_opening() {
    for (parked, opens, rename) in [
        (false, true, false),
        (true, true, false),
        (false, true, true),
        (true, true, true),
        (false, false, false),
        (true, false, false),
    ] {
        let case = format!("parked {parked}, opens {opens}, rename {rename}");
        let scratch = crate::testing::Scratch::created("cs-desktop-review-edited");
        let (mut st, roots, saved) = saved_review(&scratch);
        let tx = opening_desktop(&mut st);
        leave_and_reopen(&mut st);
        if rename {
            compact_mut(&mut st).new_name.set_text("Edited name");
        } else {
            compact_mut(&mut st).edit_for_test(" Edited.");
        }
        if parked {
            dialogs::key(&mut st, Instant::now(), &KeyName::Escape, Mods::default(), None);
        }
        end_desktop(&mut st, &tx, opens);
        let dialog = match (&st.dialog, st.compact.jobs.list.first()) {
            (Some(Dialog::Compact(dialog)), None) if !parked => dialog,
            (None, Some(job)) if parked => &job.dialog,
            _ => panic!("{case}: the edited review is gone"),
        };
        assert!(if rename {
            dialog.new_name.text() == "Edited name"
        } else {
            dialog.preview_text().ends_with("Edited.")
        });
        let session = dialog.session.id.clone();
        if opens {
            let notice = dialog.notice_text().unwrap_or_default();
            assert!(notice.contains("earlier text"), "{case}: {notice:?}");
            let kept = dialog.saved.clone().expect("the edits are saved");
            assert_ne!(kept, saved, "{case}: a revision of its own");
            assert_eq!(std::fs::read_to_string(&kept).unwrap(), dialog.preview_text());
            assert_eq!(compact::unopened(&roots).unwrap(), [(session, kept)], "{case}: offered after a crash");
        } else {
            assert_eq!(dialog.error_message(), Some("Desktop did not open."), "{case}");
            assert_eq!(compact::unopened(&roots).unwrap(), [(session, saved)], "{case}");
        }
    }
}

/// The same cause: a new summary being written from the reopened review.
#[test]
fn a_new_summary_being_written_outlives_the_opening_of_claude_desktop() {
    use crate::handover_jobs::State;
    let scratch = crate::testing::Scratch::created("cs-desktop-review-rewritten");
    let (mut st, ..) = saved_review(&scratch);
    let tx = opening_desktop(&mut st);
    leave_and_reopen(&mut st);
    dialogs::click(&mut st, Instant::now(), BACK, 0.0);
    let (write, gate) = mpsc::channel();
    compact_mut(&mut st).start_test_generation(|| {}, gate);
    dialogs::click(&mut st, Instant::now(), OK, 0.0);
    assert_eq!(st.compact.jobs.list[0].state, State::Writing);
    end_desktop(&mut st, &tx, true);
    assert_eq!(st.compact.jobs.list.len(), 1, "the writer was dropped with its paid summary");
    write.send(Ok("## Goal\n\nWritten again.".into())).unwrap();
    let end = Instant::now() + std::time::Duration::from_secs(10);
    while !st.take_background_handovers() {
        assert!(Instant::now() < end);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(st.compact.jobs.list[0].state, State::Finished);
    assert!(st.compact.jobs.list[0].dialog.preview_text().ends_with("Written again."));
}

/// The same cause: another Continue, whose text is still being saved.
#[test]
fn another_continue_being_saved_outlives_the_opening_of_claude_desktop() {
    use crate::save_queue;
    for opens in [true, false] {
        let scratch = crate::testing::Scratch::created("cs-desktop-review-again");
        let (mut st, ..) = saved_review(&scratch);
        let tx = opening_desktop(&mut st);
        leave_and_reopen(&mut st);
        compact_mut(&mut st).edit_for_test(" Edited.");
        save_queue::set_threaded(true);
        let (release, wait) = mpsc::channel::<()>();
        let _slow = save_queue::submit(|| {}, move || wait.recv());
        dialogs::click(&mut st, Instant::now(), OK, 0.0);
        end_desktop(&mut st, &tx, opens);
        release.send(()).unwrap();
        save_queue::flush();
        save_queue::set_threaded(false);
        let dialog = compact(&st);
        assert!(dialog.review_busy, "opens {opens}: its text can change under the launch being saved");
        assert!(matches!(dialog.review_write, Some((Some(OK), _))), "opens {opens}: the launch goes on");
    }
}

/// Finding: a text saved while Claude Desktop opened (another Continue, refused or left) was saved
/// once more when Desktop had opened, and both were offered again at the next start.
#[test]
fn a_review_saved_again_while_claude_desktop_opens_leaves_one_unopened_copy() {
    use crate::save_queue;
    let now = Instant::now();
    for (way, more) in [
        ("desktop again", false),
        ("desktop again", true),
        ("another place fails", false),
        ("left, saved before", false),
        ("left, saved before", true),
        ("left, saved after", false),
    ] {
        let case = format!("{way}, edited again {more}");
        let scratch = crate::testing::Scratch::created("cs-desktop-review-twice");
        let (mut st, roots, first) = saved_review(&scratch);
        let handed = compact(&st).preview_text().to_owned();
        let tx = opening_desktop(&mut st);
        leave_and_reopen(&mut st);
        let dialog = compact_mut(&mut st);
        dialog.edit_for_test(" Edited.");
        dialog.desktop = true;
        dialog.native = true;
        dialog.native_targets.list.clear();
        st.config.native_agent.endpoints.clear();
        let mut release = None;
        match way {
            "desktop again" | "another place fails" => {
                let place = if way == "desktop again" { DESKTOP } else { NATIVE };
                dialogs::click(&mut st, now, place, 0.0);
                assert!(compact(&st).error_message().is_some(), "{case}: refused, and it says so");
            }
            _ => {
                save_queue::set_threaded(true);
                let (go, wait) = mpsc::channel::<()>();
                let _slow = save_queue::submit(|| {}, move || wait.recv());
                dialogs::click(&mut st, now, DESKTOP, 0.0);
                leave_and_reopen(&mut st);
                if way == "left, saved before" {
                    go.send(()).unwrap();
                    save_queue::flush();
                    st.take_review_launch(now);
                    assert_ne!(compact(&st).saved.as_ref(), Some(&first), "{case}");
                } else {
                    release = Some(go);
                }
            }
        }
        if more {
            compact_mut(&mut st).edit_for_test(" Again.");
        }
        end_desktop(&mut st, &tx, true);
        if let Some(go) = release {
            go.send(()).unwrap();
        }
        save_queue::flush();
        save_queue::set_threaded(false);
        st.take_review_launch(now);

        let dialog = compact(&st);
        let kept = dialog.saved.clone().expect("the edits are saved");
        let unopened = compact::unopened(&roots).unwrap();
        assert_eq!(unopened, [(dialog.session.id.clone(), kept.clone())], "{case}: one copy is offered again");
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), dialog.preview_text(), "{case}");
        assert!(dialog.notice_text().is_some_and(|t| t.contains("earlier text")), "{case}");
        assert_eq!(COPIED.with(|copied| copied.borrow().clone()), handed, "{case}: Desktop's text is on the clipboard");
    }
}

/// Finding: what the opening of Claude Desktop had come to was wiped when the review was reopened
/// from the setup step. What that step itself said does not go along.
#[test]
fn a_review_left_from_the_setup_step_still_says_what_claude_desktop_came_to() {
    let now = Instant::now();
    for opens in [true, false] {
        let scratch = crate::testing::Scratch::created("cs-desktop-review-notice");
        let (mut st, ..) = saved_review(&scratch);
        let tx = opening_desktop(&mut st);
        leave_and_reopen(&mut st);
        compact_mut(&mut st).edit_for_test(" Edited.");
        dialogs::click(&mut st, now, BACK, 0.0);
        dialogs::key(&mut st, now, &KeyName::Enter, Mods { ctrl: true, ..Mods::default() }, None);
        assert!(compact(&st).notice_text().is_some_and(|t| t.contains("Tab")));
        dialogs::click(&mut st, now, CANCEL, 0.0);
        let id = st.compact.jobs.list[0].id;
        st.handover_act(id, crate::handover_jobs::Act::Review, now);
        assert!(compact(&st).is_review() && compact(&st).message.is_none(), "the setup step's hint stays there");

        dialogs::click(&mut st, now, BACK, 0.0);
        dialogs::click(&mut st, now, CANCEL, 0.0);
        end_desktop(&mut st, &tx, opens);
        let id = st.compact.jobs.list[0].id;
        st.handover_act(id, crate::handover_jobs::Act::Review, now);
        assert!(compact(&st).is_review());
        if opens {
            let said = compact(&st).notice_text();
            assert!(said.is_some_and(|t| t.contains("earlier text")), "{said:?}");
        } else {
            assert_eq!(compact(&st).error_message(), Some("Desktop did not open."));
        }
    }
}

#[test]
fn the_keyboard_reaches_return_to_review_and_ctrl_enter_never_writes_over_a_review() {
    let mut st = app();
    let now = Instant::now();
    let mut dialog = Compact::new(&st, st.selected_session().unwrap().clone(), None);
    dialog.apply(&mut st, Ok(Update::Preview("Summary.".into())));
    dialog.edit_for_test(" Edited.");
    st.dialog = Some(Dialog::Compact(Box::new(dialog)));
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    dialogs::click(&mut st, now, BACK, 0.0);
    dialogs::key(&mut st, now, &KeyName::Enter, ctrl, None);
    assert_eq!(compact(&st).preview_text(), "Summary. Edited.", "a new summary went over the edited one");
    assert!(!compact(&st).is_review() && compact(&st).notice_text().is_some_and(|t| t.contains("Tab")));

    let focus = compact(&st).focus.text.clone();
    dialogs::key(&mut st, now, &KeyName::Tab, Mods::default(), None);
    dialogs::text_input(&mut st, "x");
    assert_eq!(compact(&st).focus.text, focus, "typing on a button edits nothing");
    dialogs::key(&mut st, now, &KeyName::Enter, Mods::default(), None);
    assert!(compact(&st).is_review(), "Tab, Enter returns to the review");
    assert_eq!(compact(&st).preview_text(), "Summary. Edited.");

    // The focused button shows its ring, and the line that names the keys fits.
    for (theme, pal) in [("light", mdshared_ui::theme::LIGHT), ("dark", mdshared_ui::theme::DARK)] {
        for (width, w, h) in [("normal", 680.0, 607.0), ("narrow", 368.0, 480.0)] {
            dialogs::click(&mut st, now, BACK, 0.0);
            dialogs::key(&mut st, now, &KeyName::Enter, ctrl, None);
            dialogs::key(&mut st, now, &KeyName::Tab, Mods::default(), None);
            let shot = format!("handover-setup-{theme}-{width}");
            let hits = paint_review(compact_mut(&mut st), w, h, 1.0, Some(&shot), pal);
            let hit = |id| hits.iter().find(|(_, t)| *t == Target::Dialog(id)).unwrap().0;
            let card = 16.0 + mdshared_ui::overlay::DIALOG_PAD;
            assert!(hit(RESUME_REVIEW).x >= card && hit(OK).right() <= w - card, "{width}: a button is cut off");
            assert!(hit(REFRESH).x >= card && hit(REFRESH).right() <= w - card, "{width}");
            dialogs::key(&mut st, now, &KeyName::Space, Mods::default(), None);
            let dialog = compact_mut(&mut st);
            dialog.message = Some(("Desktop opened with the earlier text, not your edits.".into(), false));
            paint_review(dialog, w, h, 1.0, Some(&format!("review-handover-{theme}-{width}-desktop")), pal);
        }
    }
    // Hand over is the next stop: only there does the keyboard write a new one.
    dialogs::click(&mut st, now, BACK, 0.0);
    dialogs::key(&mut st, now, &KeyName::Tab, Mods::default(), None);
    dialogs::key(&mut st, now, &KeyName::Tab, Mods::default(), None);
    dialogs::key(&mut st, now, &KeyName::Enter, Mods::default(), None);
    assert!(compact(&st).is_review() && !compact(&st).preview_text().contains("Edited."));
}

#[test]
fn a_review_left_while_claude_desktop_opens_waits_in_the_strip_and_settles_with_the_job() {
    for (escape, opens) in [(true, true), (false, false)] {
        let scratch = crate::testing::Scratch::created("cs-desktop-review-left");
        let (mut st, roots, _) = saved_review(&scratch);
        let now = Instant::now();
        let tx = opening_desktop(&mut st);
        if escape {
            dialogs::key(&mut st, now, &KeyName::Escape, Mods::default(), None);
        } else {
            dialogs::click(&mut st, now, CANCEL, 0.0);
        }
        assert!(st.dialog.is_none(), "Cancel and Escape leave a review that is opening");
        let parked = &st.compact.jobs.list[0];
        assert_eq!(parked.state, crate::handover_jobs::State::Ready);
        assert!(!parked.dialog.review_busy && parked.dialog.message.is_none(), "its buttons work when it is back");

        end_desktop(&mut st, &tx, opens);
        assert!(st.dialog.is_none());
        if opens {
            assert!(st.compact.jobs.list.is_empty(), "opened: it leaves the strip");
            assert!(compact::unopened(&roots).unwrap().is_empty());
        } else {
            assert_eq!(st.compact.jobs.list[0].dialog.error_message(), Some("Desktop did not open."));
            assert_eq!(compact::unopened(&roots).unwrap().len(), 1);
        }
    }
}

#[test]
fn a_review_parked_during_a_slow_save_never_starts_by_itself() {
    use crate::handover_jobs::Act;
    use crate::save_queue;
    for dismiss in [false, true] {
        let scratch = crate::testing::Scratch::created("cs-slow-review-save");
        let (mut st, roots, _) = saved_review(&scratch);
        let now = Instant::now();
        let Some(Dialog::Compact(dialog)) = &mut st.dialog else { panic!("the review") };
        dialog.edit_for_test(" Edited.");
        save_queue::set_threaded(true);
        let (release, wait) = mpsc::channel::<()>();
        let _slow = save_queue::submit(|| {}, move || wait.recv());
        dialogs::click(&mut st, now, OK, 0.0);
        assert!(compact(&st).review_busy, "saving first");
        // Closing the window parks it; the user then chooses to stay.
        st.park_open_review(now);
        assert!(!st.compact.jobs.list[0].dialog.review_busy, "parking withdraws the pending launch");
        let id = st.compact.jobs.list[0].id;
        if dismiss {
            st.handover_act(id, Act::Dismiss, now);
        }
        release.send(()).unwrap();
        save_queue::flush();
        save_queue::set_threaded(false);
        st.take_review_launch(now);
        if dismiss {
            assert!(st.compact.jobs.list.is_empty());
            assert!(compact::unopened(&roots).unwrap().is_empty(), "the late copy goes with the dismissed review");
            continue;
        }
        st.handover_act(id, Act::Review, now);
        assert!(!st.take_review_launch(now), "reopening starts nothing");
        assert!(st.tabs.list.is_empty() && !compact(&st).review_busy);
        let kept = compact(&st).saved.clone().unwrap();
        assert!(std::fs::read_to_string(&kept).unwrap().ends_with("Edited."), "the finished save is followed");
        assert_eq!(compact::unopened(&roots).unwrap(), [(compact(&st).session.id.clone(), kept)]);
    }
}
