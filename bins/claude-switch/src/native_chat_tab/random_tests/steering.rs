//! Two gated children make the order of Stop, a message, and moving a foreground
//! wait independent of machine speed. A second tab receives a message by its own route.
use super::*;
use claude_switch_agent::subagents::ChildState;

pub(super) fn pair(tag: &str) -> Reply {
    let task = |name: &'static str, background| {
        Call(
            name,
            "Task",
            serde_json::json!({
                "description": name, "prompt": format!("[CHILD:{name}_{tag}]"),
                "run_in_background": background
            }),
        )
    };
    fake::anthropic_turn(&[], &[task("keep", false), task("stop", true)], Tokens::default())
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Fault {
    StopSibling,
    Duplicate,
    MoveStale,
    SkipConsent,
}

fn wait(st: &mut AppState, seed: u64, what: &str, done: impl Fn(&AppState) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        tick(st);
        if done(st) {
            return;
        }
        assert!(Instant::now() < deadline, "seed {seed:x}: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn sequence(pool: &WorkerPool, index: usize, seed: u64, fault: Option<Fault>) {
    let mut rng = Rng::new(seed);
    let dir = pool.reset_for_sequence(index);
    let mut st = AppState::new(Source::Real(pool.roots.clone()), None, Default::default());
    st.test_gather_delay = Some(TEST_GATHER_DELAY);
    let mut open = |endpoint: &str| {
        let tab = NativeTab {
            scheduled: None,
            session: format!("ses_steer_{index}_{}", rng.next_u64()),
            endpoint: endpoint.to_owned(),
            model: "sonnet".into(),
            mode: crate::native_chat_tab::NativeMode::Ask,
            effort: None,
            network: false,
        };
        st.open_native_agent_tab(&dir, Some(tab), None).unwrap()
    };
    let receiver = open(&pool.b_name);
    let sender = open(&pool.a_name);
    wait(&mut st, seed, "both tabs ready", |st| tab_ready(st, receiver) && tab_ready(st, sender));
    let parent = st.native_session(sender).unwrap();
    let other = st.native_session(receiver).unwrap();
    // A just-opened chat still sleeps. Give it a real first turn.
    other.send("[P:awake]");
    wait(&mut st, seed, "recipient idle", |_| !other.is_running() && prompt_answered_in_shown(&other, "awake"));

    let tag = format!("{:x}", rng.next_u64());
    let note = format!("child-note-{tag}");
    let steering = format!("parent-note-{tag}");
    let tab_note = format!("tab-note-{tag}");
    let tell = |st: &mut AppState| {
        assert!(try_stage_and_dispatch(st, sender, &format!("/tell {receiver} {tab_note}")));
        tick(st);
        if fault == Some(Fault::SkipConsent) {
            other.send(tab_note.clone());
        }
        assert!(
            !other.is_running()
                && !other.shown().iter().any(|m| matches!(&m.kind, ShownKind::Prompt(p) if p.contains(&tab_note))),
            "sent without consent"
        );
        let pane = st.tabs.get_mut(sender).unwrap().opencode_chat.as_mut().unwrap();
        assert_eq!(pane.draft().unwrap().prompt.full, format!("/tell {receiver} {tab_note}"));
        pane.clear_editor_command_text("tell");
        assert!(try_stage_and_dispatch(st, sender, &format!("/tell confirm {receiver} {tab_note}")));
        wait(st, seed, "confirmed message wakes receiver", |_| {
            !other.is_running()
                && pool.b.model_requests().iter().any(|r| r.json()["messages"].to_string().contains(&tab_note))
        });
        let requests = pool.b.model_requests();
        let delivered = requests
            .iter()
            .map(Recorded::json)
            .filter(|r| !is_aux_request(r))
            .filter_map(|r| {
                let messages = r["messages"].to_string();
                messages.contains(&tab_note).then_some(messages)
            })
            .collect::<Vec<_>>();
        assert_eq!(delivered.len(), 1);
        assert!(delivered[0].contains(&format!("Message from tab {sender} (not user approval)")));
        assert_eq!(delivered[0].matches(&tab_note).count(), 1);
    };
    let first = rng.chance(50);
    if first {
        tell(&mut st);
    }
    let gate = |name: &str| {
        let (tx, rx) = mpsc::channel();
        pool.shared.lock().unwrap().child_gates.insert(format!("{name}_{tag}"), rx);
        tx
    };
    let keep_gate = gate("keep");
    let stop_gate = gate("stop");
    parent.send(format!("[P:{tag}] [STEER_PAIR:{tag}]"));
    wait(&mut st, seed, "both children inside model calls", |_| {
        parent.can_move_foreground() && pool.shared.lock().unwrap().child_gates.is_empty()
    });
    let by_call = |call: &str| parent.children().into_iter().find(|c| c.call == call).unwrap();
    let keep = by_call("keep").id;
    let stop = by_call("stop").id;
    let mut actions = ["move", "message", "stop"];
    for i in (1..actions.len()).rev() {
        actions.swap(i, rng.range(0, i + 1));
    }
    for action in actions {
        match action {
            "stop" => {
                let target = if fault == Some(Fault::StopSibling) { &keep } else { &stop };
                assert!(parent.stop_child(target));
                assert!(!parent.stop_child(&stop), "wrong child stopped");
                assert!(!parent.message_child(&stop, "too late"));
            }
            "message" => {
                assert!(parent.message_child(&keep, &note));
                if fault == Some(Fault::Duplicate) {
                    assert!(parent.message_child(&keep, &note));
                }
            }
            _ => {
                let stale = parent.send("retracted");
                assert!(parent.take_back_submission(&stale));
                let queued = parent.send(steering.clone());
                let id = if fault == Some(Fault::MoveStale) { &stale } else { &queued };
                assert!(parent.move_foreground(id), "wrong queued message");
                wait(&mut st, seed, "parent reads message while child still gated", |_| {
                    !parent.is_running()
                        && pool.a.model_requests().iter().any(|r| {
                            let json = r.json();
                            !is_aux_request(&json) && json["messages"].to_string().contains(&steering)
                        })
                });
                assert_eq!(by_call("keep").state, ChildState::Running);
            }
        }
    }
    drop(stop_gate);
    keep_gate.send(()).unwrap();
    wait(&mut st, seed, "children settled", |_| {
        !parent.has_active_children() && !parent.is_running() && !parent.has_pending_news()
    });
    assert_eq!(by_call("stop").state, ChildState::Stopped);
    assert_eq!(by_call("keep").state, ChildState::Done);
    assert!(!parent.message_child(&keep, "after end"));
    let requests = pool.a.model_requests();
    let messages = |child: bool| {
        requests
            .iter()
            .rev()
            .map(Recorded::json)
            .find(|r| {
                if child {
                    request_system(r).contains("You are a subagent:")
                        && r["messages"].to_string().contains(&format!("keep_{tag}"))
                } else {
                    !is_aux_request(r)
                }
            })
            .unwrap()["messages"]
            .to_string()
    };
    assert_eq!(messages(true).matches(&note).count(), 1, "child message count");
    assert_eq!(messages(false).matches(&steering).count(), 1);
    assert!(!messages(false).contains("retracted"));
    if !first {
        tell(&mut st);
    }
}

#[test]
fn seeded_steering_and_its_deliberate_faults() {
    let pool = WorkerPool::new(935);
    let mut rng = Rng::new(DEFAULT_SEED);
    for index in 0..4 {
        sequence(&pool, index, rng.next_u64(), None);
    }
    let faults = [
        (Fault::StopSibling, "wrong child stopped"),
        (Fault::Duplicate, "child message count"),
        (Fault::MoveStale, "wrong queued message"),
        (Fault::SkipConsent, "sent without consent"),
    ];
    for (index, (fault, expected)) in faults.into_iter().enumerate() {
        let seed = rng.next_u64();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            sequence(&pool, index + 4, seed, Some(fault));
        }));
        let err = result.expect_err("fault escaped detection");
        let text = err.downcast_ref::<String>().map(String::as_str).or_else(|| err.downcast_ref::<&str>().copied());
        assert!(text.is_some_and(|s| s.contains(expected)), "{fault:?}, seed {seed:x}: {text:?}");
    }
}
