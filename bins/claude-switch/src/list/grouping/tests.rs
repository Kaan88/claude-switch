use super::*;
use crate::source::Source;

fn demo() -> AppState {
    let mut st = AppState::new(Source::Demo, Some(false), Default::default());
    st.apply_scan(crate::demo::scan(&st.config));
    st
}

#[test]
fn a_copy_inherits_only_a_name_the_user_gave() {
    let copy = "dddddddd-0000-4000-8000-000000000004";
    for given in [None, Some("My garden")] {
        let mut st = demo();
        let source = st.sessions.iter().find(|s| !s.is_native() && st.marks.name(&s.id).is_none()).unwrap().clone();
        if let Some(name) = given {
            assert!(st.rename_session(&source.id, name));
        }
        assert!(st.record_copy(copy, &source.id));
        assert_eq!((st.marks.parent(copy), st.marks.name(copy)), (Some(source.id.as_str()), None));
        assert_eq!(st.given_name(copy).as_deref(), given);
    }
}

#[test]
fn project_rows_include_the_worktree_and_pins_but_the_folder_option_splits_them() {
    let mut st = demo();
    st.config.sessions_mode = Mode::Projects;
    let key = format!("project:{}", st.project(6).unwrap().key);
    st.rebuild_view();
    let group = st.groups.iter().find(|g| g.key == key).unwrap();
    assert_eq!(group.name, "trail-planner");
    assert!(group.rows.contains(&0) && group.rows.contains(&3) && group.rows.contains(&6));
    assert!(group.rows.windows(2).all(|w| st.sessions[w[0]].last_active_ms >= st.sessions[w[1]].last_active_ms));
    assert!(st.grouping.project_summary[&key].contains("1 running · 0 waiting"));
    st.config.group_by_folder = true;
    st.rebuild_view();
    assert!(!st.groups.iter().any(|g| g.rows.contains(&6) && g.rows.contains(&0)));
}

#[test]
fn project_rows_and_heading_use_current_time_and_the_newest_row_even_with_scrambled_input() {
    let mut st = demo();
    st.config.sessions_mode = Mode::Projects;
    let key = format!("project:{}", st.project(0).unwrap().key);
    st.sessions.reverse();
    st.rebuild_view();
    let group = st.groups.iter().find(|g| g.key == key).unwrap();
    let times: Vec<_> = group.rows.iter().map(|&i| st.sessions[i].last_active_ms).collect();
    assert!(times.len() > 3 && times.windows(2).all(|w| w[0] >= w[1]));
    for minutes in [3, 8] {
        let now = times[0] + minutes * 60_000;
        assert!(st.project_heading_summary(group, now).unwrap().starts_with(&format!("{minutes} min ago")));
    }
}

#[test]
fn entering_projects_does_not_scroll_past_the_newest_rows_to_reveal_an_old_selection() {
    let mut st = demo();
    st.sections.view = 240.0;
    let old = st.sessions[180].id.clone();
    st.select(&old);
    st.config.sessions_mode = Mode::Projects;
    st.rebuild_after_mode_change();
    assert_eq!(st.sections.scroll, 0.0);
    let top = st.sections.nav(None, mdshared_ui::rows::Nav::Home).and_then(|e| st.session_at(e)).unwrap();
    assert_eq!(st.selected.as_deref(), Some(st.sessions[top].id.as_str()));
    assert_ne!(st.selected.as_deref(), Some(old.as_str()));
}

#[test]
fn threads_fold_only_earlier_matches_and_related_navigation_reveals_them() {
    let mut st = demo();
    st.config.sessions_mode = Mode::Threads;
    st.rebuild_view();
    let first = st.sessions[0].id.clone();
    let earlier = st.sessions[3].id.clone();
    assert_eq!(st.grouping.earlier.get(&0), Some(&3));
    assert!(st.entry_of(&first).is_some() && st.entry_of(&earlier).is_none());
    st.select(&first);
    assert_eq!(st.grouping.related[0], (earlier.clone(), Relation::Earlier));
    st.select(&earlier);
    st.reveal_selected();
    assert!(st.entry_of(&earlier).is_some());
    assert_eq!(st.grouping.related[0], (first.clone(), Relation::Later));
    st.toggle_thread(0);
    assert!(st.entry_of(&earlier).is_none());
    assert_eq!(st.selected.as_deref(), Some(first.as_str()));
    st.filter = Filter::Running;
    st.rebuild_view();
    assert!(st.grouping.earlier.is_empty());
    assert_eq!(st.groups.iter().map(|g| g.rows.len()).sum::<usize>(), 2);
}

#[test]
fn related_reuses_the_scan_snapshot_and_returns_five_live_visible_matches() {
    let mut st = demo();
    let project = st.project(0).unwrap().key.clone();
    let eligible: Vec<_> = (10..st.sessions.len())
        .filter(|&i| st.project(i).is_some_and(|p| p.key == project) && st.related_visible(&st.sessions[i]))
        .take(7)
        .collect();
    assert_eq!(eligible.len(), 7);
    let mut scan = crate::demo::scan(&st.config);
    for i in std::iter::once(0).chain(eligible.iter().copied()) {
        scan.sessions[i].grouping.first_prompt = Some("quux needle frobnicate".into());
        scan.sessions[i].last_prompt = "quux needle frobnicate".into();
    }
    let scan = scan.with_related();
    let index = Arc::clone(&scan.related);
    st.apply_scan(scan);
    let hidden = &st.sessions[eligible[0]];
    assert!(st.marks.hide(&hidden.id, &hidden.file, true));
    assert!(!st.related_visible(hidden));
    // Row activity can change between scans; selection must still use the immutable scan index.
    st.sessions[0].grouping.first_prompt = None;
    st.sessions[0].last_prompt = "unrelated words".into();
    let mut select = |i: usize| {
        let id = st.sessions[i].id.clone();
        st.select(&id);
    };
    select(1);
    select(0);
    assert!(Arc::ptr_eq(&st.grouping.related_index, &index));
    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while st.grouping.pending.as_ref().is_some_and(Job::running) {
        assert!(std::time::Instant::now() < until);
        std::thread::yield_now();
    }
    assert!(st.take_related());
    let similar: Vec<_> =
        st.grouping.related.iter().filter(|(_, r)| *r == Relation::Similar).map(|(id, _)| st.by_id[id]).collect();
    assert_eq!(similar, eligible[1..6]);
}

#[test]
fn topic_mode_is_conditional_and_filtering_and_local_edits_preserve_hiding_and_archive() {
    let mut st = demo();
    st.config.sessions_mode = Mode::Topics;
    st.rebuild_view();
    assert_eq!(st.list_mode(), Mode::Topics);
    assert!(st.groups.iter().any(|g| g.name == "No topic"));
    st.search.set_text("interface");
    st.rebuild_view();
    assert!(st.groups.iter().any(|g| g.name == "Interface"));
    st.search.clear();
    st.filter = Filter::Archived;
    st.rebuild_view();
    assert!(st.groups.iter().flat_map(|g| &g.rows).all(|&i| st.is_archived(&st.sessions[i])));
    for s in &st.sessions {
        st.marks.set_topic(&s.id, &s.file, "");
    }
    st.rebuild_view();
    assert_eq!(st.list_mode(), Mode::Recent);
}

#[test]
fn a_session_named_by_its_id_comes_first_and_is_found_when_hidden() {
    let mut st = demo();
    st.config.show_hidden = false;
    // The oldest session, hidden: an ordinary search does not list it.
    let i = (0..st.sessions.len()).min_by_key(|&i| st.sessions[i].last_active_ms).unwrap();
    let (id, file) = (st.sessions[i].id.clone(), st.sessions[i].file.clone());
    st.marks.hide(&id, &file, true);
    st.search.set_text(&st.sessions[i].title.clone());
    st.rebuild_view();
    assert!(st.groups.iter().flat_map(|g| &g.rows).all(|&r| r != i), "hidden from an ordinary search");
    // Its id, a prefix of it, or a pasted resume line: first, in a group of its own.
    for query in [id.clone(), id[..8].to_owned(), format!("claude --resume {id}")] {
        st.search.set_text(&query);
        st.rebuild_view();
        let first = &st.groups[0];
        assert_eq!((first.name.as_str(), first.rows.as_slice()), ("Session id", &[i][..]), "{query}");
        assert!(st.groups[1..].iter().flat_map(|g| &g.rows).all(|&r| r != i), "listed once");
        assert!(st.row_flags(&st.sessions[i]).hidden, "its row says it is hidden");
    }
    // Another filter than All or Hidden still applies.
    st.filter = Filter::Running;
    st.rebuild_view();
    assert!(st.groups.iter().flat_map(|g| &g.rows).all(|&r| r != i));
}

#[test]
fn the_list_search_ranks_within_groups_takes_filters_and_puts_meaning_last() {
    let mut st = demo();
    st.config.sessions_mode = Mode::Projects;
    st.config.group_by_folder = true;
    let shown = |st: &mut AppState, q: &str| {
        st.search.set_text(q);
        st.rebuild_view();
        st.groups.iter().flat_map(|g| g.rows.clone()).collect::<Vec<_>>()
    };
    // Three sessions of one folder: the oldest has the word in its title, the newest only in its
    // prompt, the middle one in a long prompt only as scattered letters.
    let folder = st.sessions[0].cwd.clone();
    let mut same: Vec<usize> = (0..st.sessions.len())
        .filter(|&i| {
            st.sessions[i].cwd == folder
                && st.list_session_visible(&st.sessions[i], false)
                && !st.marks.pinned(&st.sessions[i].id)
        })
        .collect();
    same.sort_by_key(|&i| std::cmp::Reverse(st.sessions[i].last_active_ms));
    let (newest, middle, oldest) = (same[0], same[1], same[2]);
    st.sessions[oldest].title = "Quokka export".into();
    st.sessions[newest].last_prompt = "please look at the quokka export".into();
    st.sessions[middle].last_prompt = format!("{} quiet output, kind kites, a", "x ".repeat(300));
    let rows = shown(&mut st, "quokka");
    assert_eq!(rows, [oldest, newest], "the title first, though older; no scattered letters");
    assert_eq!(shown(&mut st, "title:quokka"), [oldest]);
    assert_eq!(shown(&mut st, "prompt:quokka"), [newest]);
    assert_eq!(shown(&mut st, "quokka prompt:look"), [newest]);
    assert!(shown(&mut st, "caustica").is_empty());
    // Search by meaning finds a session the words do not, after them, and not under a filter.
    st.config.meaning.enabled = true;
    let digest = claude_switch_core::meaning::Digest {
        basis: 1,
        active_ms: u64::MAX,
        engine: "claude".into(),
        summary: "Marsupial data export".into(),
        keywords: vec!["quokka".into()],
        subject: None,
    };
    st.meaning.cache.digests.insert(st.sessions[middle].id.clone(), digest);
    assert_eq!(shown(&mut st, "quokka"), [oldest, newest, middle]);
    assert_eq!(shown(&mut st, "title:quokka"), [oldest]);
    // Threads come in match order, a thread's own rows newest first.
    st.config.sessions_mode = Mode::Threads;
    shown(&mut st, "quokka");
    for g in &st.groups {
        assert!(g.rows.windows(2).all(|w| st.sessions[w[0]].last_active_ms >= st.sessions[w[1]].last_active_ms));
    }
}

#[test]
fn a_filter_waiting_for_its_word_lists_like_an_empty_search() {
    for mode in [Mode::Threads, Mode::Projects] {
        let mut st = demo();
        st.config.sessions_mode = mode;
        let view = |st: &mut AppState, text: &str| {
            st.search.set_text(text);
            st.after_search();
            let groups: Vec<_> = st.groups.iter().map(|g| (g.key.clone(), g.rows.clone())).collect();
            let collapsed: Vec<_> = (0..st.groups.len()).map(|k| st.sections.is_collapsed(k)).collect();
            (groups, collapsed)
        };
        view(&mut st, "");
        if mode == Mode::Projects {
            let key = st.groups.iter().map(|g| g.key.clone()).find(|k| !k.starts_with("thread:")).unwrap();
            st.collapsed.insert(key);
        }
        let empty = view(&mut st, "");
        assert_eq!(empty.1.contains(&true), mode == Mode::Projects, "{mode:?}: a folded group");
        assert!(empty.0.iter().flat_map(|(_, rows)| rows).all(|&i| !st.is_archived(&st.sessions[i])));
        if mode == Mode::Threads {
            assert!(!st.grouping.earlier.is_empty(), "threads are folded to their newest row");
        }
        for blank in ["in:", "title:", "branch:", "title:\"\"", "\"", "in: title:"] {
            assert_eq!(view(&mut st, blank), empty, "{mode:?} {blank}");
        }
    }
}

#[test]
fn automatic_selection_skips_collapsed_claude_groups() {
    let mut st = AppState::new(Source::Demo, Some(true), Default::default());
    st.config.sessions_mode = Mode::Projects;
    st.config.group_by_folder = true;
    let mut scan = crate::demo::scan(&st.config);
    scan.sessions.truncate(2);
    scan.sessions[0].cwd = "beta".into();
    scan.sessions[1].cwd = "gamma".into();
    st.apply_scan(scan);
    assert_eq!(st.groups.len(), 2);
    st.sections.set_collapsed(0, true);
    st.select_first();
    assert_eq!(st.selected.as_ref(), Some(&st.sessions[st.groups[1].rows[0]].id));
    st.sections.set_collapsed(1, true);
    st.select_first();
    assert!(st.selected.is_none());
}

#[test]
fn a_refresh_between_clicks_cannot_open_a_different_session() {
    use crate::list::press_entry;
    let mut st = AppState::new(Source::Demo, Some(true), Default::default());
    let mut scan = crate::demo::scan(&st.config);
    scan.sessions.truncate(1);
    st.apply_scan(scan);
    let id = st.sessions[0].id.clone();
    let entry = st.entry_of(&id).unwrap();
    assert_eq!(press_entry(&mut st, entry, 1, false), None);
    let mut scan = crate::demo::scan(&st.config);
    scan.sessions.truncate(1);
    scan.sessions[0].id = "another-session".into();
    st.apply_scan(scan);
    assert_eq!(st.entry_of("another-session"), Some(entry));
    assert_eq!(press_entry(&mut st, entry, 2, false), None);
    assert_eq!(press_entry(&mut st, entry, 1, false), None);
    assert_eq!(press_entry(&mut st, entry, 2, false), Some(crate::actions::OPEN_LAST));
}
