use super::*;
use crate::auto_handover::Stamp;
use crate::handover_progress::{Card, Phase};
use crate::tabs::NewTab;
use crate::term::Term;
use claude_switch_core::compact::AutoHandover;
use claude_switch_core::usage::{Limit, Reading};

const HOUR: i64 = 3600;
const REFUSED: &str =
    "Claude did not write the summary on Main: You've hit your weekly limit · resets Dec 30, 9am (local time)";

fn reading(week: f64, resets_in: i64) -> Reading {
    let now = now_ms();
    let reset = Some((now / 1000) as i64 + resets_in);
    let limits = vec![Limit::legacy("five_hour", 20.0, reset), Limit::legacy("seven_day", week, reset)];
    Reading { read_at: now, limits, breakdown: Vec::new(), extra: false }
}

/// The demo's accounts Main and Work, and a tab of Main that hands over by itself.
fn window() -> (AppState, u64, String) {
    let mut st = AppState::new(Source::Demo, Some(false), Default::default());
    st.apply_scan(crate::demo::scan(&st.config));
    let session = st.sessions.iter().find(|s| s.desktop_id.is_none()).unwrap().id.clone();
    let new = NewTab { label: "t".into(), color: [0; 3], session: Some(session.clone()), account: Some("main".into()) };
    let tab = st.tabs.open(new, Term::empty((8, 4)));
    st.config.compact.auto = AutoHandover::Automatic;
    st.tabs.get_mut(tab).unwrap().auto.stamp = Some(Stamp(std::time::UNIX_EPOCH, 1));
    st.usage.set_reading("main", Some(reading(100.0, HOUR)));
    st.usage.set_reading("work", Some(reading(30.0, HOUR)));
    (st, tab, session)
}

fn chosen(st: &AppState) -> Option<(&str, &str)> {
    match &st.dialog {
        Some(Dialog::Compact(d)) => Some((d.account_slug()?, d.notice_text()?)),
        _ => None,
    }
}

#[test]
fn a_due_handover_of_an_account_out_of_usage_opens_the_dialog_for_another_one() {
    for in_place in [true, false] {
        let (mut st, tab, session) = window();
        st.auto_handover_due(tab, &session, 96, in_place);
        assert_eq!(chosen(&st), Some(("work", "Main is out of usage. Continue as Work.")));
        assert!(st.compact.auto.making.is_none(), "no summary was tried");
        let t = st.tabs.get(tab).unwrap();
        assert!(t.handover_card.is_none() && st.info.is_none(), "and nothing is reported as failed");
        assert!(!t.auto.ask && t.auto.done.is_none(), "after the reset the tab hands over by itself again");
        assert!(t.auto.regrow.is_some(), "but not at the same context");
    }
    // With usage left nothing changes: the handover is not turned into a question.
    let (mut st, tab, session) = window();
    st.usage.set_reading("main", Some(reading(99.0, HOUR)));
    st.auto_handover_due(tab, &session, 96, false);
    assert!(st.dialog.is_none());
}

#[test]
fn only_the_other_account_is_asked_to_write() {
    let (mut st, tab, session) = window();
    st.auto_handover_due(tab, &session, 96, true);
    let Some(Dialog::Compact(dialog)) = &st.dialog else { panic!("no dialog") };
    let writers = |st: &AppState| dialog.writers(st).into_iter().map(|a| a.slug).collect::<Vec<_>>();
    assert_eq!(writers(&st), ["work"]);
    assert_eq!(dialog.writer(0), "Claude (Haiku, on Work)");
    st.usage.set_reading("main", Some(reading(90.0, HOUR)));
    assert_eq!(writers(&st), ["main", "work"], "an account with usage left still writes first");
}

#[test]
fn the_account_with_the_most_usage_left_is_chosen_and_never_one_that_is_out() {
    let (mut st, _, _) = window();
    let pick = |st: &AppState| st.account_with_usage("main").map(|to| (to.slug, to.known));
    for slug in ["third", "fourth"] {
        let mut account = st.config.accounts[1].clone();
        account.slug = slug.into();
        st.config.accounts.push(account);
        let status = st.statuses["work"].clone();
        st.statuses.insert(slug.into(), status);
    }
    st.usage.set_reading("third", Some(reading(10.0, HOUR)));
    assert_eq!(pick(&st), Some(("third".into(), true)));
    st.usage.set_reading("third", Some(reading(100.0, HOUR)));
    assert_eq!(pick(&st), Some(("work".into(), true)), "before one whose usage was never read");
    st.usage.set_reading("work", Some(reading(100.0, HOUR)));
    assert_eq!(pick(&st), Some(("fourth".into(), false)));
    // The same login as Main has the same usage, and one signed out cannot write.
    st.statuses.get_mut("main").unwrap().account_uuid = Some("u".into());
    st.statuses.get_mut("fourth").unwrap().account_uuid = Some("u".into());
    assert_eq!(pick(&st), None);
    st.statuses.get_mut("fourth").unwrap().account_uuid = None;
    st.statuses.get_mut("fourth").unwrap().cli_logged_in = false;
    assert_eq!(pick(&st), None);
}

#[test]
fn without_another_account_it_waits_for_the_reset() {
    let (mut st, tab, session) = window();
    st.usage.set_reading("work", Some(reading(100.0, HOUR)));
    st.auto_handover_due(tab, &session, 96, false);
    assert!(st.dialog.is_none() && st.compact.auto.making.is_none());
    let auto = &st.tabs.get(tab).unwrap().auto;
    assert!(auto.blocked.as_ref().is_some_and(|(_, why)| *why == NOWHERE));
    assert!(auto.done.is_none() && auto.stamp.is_none() && !auto.ask, "looked at again at the next poll");
    // The week has reset.
    st.usage.set_reading("main", Some(reading(100.0, -1)));
    st.tabs.get_mut(tab).unwrap().auto.stamp = Some(Stamp(std::time::UNIX_EPOCH, 1));
    st.auto_handover_due(tab, &session, 96, false);
    let auto = &st.tabs.get(tab).unwrap().auto;
    assert!(auto.blocked.is_none() && auto.done.as_deref() == Some(session.as_str()));
}

#[test]
fn a_summary_refused_for_the_limit_opens_the_dialog_and_is_remembered() {
    let stopped = |st: &mut AppState, tab: u64, session: &str, why: &str| {
        let t = st.tabs.get_mut(tab).unwrap();
        t.auto.done = Some(session.into());
        t.handover_card = Some(Card::new(session, Phase::Summary, Instant::now()));
        st.auto_failed(tab, session, why);
    };
    let (mut st, tab, session) = window();
    st.usage.set_reading("main", None);
    stopped(&mut st, tab, &session, REFUSED);
    assert_eq!(chosen(&st).map(|c| c.0), Some("work"));
    assert!(st.tabs.get(tab).unwrap().handover_card.is_none() && st.info.is_none(), "no error card");
    assert!(st.tab_out_of_usage(tab), "the next one is not tried on this account");

    // A limit of one model, another failure, or a provider's limit: said as before.
    for why in [
        "Claude did not write the summary on Main: You've hit your Haiku limit · resets 3pm",
        "Claude did not write the summary on Main: Claude returned no usable answer",
        "OpenCode failed (usage limit reached), and Claude Code's CLI was not found.",
    ] {
        let (mut st, tab, session) = window();
        st.usage.set_reading("main", None);
        stopped(&mut st, tab, &session, why);
        assert!(st.dialog.is_none() && !st.tab_out_of_usage(tab), "{why}");
        assert!(st.tabs.get(tab).unwrap().handover_card.as_ref().is_some_and(|c| c.failure.is_some()), "{why}");
    }
}

#[test]
fn the_newer_of_a_reading_and_a_refusal_counts() {
    let (mut st, _, _) = window();
    let now = now_ms();
    st.usage.set_reading("main", Some(Reading { read_at: now - 2000, ..reading(50.0, HOUR) }));
    st.usage.refused("main", now - 1000, None);
    assert_eq!(st.usage.out_since("main", now), Some(now - 1000));
    assert_eq!(st.usage.out_since("main", now + 2 * 3_600_000), None, "asked again after an hour");
    st.usage.set_reading("main", Some(reading(50.0, HOUR)));
    assert_eq!(st.usage.out_since("main", now), None);
    let unknown = |age: u64| Reading {
        read_at: now - age,
        limits: vec![Limit::legacy("seven_day", 100.0, None)],
        breakdown: Vec::new(),
        extra: false,
    };
    st.usage.set_reading("work", Some(unknown(1000)));
    assert!(st.usage.out_since("work", now).is_some());
    st.usage.set_reading("work", Some(unknown(600_000)));
    assert!(st.usage.out_since("work", now).is_none(), "too old to tell without a reset time");
}

#[test]
fn with_paid_extra_usage_left_only_a_refusal_says_that_an_account_is_out() {
    let (mut st, tab, session) = window();
    let now = now_ms();
    let paid = |age: u64| Reading { extra: true, read_at: now - age, ..reading(100.0, HOUR) };
    st.usage.set_reading("main", Some(paid(2000)));
    assert!(!st.tab_out_of_usage(tab));
    st.auto_handover_due(tab, &session, 96, false);
    assert!(st.dialog.is_none(), "the tab hands over by itself");
    // Refused all the same: a later reading at the limit does not take that back, one below it does.
    st.usage.refused("main", now - 1000, None);
    assert_eq!(st.usage.out_since("main", now), Some(now - 1000));
    st.usage.set_reading("main", Some(paid(0)));
    assert!(st.tab_out_of_usage(tab));
    st.usage.set_reading("main", Some(Reading { extra: true, ..reading(50.0, HOUR) }));
    assert!(!st.tab_out_of_usage(tab));
}

fn paid() -> Reading {
    Reading { extra: true, ..reading(100.0, HOUR) }
}

fn dialog(st: &mut AppState) -> &mut crate::compact_dialog::Compact {
    let Some(Dialog::Compact(dialog)) = &mut st.dialog else { panic!("no dialog") };
    dialog
}

#[test]
fn an_account_with_only_paid_extra_usage_left_is_never_the_other_account() {
    // By itself the handover waits, as with no account left at all.
    let (mut st, tab, session) = window();
    st.usage.set_reading("work", Some(paid()));
    st.auto_handover_due(tab, &session, 96, false);
    assert!(st.dialog.is_none() && st.compact.auto.making.is_none());
    assert!(st.tabs.get(tab).unwrap().auto.blocked.as_ref().is_some_and(|(_, why)| *why == NOWHERE));
    // Taken up by the user on the idle offer: said, and nothing opens.
    assert!(st.idle_out_of_usage(Instant::now(), tab, (&session, 1)));
    assert!(st.dialog.is_none() && st.toasts.find(|t| t.contains(NOWHERE)).is_some());
    // Where Switch asks first, the dialog opens with no account chosen, and nothing can be written.
    st.config.compact.auto = AutoHandover::Ask;
    st.tabs.get_mut(tab).unwrap().auto.stamp = Some(Stamp(std::time::UNIX_EPOCH, 1));
    st.auto_handover_due(tab, &session, 96, false);
    let writers = |st: &AppState| match &st.dialog {
        Some(Dialog::Compact(d)) => d.writers(st).into_iter().map(|a| a.slug).collect::<Vec<_>>(),
        _ => panic!("no dialog"),
    };
    let notice = "Main is out of usage, and no other account has included usage left. Choose an account.";
    let open = dialog(&mut st);
    assert_eq!((open.account_slug(), open.notice_text()), (None, Some(notice)));
    assert!(writers(&st).is_empty());
    // One that was never read comes before it.
    let mut account = st.config.accounts[1].clone();
    account.slug = "third".into();
    st.config.accounts.push(account);
    let status = st.statuses["work"].clone();
    st.statuses.insert("third".into(), status);
    assert_eq!(st.account_with_usage("main").map(|to| (to.slug, to.known)), Some(("third".into(), false)));
}

#[test]
fn the_dialog_does_not_start_with_paid_extra_usage_and_names_it_in_the_accounts_row() {
    let (mut st, tab, _) = window();
    let session = st.sessions.iter().find(|s| s.desktop_id.is_none()).unwrap().clone();
    st.usage.set_reading("main", Some(paid()));
    // No account named: the current one is passed over.
    st.ask_compact_session(session.clone(), false);
    assert_eq!(chosen(&st), Some(("work", "Main has only paid extra usage left. Continue as Work.")));
    st.dialog = None;
    st.usage.set_reading("work", Some(paid()));
    st.ask_compact_session(session, false);
    let notice =
        "Main has only paid extra usage left, and no other account has included usage left. Choose an account.";
    let open = dialog(&mut st);
    assert_eq!((open.account_slug(), open.notice_text()), (None, Some(notice)));
    assert_eq!(open.account_label(usize::MAX), "Choose an account");
    assert_eq!(open.account_label(1), "Work (uses paid extra usage)");
    let Some(Dialog::Compact(mut open)) = st.dialog.take() else { panic!("no dialog") };
    open.make_with_claude(&mut st);
    assert!(!open.is_review() && open.notice_text() == Some("Choose an account."), "nothing is written");
    // Chosen by hand it is used.
    open.choose_account_for_test(&mut st, 1);
    assert_eq!(open.account_slug(), Some("work"));
    assert_eq!(open.writers(&st).into_iter().map(|a| a.slug).collect::<Vec<_>>(), ["work"]);
    // The account the tab is on already stays chosen.
    st.ask_tab_compact(tab, None);
    assert_eq!(dialog(&mut st).account_slug(), Some("main"));
    assert_eq!(dialog(&mut st).account_label(0), "Main (uses paid extra usage)");
}

#[test]
fn a_chosen_account_writes_when_the_tabs_own_has_only_paid_extra_usage_left() {
    let writers = |opens_as| {
        let (mut st, tab, _) = window();
        st.usage.set_reading("main", Some(paid()));
        assert!(!st.tab_out_of_usage(tab), "it still answers, for money");
        st.ask_tab_compact(tab, opens_as);
        let Some(Dialog::Compact(open)) = &st.dialog else { panic!("no dialog") };
        (open.writers(&st).into_iter().map(|a| a.slug).collect::<Vec<_>>(), open.writer(0).into_owned())
    };
    assert_eq!(writers(Some("work")), (vec!["work".to_owned()], "Claude (Haiku, on Work)".to_owned()));
    assert_eq!(writers(None).0, ["main"], "nobody chose another one");
}
#[test]
fn a_question_before_claude_is_asked_says_when_it_costs_extra() {
    let (mut st, _, _) = window();
    assert_eq!(st.paid_note("main"), "");
    st.usage.set_reading("main", Some(paid()));
    assert_eq!(st.paid_note("main"), "\n\nMain has only paid extra usage left, so this costs extra.");
}

#[test]
fn a_limit_refusal_at_landing_opens_the_other_account_without_a_retry() {
    use crate::auto_handover::landing::{Failure, Found};
    let (mut st, tab, session) = window();
    st.usage.set_reading("main", None);
    let t = st.tabs.get_mut(tab).unwrap();
    t.auto.done = Some(session.clone());
    t.handover_card = Some(Card::new(&session, Phase::Summary, Instant::now()));
    let failure = Failure { why: REFUSED.into(), ask: false };
    assert!(st.landing_ended(tab, &session, &Found::default(), Err(failure)).is_none());
    assert_eq!(chosen(&st).map(|c| c.0), Some("work"));
    assert!(st.tab_out_of_usage(tab));
    assert!(st.auto_lands_later(tab).is_none());
    assert!(st.tabs.get(tab).unwrap().handover_card.is_none());
}

#[test]
fn a_limit_while_writing_ahead_is_remembered_without_interrupting_the_turn() {
    use crate::auto_handover::landing::{Ahead, Failure};
    let (mut st, tab, session) = window();
    st.usage.set_reading("main", None);
    st.tabs.get_mut(tab).unwrap().auto.landing.of(&session);
    let job = mdshared_app::job::Job::start(|| {}, |_, _| Err(Failure { why: REFUSED.into(), ask: false })).unwrap();
    while job.running() {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    st.compact.auto.ahead = Some(Ahead {
        tab,
        account: "main".into(),
        session,
        job,
        found: Default::default(),
        fell_back: Default::default(),
    });
    st.take_ahead(Instant::now());
    assert!(st.tab_out_of_usage(tab));
    assert!(st.dialog.is_none());
}
