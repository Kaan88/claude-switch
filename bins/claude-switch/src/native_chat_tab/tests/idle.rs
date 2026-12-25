//! An actual session, closed and reopened with the request clock moved back.
use super::*;
use crate::view::chat::readme_shots::{Size, chat_window, frame_at, settled_at};
use claude_switch_core::usage::now_ms;
use mdshared_ui::{
    host::KeyPress,
    keys::{KeyName, Mods},
};
use std::time::Duration;

fn large() -> fake::Reply {
    fake::anthropic_turn(&["The cache check passes."], &[], Tokens { input: 139_995, output: 5, ..Tokens::default() })
}

/// A large chat last used two hours ago, in its file, and the window that will open it. `edit`
/// changes each record of the file.
fn old_file(model: &FakeModel, edit: impl Fn(&mut serde_json::Value)) -> (AppState, NativeTab, PathBuf, PathBuf, i64) {
    let (mut st, id, file, saved, dir) = tab_with_a_turn("idle", model, "Check the cache");
    st.close_tab_now(id);
    let then = now_ms() as i64 - 7_200_000;
    let mut journal = String::new();
    for line in std::fs::read_to_string(&file).unwrap().lines() {
        let mut record: serde_json::Value = serde_json::from_str(line).unwrap();
        if record["request_ms"].is_number() {
            record["request_ms"] = then.into();
        }
        if record["type"] == "assistant" {
            record["native"]["created"] = (then / 1000).into();
        }
        edit(&mut record);
        journal.push_str(&format!("{record}\n"));
    }
    std::fs::write(&file, journal).unwrap();
    st.config.compact.idle_offer = true;
    st.config.compact.idle_tokens = 80_000;
    st.config.compact.auto = AutoHandover::Automatic;
    st.config.compact.auto_point = HardPoint::Tokens(100_000);
    (st, saved, dir, file, then)
}

fn old_chat(model: &FakeModel, draft: Option<DraftText>) -> (AppState, u64, i64) {
    let (mut st, saved, dir, _, then) = old_file(model, |_| {});
    let id = st.open_native_agent_tab(&dir, Some(saved), draft).unwrap();
    opened(&mut st, id);
    (st, id, then)
}

#[test]
fn restored_large_tabs_only_offer_and_never_spend_on_open() {
    let model = FakeModel::start(vec![large(), large(), large()]);
    let mut tabs: Vec<_> = (0..3).map(|_| old_chat(&model, None)).collect();
    for (st, id, then) in &mut tabs {
        let now = Instant::now();
        st.check_native_points(now);
        st.check_native_points(now + Duration::from_secs(8000));
        assert!(!st.native_lives[id].writing());
        assert_eq!(st.native_lives[id].meter.tokens.load(Ordering::Relaxed), 0);
        let at = |s: &AppState, ms| s.tab_idle_offer(s.tabs.get(*id).unwrap(), now, ms);
        let wait = st.config.native_agent.endpoints[0].cold_wait().as_millis() as i64;
        assert!(at(st, *then - 1).is_none());
        assert!(at(st, *then + wait - 1).is_none());
        assert_eq!(at(st, *then + wait).unwrap().context, 140_000);
        st.config.compact.idle_tokens = 140_001;
        assert!(st.shown_idle_offer(now).is_none());
        st.config.compact.idle_tokens = 140_000;
        st.config.compact.idle_offer = false;
        assert!(st.shown_idle_offer(now).is_none());
        st.config.compact.idle_offer = true;
        assert!(st.shown_idle_offer(now).is_some());
    }
    assert_eq!(model.model_requests().len(), 3);
}

#[test]
fn idle_offer_compact_here_writes_once_in_this_native_session() {
    let model =
        FakeModel::start(vec![large(), fake::anthropic_turn(&[r#"{"goal":"check cache"}"#], &[], Tokens::default())]);
    let (mut st, id, _) = old_chat(&model, None);
    let now = Instant::now();
    let session = live_session(&st, id);
    st.accept_idle_offer(now);
    assert!(st.native_lives[&id].writing());
    assert!(st.shown_idle_offer(now).is_none());
    st.accept_idle_offer(now);
    wait(&mut st, "compacted here", |s| notice(s, id).as_deref() == Some(crate::native_chat::COMPACTED));
    assert_eq!(session.id(), live_session(&st, id).id());
    assert_eq!(model.model_requests().len(), 2);
    assert!(model.model_requests()[1].json().to_string().contains("Write a checkpoint"));
}

fn enter(st: &mut AppState, id: u64) -> bool {
    let key = KeyPress { name: Some(KeyName::Enter), mods: Mods::default(), text: None, repeat: false };
    let pane = st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap();
    pane.key(Instant::now(), &key).checkpoint_send
}

#[test]
fn idle_offer_holds_the_whole_draft_and_continue_rearms_after_an_answer() {
    let model = FakeModel::start(vec![large(), large(), fake::anthropic_turn(&["Cache test"], &[], Tokens::default())]);
    let mut draft = typed_picture_draft();
    let prefix = "Compare the notes\n";
    let pasted = "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\n";
    draft.prompt.full = format!("{prefix}{pasted}Which changed?");
    draft.prompt.pastes.push(prefix.len()..prefix.len() + pasted.len());
    let (mut st, id, then) = old_chat(&model, Some(draft.clone()));
    st.config.compact.auto = AutoHandover::Off;
    let now = Instant::now();
    let mut image = mdshared_text::Bitmap::new(900, 230);
    let mut gfx = mdshared_ui::gfx::Gfx::new();
    let mut bar = |s: &mut AppState| {
        s.draw_idle_handover_bar(&mut mdshared_ui::gfx::Painter::new(&mut image, &mut gfx, 1.), 0., 900., now)
    };
    bar(&mut st);
    assert!(!enter(&mut st, id));
    let pane = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap();
    assert_eq!(pane.draft(), Some(draft));
    assert!(pane.composer_notice().is_some_and(|s| s.contains("Continue here")));
    assert_eq!(model.model_requests().len(), 1);
    st.dismiss_idle_offer(now);
    assert!(st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().composer_notice().is_none());
    assert_eq!(bar(&mut st), 0.);
    assert!(enter(&mut st, id));
    st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().tag_staged_ops(1);
    dispatch_send(&mut st, id);
    // A title event can still reach the pane after the meter reports idle.
    // Keep the observed offer instead of racing another event on a second read.
    let next = std::cell::Cell::new(None);
    wait(&mut st, "the next idle offer after the answer", |s| {
        if model.model_requests().len() < 2 {
            return false;
        }
        let offer = s.tab_idle_offer(s.tabs.get(id).unwrap(), now, now_ms() as i64 + 7_200_000);
        next.set(offer.map(|o| o.usage_ms));
        next.get().is_some()
    });
    assert!(model.model_requests()[1].json()["messages"].to_string().contains("Compare the notes"));
    assert!(!model.model_requests()[1].json().to_string().contains("Write a checkpoint"));
    assert!(st.shown_idle_offer(now).is_none());
    assert!(next.get().unwrap() > then);
}

#[test]
fn idle_offer_matches_claude_shots() {
    use crate::auto_handover::{IdleSample, stamp};
    use crate::state::Target;
    let model = FakeModel::start(vec![large()]);
    let (mut native, id, then) = old_chat(&model, None);
    let now = Instant::now();
    let demo = crate::demo::Transcript::new_showcase(None).unwrap();
    let (mut claude, other) = chat_window(native.pal().dark, &demo);
    claude.source = native.source.clone();
    claude.config.compact.idle_offer = true;
    claude.config.compact.set_continue_in(ContinueIn::SameSession);
    let session = native.tabs.get(id).unwrap().native.as_ref().unwrap().session.clone();
    let tab = claude.tabs.get_mut(other).unwrap();
    tab.resume_id = Some(session.clone());
    tab.pane.as_mut().unwrap().chat = crate::view::chat::Chat::demo();
    tab.pane.as_mut().unwrap().chat_info_mut().usage_ms = None;
    tab.pane.as_mut().unwrap().chat_info_mut().context = Some(140_000);
    tab.auto.idle_sample = Some(IdleSample {
        session,
        stamp: stamp(demo.path()).unwrap(),
        context: Some(140_000),
        usage_ms: Some(then),
        cache_ttl: Some(native.config.native_agent.endpoints[0].cold_wait()),
        ended: true,
    });
    let wall = now_ms() as i64;
    let offer = claude.tab_idle_offer(claude.tabs.get(other).unwrap(), now, wall).unwrap();
    assert_eq!(native.tab_idle_offer(native.tabs.get(id).unwrap(), now, wall), Some(offer));
    let out = std::env::var_os("CS_SHOT_DIR").map(PathBuf::from);
    for w in [1300, 460] {
        let size = Size { w: w as f32, h: 790., scale: 1. };
        let mut targets = Vec::new();
        let mut bars = Vec::new();
        for (name, st) in [("claude", &mut claude), ("native", &mut native)] {
            let mut anim = mdshared_ui::anim::Animator::new();
            st.config.compact.idle_offer = false;
            frame_at(st, &mut anim, now, size);
            let top = st.main_top as usize;
            st.config.compact.idle_offer = true;
            let image = if out.is_some() { settled_at(st, now, size) } else { frame_at(st, &mut anim, now, size) };
            let stride = image.width as usize * 4;
            bars.push(image.pixels[top * stride..st.main_top as usize * stride].to_vec());
            let hits: Vec<_> = st
                .hits
                .iter()
                .filter_map(|(rect, t)| match t {
                    Target::IdleHandoverAccept => Some((true, *rect)),
                    Target::IdleHandoverDismiss => Some((false, *rect)),
                    _ => None,
                })
                .collect();
            assert_eq!(hits.len(), 2);
            targets.push(hits);
            if let Some(dir) = &out {
                std::fs::create_dir_all(dir).unwrap();
                image.write_png(&dir.join(format!("idle-{name}-{w}.png"))).unwrap();
            }
        }
        assert_eq!(targets[0], targets[1]);
        assert!(bars[0] == bars[1], "the idle bars at {w} differ");
    }
}

#[test]
fn idle_offer_waits_for_turn_queue_handover_switch_and_undo() {
    use crate::opencode_chat::types::ModelRef;
    let (release, gate) = std::sync::mpsc::channel();
    let model = FakeModel::start(vec![large(), fake::Reply::Gate(gate, Box::new(large())), large(), large()]);
    let (mut st, id, _) = old_chat(&model, None);
    st.config.compact.auto = AutoHandover::Off;
    let now = Instant::now();
    let offered = |s: &AppState| s.tab_idle_offer(s.tabs.get(id).unwrap(), now, now_ms() as i64 + 7_200_000).is_some();
    assert!(offered(&st));
    let meter = st.native_lives[&id].meter.clone();
    *meter.switch.lock().unwrap() = Some(ModelRef { provider: "Claude".into(), id: "other".into(), variant: None });
    assert!(!offered(&st));
    *meter.switch.lock().unwrap() = None;
    st.native_lives.get_mut(&id).unwrap().handover_waiting = true;
    assert!(!offered(&st));
    st.native_lives.get_mut(&id).unwrap().handover_waiting = false;
    let s = live_session(&st, id);
    let prompt = s.shown().into_iter().find_map(|m| m.message_id).unwrap();
    s.stage_undo(&prompt, false).unwrap();
    assert!(!offered(&st));
    s.redo(false).unwrap();
    st.drain_opencode_chats(now);
    assert!(offered(&st));
    s.history_file().unwrap().set_title("Busy").unwrap();
    meter.prompt_suggestions.store(false, Ordering::Relaxed);
    s.send("Work");
    assert!(!offered(&st));
    s.send("Queued");
    assert!(!offered(&st));
    release.send(()).unwrap();
    wait(&mut st, "the turn ends", |s| offered(s));
}

#[test]
fn idle_offer_skips_a_cacheless_endpoint() {
    let model = FakeModel::start(vec![large()]);
    let (mut st, id, _) = old_chat(&model, None);
    let now = Instant::now();
    assert!(st.shown_idle_offer(now).is_some());
    st.config.native_agent.endpoints[0].format = NativeFormat::Responses;
    st.native_lives.get_mut(&id).unwrap().endpoint = Some(st.config.native_agent.endpoints[0].clone());
    assert!(st.shown_idle_offer(now).is_none());
}

#[test]
fn idle_offer_waits_for_a_question_or_a_running_child() {
    use serde_json::json;
    for child in [false, true] {
        let (release, gate) = std::sync::mpsc::channel();
        let gate = std::sync::Mutex::new(Some(gate));
        let parent = std::sync::atomic::AtomicUsize::new(0);
        let model = FakeModel::start_dynamic(move |req| {
            let data = req.json();
            let messages = data["messages"].as_array().unwrap();
            if messages[0].to_string().contains("Review separately") {
                return fake::Reply::Gate(gate.lock().unwrap().take().unwrap(), Box::new(large()));
            }
            if parent.fetch_add(1, Ordering::Relaxed) != 1 {
                return large();
            }
            let call = if child {
                fake::Call(
                    "child",
                    "Task",
                    json!({"description":"review","prompt":"Review separately","run_in_background":true}),
                )
            } else {
                fake::Call(
                    "which",
                    "AskUserQuestion",
                    json!({"questions":[{"header":"Test","question":"Which tests?","options":[{"label":"All","description":"Everything"},{"label":"Unit","description":"Unit tests"}]}]}),
                )
            };
            fake::anthropic_turn(&[], &[call], Tokens::default())
        });
        let (mut st, id, _) = old_chat(&model, None);
        st.config.compact.auto = AutoHandover::Off;
        assert!(st.shown_idle_offer(Instant::now()).is_some());
        let session = live_session(&st, id);
        session.history_file().unwrap().set_title("Cache test").unwrap();
        st.native_lives[&id].meter.prompt_suggestions.store(false, Ordering::Relaxed);
        session.send("Check");
        wait(&mut st, "waiting", |_| {
            if child { session.has_active_children() && !session.is_running() } else { session.is_asking() }
        });
        st.drain_opencode_chats(Instant::now());
        assert!(st.tab_idle_offer(st.tabs.get(id).unwrap(), Instant::now(), now_ms() as i64 + 7_200_000).is_none());
        let _ = release.send(());
        session.stop();
    }
}

#[test]
fn an_estimated_size_is_marked_in_the_warning_and_the_tab_menu() {
    use crate::state::MenuKind;
    for estimated in [false, true] {
        let model = FakeModel::start(vec![large()]);
        let (mut st, saved, dir, ..) = old_file(&model, |record| {
            let notes = record.pointer_mut("/native/metadata/operations/native").and_then(|v| v.as_object_mut());
            if let Some(notes) = notes.filter(|_| estimated) {
                notes.remove("context");
            }
        });
        st.config.compact.idle_tokens = 1;
        let id = st.open_native_agent_tab(&dir, Some(saved), None).unwrap();
        opened(&mut st, id);
        let (_, offer) = st.shown_idle_offer(Instant::now()).unwrap();
        assert_eq!(offer.estimated, estimated);
        let text = claude_switch_core::rollover::idle_compact_offer_text(&offer);
        assert_eq!(text.contains("holds ≈"), estimated, "{text}");
        st.tab_handover_point_menu(id, mdshared_ui::gfx::Rect::new(0., 0., 100., 24.));
        let Some((MenuKind::TabHandoverPoint(_), menu)) = &st.menu else { panic!("no menu") };
        let header = &menu.items[0].label;
        assert!(header.ends_with(" used"), "{header}");
        assert_eq!(header.contains("context, ≈"), estimated, "{header}");
    }
}

#[test]
fn a_read_only_tab_gets_no_offer_until_it_takes_the_chat_over() {
    let model = FakeModel::start(vec![large()]);
    let (mut st, saved, dir, file, _) = old_file(&model, |_| {});
    let mut config = agent_config(&endpoint(&model.url), String::new(), "sonnet");
    config.cwd = dir.clone();
    let owner = claude_switch_agent::Session::open_file(saved.session.clone(), config, &file, Arc::new(|| {})).unwrap();
    let id = st.open_native_agent_tab(&dir, Some(saved), None).unwrap();
    opened(&mut st, id);
    let session = live_session(&st, id);
    assert!(session.is_read_only());
    let status = st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().attention_status().unwrap();
    assert_eq!(status.panels.context.tokens, Some(140_000), "the size alone would warn");
    assert!(st.shown_idle_offer(Instant::now()).is_none());
    drop(owner);
    let _ = session.prepare_action();
    assert!(!session.is_read_only());
    wait(&mut st, "the offer after the takeover", |s| s.shown_idle_offer(Instant::now()).is_some());
    assert_eq!(model.model_requests().len(), 1);
}
