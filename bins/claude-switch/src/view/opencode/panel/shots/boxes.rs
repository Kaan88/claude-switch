//! The Agents page's boxes and a subagent's page: what they show, and that a press only acts on
//! what it was drawn for.

use super::*;
use crate::opencode_chat::panels::{Child, ChildState, ChildWork, PanelRequest, WorkAction};
use crate::state::Target;

const RUNNING: &str = "job_gew_1-synthetic-state-fixture-roundtri";
const TALL: f32 = 1800.;

fn agent(id: &str, state: ChildState, started: i64) -> Child {
    Child {
        id: id.into(),
        name: "explore".into(),
        title: format!("Work of {id}"),
        state,
        started,
        ..Default::default()
    }
}

/// A native chat with two subagents, one running and one done with all that can be known of it.
fn boxes_pane() -> OpenCodePane {
    let mut pane = sample_pane();
    pane.set_native();
    pane.drain();
    pane.set_panel_open(true);
    pane.panel.side = Some(Side::Agents);
    let now = i64::try_from(claude_switch_core::usage::now_ms()).unwrap();
    let mut a = agent("ses_a", ChildState::Running, now - 95_000);
    a.title = "Find where the panel keeps its scroll place".into();
    a.model = Some(ModelRef { provider: "stub".into(), id: "claude-sonnet-4".into(), variant: Some("high".into()) });
    a.work = ChildWork {
        last_tool: Some("Grep scroll place".into()),
        start: Some("The offset is kept in the panel's own state. Next I look at the restore path.".into()),
        text: Some("…is kept in the panel's own state. The restore path reads it back before the first frame.".into()),
        usage: Some(claude_switch_agent::Usage {
            input: 48_200,
            output: 1_900,
            cache_read: Some(31_000),
            calls: 6,
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut b = a.clone();
    b.id = "ses_b".into();
    b.title = "List the tests of the side panel".into();
    b.state = ChildState::Finished;
    b.started = now - 600_000;
    b.ended = Some(now - 480_000);
    b.work.cost_nanos = Some(41_300_000);
    b.work.result = Some(
        "The side panel has three groups of tests:\n\n1. Its regions and how they scroll.\n2. The cards' order.\n\
         3. The buttons of each card.\n\nNone of them opens a card in a narrow window, and none looks at both themes."
            .into(),
    );
    pane.status.panels.children = Arc::new(vec![a, b]);
    pane
}

fn child(id: &str) -> Key {
    Key::Child(id.into())
}

fn acts(pane: &OpenCodePane, key: &Key) -> Vec<(Act, Rect)> {
    let of = |(r, h): &(Rect, PanelHit)| match h {
        PanelHit::Act(k, _, act) if k == key => Some((*act, *r)),
        _ => None,
    };
    pane.panel.hits.iter().filter_map(of).collect()
}

fn names(pane: &OpenCodePane, key: &Key) -> Vec<Act> {
    acts(pane, key).into_iter().map(|(act, _)| act).collect()
}

fn rect(pane: &OpenCodePane, key: &Key, act: Act) -> Rect {
    acts(pane, key).into_iter().find(|(a, _)| *a == act).unwrap_or_else(|| panic!("no {act:?} in {key:?}")).1
}

fn draw(pane: &mut OpenCodePane) {
    render_at(pane, true, TALL, 1.);
}

/// Opens or closes a box by its head.
fn toggle(pane: &mut OpenCodePane, key: &Key) {
    draw(pane);
    let head = pane.panel.hits.iter().find(|(_, h)| *h == PanelHit::Box(key.clone())).unwrap().0;
    assert_eq!(click_panel(pane, head.cx(), head.y + 8.), Some(PanelEvent::Redraw), "in place, nothing is sent");
    draw(pane);
}

fn press(pane: &mut OpenCodePane, key: &Key, act: Act) -> Option<PanelEvent> {
    let r = rect(pane, key, act);
    click_panel(pane, r.cx(), r.cy())
}

#[test]
fn a_box_opens_and_closes_in_place_and_stays_open_when_its_agent_ends() {
    let mut pane = boxes_pane();
    let key = child("ses_a");
    draw(&mut pane);
    assert!(acts(&pane, &key).is_empty(), "no button on a closed box");
    toggle(&mut pane, &key);
    assert_eq!(names(&pane, &key), [Act::Open, Act::Details, Act::Message, Act::Stop]);
    let (_, head, all) = pane.panel.agent_rows.as_ref().unwrap().1.boxes[0];
    let top = hit_y(&pane, PanelHit::Box(key.clone()));
    for (act, r) in acts(&pane, &key) {
        assert!(r.y > top + head && r.bottom() < top + all, "{act:?} is inside the box");
        // Where a closed card is pressed twice, no button of the opened one lies.
        assert!(r.y >= top + super::super::CHILD_H, "{act:?} is under a double click");
    }
    let children = Arc::make_mut(&mut pane.status.panels.children);
    children[0].state = ChildState::Stopped;
    children[0].ended = Some(children[0].started + 90_000);
    children[0].work.result = Some("It was stopped.".into());
    draw(&mut pane);
    assert_eq!(names(&pane, &key), [Act::Open, Act::Result], "still open, with what an ended one offers");
    toggle(&mut pane, &key);
    assert!(acts(&pane, &key).is_empty() && pane.panel.agent_rows.as_ref().unwrap().1.boxes.is_empty());
}

#[test]
fn a_press_acts_on_the_agent_it_was_drawn_for_after_the_list_reorders() {
    let mut pane = boxes_pane();
    let (a, b) = (child("ses_a"), child("ses_b"));
    toggle(&mut pane, &a);
    toggle(&mut pane, &b);
    let open = rect(&pane, &a, Act::Open);
    let full = rect(&pane, &b, Act::Result);
    // A new one goes to the top, and the first one ends: nothing is where it was.
    let children = Arc::make_mut(&mut pane.status.panels.children);
    children.insert(0, agent("ses_c", ChildState::Running, i64::MAX / 2));
    children[1].state = ChildState::Finished;
    pane.panel.observe_order(&pane.status.panels);
    assert_eq!(
        click_panel(&mut pane, open.cx(), open.cy()),
        Some(PanelEvent::Command(Command::ViewChild(Some("ses_a".into()))))
    );
    let result = WorkAction::Agent { id: "ses_b".into(), full: true };
    assert_eq!(click_panel(&mut pane, full.cx(), full.cy()), Some(PanelEvent::Work(result)));
    // Drawn again between the press and the release: the release is over something else.
    let r = rect(&pane, &a, Act::Open);
    pane.panel.pointer_press(r.cx(), r.cy(), Button::Left, 1, Mods::default());
    Arc::make_mut(&mut pane.status.panels.children).insert(0, agent("ses_d", ChildState::Running, i64::MAX / 2 + 1));
    draw(&mut pane);
    let event = pane.panel.pointer_release(r.cx(), r.cy(), Button::Left, &pane.status.panels);
    assert!(!matches!(event, Some(PanelEvent::Command(_) | PanelEvent::Work(_))), "{event:?}");
    // One that is gone: its old button does nothing.
    let r = rect(&pane, &a, Act::Open);
    Arc::make_mut(&mut pane.status.panels.children).retain(|c| c.id != "ses_a");
    assert_eq!(click_panel(&mut pane, r.cx(), r.cy()), Some(PanelEvent::Redraw));
}

#[test]
fn stop_asks_inside_the_box_and_a_double_click_never_confirms_it() {
    for (width, scale) in [(W, 1.), (760., 1.25)] {
        let mut pane = boxes_pane();
        let key = child("ses_a");
        let started = pane.status.panels.children[0].started;
        toggle(&mut pane, &key);
        render_size(&mut pane, true, width, TALL, scale);
        let stop = rect(&pane, &key, Act::Stop);
        for (x, y) in [(stop.x + 1., stop.cy()), (stop.cx(), stop.cy()), (stop.right() - 1., stop.cy())] {
            assert_eq!(click_panel(&mut pane, x, y), Some(PanelEvent::Redraw));
            render_size(&mut pane, true, width, TALL, scale);
            assert!(names(&pane, &key).contains(&Act::End), "it asks");
            assert_ne!(pane.panel.hit(x, y), Some(&PanelHit::Act(key.clone(), started, Act::End)));
            // The second press of a double click takes the question back.
            assert_eq!(click_panel(&mut pane, x, y), Some(PanelEvent::Redraw));
            render_size(&mut pane, true, width, TALL, scale);
            assert!(!names(&pane, &key).contains(&Act::End));
        }
    }
    let mut pane = boxes_pane();
    let key = child("ses_a");
    let started = pane.status.panels.children[0].started;
    toggle(&mut pane, &key);
    // A closed box forgets the question.
    press(&mut pane, &key, Act::Stop);
    toggle(&mut pane, &key);
    toggle(&mut pane, &key);
    assert!(!names(&pane, &key).contains(&Act::End));
    press(&mut pane, &key, Act::Stop);
    draw(&mut pane);
    let request = PanelRequest::StopChild { id: "ses_a".into(), started };
    assert_eq!(press(&mut pane, &key, Act::End), Some(PanelEvent::Command(Command::Panel(request))));
    // Its workflow owns it: neither a message nor a stop from here.
    Arc::make_mut(&mut pane.status.panels.children)[0].workflow_managed = true;
    draw(&mut pane);
    assert_eq!(names(&pane, &key), [Act::Open, Act::Details]);
}

#[test]
fn the_second_press_of_a_double_click_never_lands_on_a_button() {
    // An opened box low in the list scrolls up, and its buttons come under the pointer.
    let many = || {
        let mut pane = boxes_pane();
        let children = Arc::make_mut(&mut pane.status.panels.children);
        for n in 1..8 {
            let one = Child { id: format!("ses_{n}"), started: children[0].started - n, ..children[0].clone() };
            children.push(one);
        }
        pane
    };
    let mut met = 0;
    for height in [700., 820., 940.] {
        for key in (1..8).map(|n| child(&format!("ses_{n}"))) {
            let mut pane = many();
            render_at(&mut pane, true, height, 1.);
            let Some(head) = pane.panel.hits.iter().find(|(_, h)| *h == PanelHit::Box(key.clone())).map(|(r, _)| *r)
            else {
                continue;
            };
            for (part, x) in [1., 2., 3.].into_iter().flat_map(|part| [(part, head.x + 30.), (part, head.x + 90.)]) {
                let y = head.y + head.h * part / 4.;
                let mut pane = many();
                render_at(&mut pane, true, height, 1.);
                click_panel(&mut pane, x, y);
                render_at(&mut pane, true, height, 1.);
                if !matches!(pane.panel.hit(x, y), Some(PanelHit::Act(..))) {
                    continue;
                }
                met += 1;
                pane.panel.pointer_press(x, y, Button::Left, 2, Mods::default());
                assert_eq!(pane.panel.pressed, None, "{key:?} at {height}");
                let event = pane.panel.pointer_release(x, y, Button::Left, &pane.status.panels);
                assert!(matches!(event, None | Some(PanelEvent::Redraw)), "{event:?}");
                assert!(pane.panel.confirm.is_none() && pane.panel.open.contains(&key));
                // A press of its own takes the button.
                pane.panel.pointer_press(x, y, Button::Left, 1, Mods::default());
                assert!(matches!(pane.panel.pressed, Some(PanelHit::Act(..))));
            }
        }
    }
    assert!(met > 0, "no button came under the pointer: the panel is not short enough");
}

#[test]
fn open_follows_the_conversation_that_is_shown() {
    let mut pane = boxes_pane();
    let (a, b) = (child("ses_a"), child("ses_b"));
    toggle(&mut pane, &a);
    toggle(&mut pane, &b);
    for viewing in [Some("ses_a"), Some("ses_b"), None] {
        pane.status.panels.viewing = viewing.map(str::to_owned);
        draw(&mut pane);
        for (key, id) in [(&a, "ses_a"), (&b, "ses_b")] {
            assert_eq!(names(&pane, key).contains(&Act::Open), viewing != Some(id), "{id} while {viewing:?}");
        }
    }
}

#[test]
fn show_call_never_leads_to_a_newer_call_with_the_same_id() {
    use claude_switch_core::transcript::timestamp_ms;
    let mut pane = boxes_pane();
    let key = child("ses_a");
    let children = Arc::make_mut(&mut pane.status.panels.children);
    children[0].call = "call_a".into();
    children[0].started = timestamp_ms("2026-12-16T10:15:07Z").unwrap();
    let call = |time: &str| {
        let mut item = crate::view::opencode::tests::edit_tool_item();
        item.timestamp = Some(time.into());
        if let ItemKind::Tool { id, .. } = &mut item.kind {
            *id = "call_a".into();
        }
        item
    };
    let (own, newer) = (ItemId { offset: 3, block: 0 }, ItemId { offset: 9, block: 0 });
    pane.model.set_items([(newer, call("2026-12-16T10:20:00Z"))]);
    pane.model.revision += 1;
    toggle(&mut pane, &key);
    assert_eq!(pane.call_of(&key), None, "its own call is not loaded");
    assert!(!names(&pane, &key).contains(&Act::Call));
    pane.model.set_items([(own, call("2026-12-16T10:15:06Z")), (newer, call("2026-12-16T10:20:00Z"))]);
    pane.model.revision += 1;
    draw(&mut pane);
    assert_eq!(pane.call_of(&key), Some(own));
    assert!(names(&pane, &key).contains(&Act::Call));
}

#[test]
fn only_an_open_box_is_laid_out_again_for_what_its_agent_does() {
    let mut pane = boxes_pane();
    let work = |pane: &mut OpenCodePane, tool: &str| {
        let work = &mut Arc::make_mut(&mut pane.status.panels.children)[0].work;
        work.last_tool = Some(tool.into());
        work.start = Some(format!("After {tool}").into());
        pane.panel.observe_order(&pane.status.panels);
    };
    work(&mut pane, "Read a");
    let first = ordered(&mut pane, 100).unwrap();
    work(&mut pane, "Read b");
    assert!(Arc::ptr_eq(&first, &ordered(&mut pane, 100).unwrap()), "every box is closed");
    pane.panel.toggle_box(child("ses_b"));
    work(&mut pane, "Read c");
    let other = ordered(&mut pane, 100).unwrap();
    work(&mut pane, "Read d");
    assert!(Arc::ptr_eq(&other, &ordered(&mut pane, 100).unwrap()), "another one is open");
    pane.panel.toggle_box(child("ses_a"));
    work(&mut pane, "Read e");
    let open = ordered(&mut pane, 100).unwrap();
    work(&mut pane, "Read f");
    assert!(!Arc::ptr_eq(&open, &ordered(&mut pane, 100).unwrap()), "its open box says it");
}

/// The worker jobs of a native chat; the running one has a process and takes messages if `able`.
fn jobs_pane(able: bool) -> OpenCodePane {
    let mut pane = worker_pane();
    pane.set_native();
    pane.panel.side = Some(Side::Agents);
    let mut workers = pane.status.panels.workers.clone();
    let mut job = (**workers[1].state.as_ref().unwrap()).clone();
    job.child_pid = Some(4242);
    job.last_tool = Some("cargo test".into());
    job.takes_messages = able;
    workers[1].state = Some(Arc::new(job));
    let mut done = (**workers[0].state.as_ref().unwrap()).clone();
    done.reply = Some("Checked all three systems.\nNothing blocks the release.".into());
    workers[0].state = Some(Arc::new(done));
    pane.set_workers_for_test(workers);
    pane
}

#[test]
fn a_worker_jobs_box_offers_only_what_its_state_allows() {
    let mut pane = jobs_pane(false);
    let key = Key::Worker(RUNNING.into());
    toggle(&mut pane, &key);
    assert_eq!(names(&pane, &key), [Act::Open, Act::Stop], "its bridge takes no messages: no dead button");
    let mut pane = jobs_pane(true);
    toggle(&mut pane, &key);
    assert_eq!(names(&pane, &key), [Act::Open, Act::Message, Act::Stop]);
    let dir = pane.status.panels.workers[1].state.as_ref().unwrap().dir.clone();
    let message = WorkAction::Message(RUNNING.into(), Some(dir.clone()));
    assert_eq!(press(&mut pane, &key, Act::Message), Some(PanelEvent::Work(message)));
    press(&mut pane, &key, Act::Stop);
    draw(&mut pane);
    let end = rect(&pane, &key, Act::End);
    let stop = WorkAction::Stop { job: RUNNING.into(), dir, owner: std::process::id(), pid: 4242 };
    assert_eq!(click_panel(&mut pane, end.cx(), end.cy()), Some(PanelEvent::Work(stop)));
    // Another process than the one asked about is not ended.
    draw(&mut pane);
    press(&mut pane, &key, Act::Stop);
    draw(&mut pane);
    let end = rect(&pane, &key, Act::End);
    let mut job = (**pane.status.panels.workers[1].state.as_ref().unwrap()).clone();
    job.child_pid = Some(4243);
    pane.status.panels.workers[1].state = Some(Arc::new(job));
    assert_eq!(click_panel(&mut pane, end.cx(), end.cy()), Some(PanelEvent::Redraw));
    let done = Key::Worker("job_gew_2-cross-platform-workspace-readine".into());
    toggle(&mut pane, &done);
    assert_eq!(names(&pane, &done), [Act::Open, Act::Result]);
}

#[test]
fn a_box_leaves_out_what_is_not_known() {
    use super::super::boxes::{child_facts, preview};
    let labels = |c: &Child, dir: &str| -> Vec<&str> {
        child_facts(c, Path::new(dir), true).into_iter().map(|(label, _)| label).collect()
    };
    assert_eq!(labels(&Child { id: "x".into(), ..Default::default() }, ""), ["Status", "ID"]);
    let pane = boxes_pane();
    let known = ["Model", "Effort", "Folder", "Status", "Started", "Ended", "Duration", "Last tool", "ID"];
    assert_eq!(labels(&pane.status.panels.children[1], "/repo"), known);
    assert!(!labels(&pane.status.panels.children[0], "/repo").contains(&"Ended"));
    // An end before the start is a clock that was set: no duration is made of it.
    let mut odd = pane.status.panels.children[1].clone();
    odd.ended = Some(odd.started - 5);
    assert!(!labels(&odd, "/repo").contains(&"Duration"));
    // A job whose file no folder holds.
    let mut pane = jobs_pane(true);
    let key = Key::Worker("job_gew_3-inspector-cli-privacy-tests".into());
    toggle(&mut pane, &key);
    assert_eq!(names(&pane, &key), [Act::Open]);
    assert_eq!(preview(" \n "), None);
    assert_eq!(preview("one\n\ntwo").as_deref(), Some("one\ntwo"));
    assert!(preview(&"word ".repeat(200)).is_some_and(|s| s.ends_with('…') && s.chars().count() <= 321));
}

#[test]
fn open_boxes_fit_a_narrow_panel_in_both_themes() {
    for dark in [true, false] {
        for width in [760., 900., W] {
            let mut pane = boxes_pane();
            let mut jobs = jobs_pane(true);
            pane.set_workers_for_test(std::mem::take(&mut jobs.status.panels.workers));
            let keys = [child("ses_a"), child("ses_b"), Key::Worker(RUNNING.into())];
            for key in &keys {
                pane.panel.toggle_box(key.clone());
            }
            pane.panel.confirm = Some((keys[0].clone(), pane.status.panels.children[0].started));
            render_size(&mut pane, dark, width, 2600., 1.5);
            let list = pane.panel.cards.viewport;
            for key in &keys {
                let buttons = acts(&pane, key);
                assert!(!buttons.is_empty(), "{key:?} at {width}");
                for (i, (act, r)) in buttons.iter().enumerate() {
                    assert!(r.x > list.x && r.right() < list.right(), "{act:?} at {width}: {r:?} in {list:?}");
                    let apart =
                        |b: &Rect| r.right() <= b.x || b.right() <= r.x || r.bottom() <= b.y || b.bottom() <= r.y;
                    assert!(buttons[i + 1..].iter().all(|(_, b)| apart(b)), "{act:?} at {width}");
                }
            }
        }
    }
}

#[test]
fn a_box_offers_its_call_only_while_it_is_loaded() {
    let mut pane = boxes_pane();
    let key = child("ses_a");
    Arc::make_mut(&mut pane.status.panels.children)[0].call = "call_a".into();
    toggle(&mut pane, &key);
    assert!(!names(&pane, &key).contains(&Act::Call));
    let mut tool = crate::view::opencode::tests::edit_tool_item();
    if let ItemKind::Tool { id, .. } = &mut tool.kind {
        *id = "call_a".into();
    }
    pane.model.set_items([(ItemId { offset: 7, block: 0 }, tool)]);
    pane.model.revision += 1;
    draw(&mut pane);
    assert_eq!(press(&mut pane, &key, Act::Call), Some(PanelEvent::ShowCall(key)));
}

/// The window with `pane` in a tab and its subagent `id`'s page open.
fn agent_page(pane: OpenCodePane, id: &str, dark: bool) -> crate::state::AppState {
    let mut st = crate::view::chat::readme_shots::window(dark);
    st.start_demo_workers();
    let tab = st.tabs.active.unwrap();
    st.tabs.get_mut(tab).unwrap().opencode_chat = Some(Box::new(pane));
    st.open_agent_details(tab, id.into(), false);
    st
}

#[test]
fn a_subagents_page_shows_only_what_is_known_and_leads_to_its_conversation() {
    use crate::view::chat::readme_shots::{Size, settled_at};
    let size = || Size { w: 1100., h: 800., scale: 1. };
    let mut st = agent_page(boxes_pane(), "ses_a", true);
    let targets = |st: &mut crate::state::AppState| -> Vec<Target> {
        settled_at(st, Instant::now(), size());
        st.hits.iter().map(|(_, t)| *t).collect()
    };
    let shown = targets(&mut st);
    for want in [Target::WorkerBack, Target::AgentTranscript, Target::AgentMessage, Target::WorkerCancel] {
        assert!(shown.contains(&want), "{want:?}");
    }
    assert!(!shown.contains(&Target::WorkerCall), "its call is not loaded");
    // Stop asks first.
    st.workers_activate(Target::WorkerCancel);
    assert!(matches!(st.dialog.take(), Some(crate::dialogs::Dialog::Confirm { .. })));
    // A done one of before this window: no buttons to act on it, and the page still draws.
    let mut pane = boxes_pane();
    Arc::make_mut(&mut pane.status.panels.children)[1].work = ChildWork::default();
    let mut st = agent_page(pane, "ses_b", false);
    let shown = targets(&mut st);
    assert!(!shown.contains(&Target::AgentMessage) && !shown.contains(&Target::WorkerCancel));
    st.workers_activate(Target::AgentTranscript);
    assert!(!st.tabs.worker_details, "back in the chat, on its way to the conversation");
}

#[test]
#[ignore = "writes offscreen frames of the Agents boxes and a subagent's page"]
fn native_box_shots() {
    use crate::view::chat::readme_shots::{Size, settled_at};
    let dir = output_dir();
    std::fs::create_dir_all(&dir).unwrap();
    for (theme, dark) in [("dark", true), ("light", false)] {
        for (size, width) in [("wide", W), ("narrow", 760.)] {
            for name in ["closed", "agent", "result", "worker", "stop"] {
                let mut pane = boxes_pane();
                pane.set_workers_for_test(jobs_pane(true).status.panels.workers.clone());
                let key = match name {
                    "closed" => None,
                    "result" => Some(child("ses_b")),
                    "worker" => Some(Key::Worker(RUNNING.into())),
                    _ => Some(child("ses_a")),
                };
                if let Some(key) = key {
                    pane.panel.toggle_box(key.clone());
                    if name == "stop" {
                        pane.panel.confirm = Some((key, pane.status.panels.children[0].started));
                    }
                }
                render_size(&mut pane, dark, width, 1150., 1.5);
                let bmp = render_size(&mut pane, dark, width, 1150., 1.5);
                bmp.write_png(&dir.join(format!("box-{name}-{size}-{theme}.png"))).unwrap();
            }
        }
        for (id, name) in [("ses_a", "running"), ("ses_b", "done")] {
            for (size, wide) in
                [(Size { w: 1280., h: 760., scale: 1.5 }, "wide"), (Size { w: 760., h: 760., scale: 1.5 }, "narrow")]
            {
                let mut st = agent_page(boxes_pane(), id, dark);
                let bmp = settled_at(&mut st, Instant::now(), size);
                bmp.write_png(&dir.join(format!("agent-page-{name}-{wide}-{theme}.png"))).unwrap();
            }
        }
    }
    eprintln!("Wrote box screenshots to: {}", dir.display());
}
