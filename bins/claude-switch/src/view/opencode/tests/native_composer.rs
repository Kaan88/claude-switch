//! Tests for native agent composer parity (bar slots/order, Mode, Effort, Context, Handover,
//! Clear, Details, pinned slash commands, narrow-width folding, and subsequent composer items).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use claude_switch_core::transcript::{Item, ItemId, ItemKind};
use mdshared_text::Bitmap;
use mdshared_ui::gfx::{Gfx, Painter, Rect};
use mdshared_ui::host::Button;
use mdshared_ui::keys::{KeyName, Mods};

use super::super::composer::{NativeComposerPrefs, NativeMode, PickerKind, ToolbarHit};
use super::super::{OpenCodePane, PaneEvent};
use super::{FakePort, dark_pal, light_pal, ready_status};
use crate::opencode_chat::types::{Command, LinkState, ModelInfo, ModelRef, RunState, Status, Update};
use crate::view::chat::Control;

mod drafts;

fn native_status() -> Status {
    let mut status = ready_status();
    status.client_commands = Some(crate::native_chat::CLIENT_COMMANDS);
    status.model =
        Some(ModelRef { provider: "gw".into(), id: "claude-sonnet-5-5".into(), variant: Some("medium".into()) });
    status.models = vec![ModelInfo {
        provider: "gw".into(),
        id: "claude-sonnet-5-5".into(),
        name: "claude-sonnet-5-5".into(),
        variants: vec!["low".into(), "medium".into(), "high".into(), "max".into()],
        hidden_alias: false,
        note: None,
        default_variant: None,
        images: Some(true),
    }];
    status.panels.context.tokens = Some(12_340);
    status.panels.context.limit = Some(200_000);
    status
}

fn make_native_pane(status: Status) -> (OpenCodePane, FakePort) {
    let port = FakePort::new();
    port.set_native_endpoint(claude_switch_core::config::Endpoint {
        name: "gw".into(),
        format: claude_switch_core::config::NativeFormat::Anthropic,
        base_url: "http://127.0.0.1:1".into(),
        ..Default::default()
    });
    port.push_status(status);
    let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/work/proj"), String::new());
    pane.set_native();
    (pane, port)
}

fn draw_at(pane: &mut OpenCodePane, w: u32, h: u32, dark: bool) {
    let mut gfx = Gfx::new();
    let mut bmp = Bitmap::new(w, h);
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    let pal = if dark { dark_pal() } else { light_pal() };
    pane.draw(&mut p, &pal, Rect::new(0.0, 0.0, w as f32, h as f32), Instant::now(), false, true);
}

fn click(pane: &mut OpenCodePane, r: Rect) -> Option<PaneEvent> {
    let now = Instant::now();
    let p_ev = pane.pointer_press(r.cx(), r.cy(), Button::Left, 1, Mods::default(), now);
    let r_ev = pane.pointer_release(r.cx(), r.cy(), Button::Left, Mods::default(), now);
    r_ev.or(p_ev)
}

#[test]
fn native_composer_shows_configured_slots_in_order_without_terminal_reserve() {
    let (mut pane, _port) = make_native_pane(native_status());
    draw_at(&mut pane, 1100, 640, true);

    // Every default chip is present on one line, with Details and Attach, and no Terminal chip.
    for hit in [
        ToolbarHit::Model,
        ToolbarHit::Effort,
        ToolbarHit::Context,
        ToolbarHit::Mode,
        ToolbarHit::Handover,
        ToolbarHit::Clear,
        ToolbarHit::Commands,
        ToolbarHit::Attach,
        ToolbarHit::Details,
    ] {
        assert!(pane.composer.hit_rect(hit).is_some(), "missing toolbar hit {hit:?}");
    }
    assert!(pane.composer.hit_rect(ToolbarHit::Terminal).is_none(), "native tab never draws Terminal");
    assert!(!pane.composer.layout.stacked, "all default chips fit on one row at 1100 px");
    // No duplicate floating Details toggle chip when the toolbar shows Details.
    assert!(pane.panel.toggle_chip_rect().is_none(), "no duplicate floating Details chip");

    // Verify no space is reserved for a hidden terminal control: Attach sits immediately left of Details.
    let attach = pane.composer.hit_rect(ToolbarHit::Attach).unwrap();
    let details = pane.composer.hit_rect(ToolbarHit::Details).unwrap();
    assert!(
        (details.x - attach.right()).abs() <= 6.0,
        "Attach ({attach:?}) should sit directly beside Details ({details:?})"
    );

    // Reorder slots and configure an own command + /compact choice.
    let prefs = NativeComposerPrefs {
        chips: vec![Control::Clear, Control::Mode, Control::Compact, Control::Model],
        own_commands: vec!["/review".into(), String::new(), String::new()],
        pins: Vec::new(),
        mode: NativeMode::Edits,
        all_tools: false,
        sandbox_available: false,
        prompt_suggestions: false,
    };
    pane.composer.native_prefs = prefs;
    draw_at(&mut pane, 1100, 640, false);

    let clear = pane.composer.hit_rect(ToolbarHit::Clear).unwrap();
    let mode = pane.composer.hit_rect(ToolbarHit::Mode).unwrap();
    let compact = pane.composer.hit_rect(ToolbarHit::Compact).unwrap();
    let model = pane.composer.hit_rect(ToolbarHit::Model).unwrap();
    let own = pane.composer.hit_rect(ToolbarHit::Own(0)).unwrap();
    assert!(clear.x < mode.x && mode.x < compact.x && compact.x < model.x && model.x < own.x);
    assert!(pane.composer.hit_rect(ToolbarHit::Effort).is_none(), "hidden chip omitted");
    assert!(pane.composer.hit_rect(ToolbarHit::Handover).is_none(), "compact_handover=false shows /compact");
}

#[test]
fn native_composer_narrow_widths_fold_into_overflow_without_overlap() {
    let (mut pane, _port) = make_native_pane(native_status());
    // The widest label of the Mode button.
    pane.composer.native_prefs.mode = NativeMode::Sandbox;
    pane.composer.native_prefs.all_tools = true;
    assert_eq!(pane.composer.mode_button_text(), "Sandbox · all allowed ▾");
    pane.composer.native_prefs.own_commands = vec!["/review".into()];

    for dark in [false, true] {
        for width in [400u32, 480, 620, 760, 960, 1100] {
            draw_at(&mut pane, width, 640, dark);
            let frame = pane.composer.layout.box_frame;
            let hits = pane.composer.toolbar_hits();
            for (i, (a, ha)) in hits.iter().enumerate() {
                assert!(
                    a.x >= frame.x
                        && a.right() <= frame.right() + 0.5
                        && a.y >= frame.y
                        && a.bottom() <= frame.bottom() + 0.5,
                    "width {width} dark={dark}: {ha:?} ({a:?}) outside box_frame ({frame:?})"
                );
                for (b, hb) in hits.iter().skip(i + 1) {
                    let apart = a.right() <= b.x + 0.5
                        || b.right() <= a.x + 0.5
                        || a.bottom() <= b.y + 0.5
                        || b.bottom() <= a.y + 0.5;
                    assert!(apart, "width {width} dark={dark}: {ha:?} ({a:?}) overlaps {hb:?} ({b:?})");
                }
            }
        }
    }

    // At 400 px the remaining chips fold cleanly into the overflow menu.
    draw_at(&mut pane, 400, 640, true);
    assert!(pane.composer.layout.stacked);
    let overflow = pane.composer.hit_rect(ToolbarHit::Overflow).expect("overflow button at 400 px");
    let _ = pane.pointer_press(overflow.cx(), overflow.cy(), Button::Left, 1, Mods::default(), Instant::now());
    assert_eq!(pane.composer.picker_kind(), Some(PickerKind::Overflow));
}

#[test]
fn native_composer_effort_mode_context_details_handover_and_clear_actions() {
    let (mut pane, port) = make_native_pane(native_status());
    pane.composer.native_prefs.sandbox_available = false;
    draw_at(&mut pane, 1100, 640, true);

    // Effort picker changes variant via Command::Model.
    let effort_r = pane.composer.hit_rect(ToolbarHit::Effort).unwrap();
    let _ = pane.pointer_press(effort_r.cx(), effort_r.cy(), Button::Left, 1, Mods::default(), Instant::now());
    assert_eq!(pane.composer.picker_kind(), Some(PickerKind::Effort));
    draw_at(&mut pane, 1100, 640, true);
    let (high_rect, high_label) = pane.composer.picker_row(3);
    assert_eq!(high_label, "high");
    let _ = pane.pointer_press(high_rect.cx(), high_rect.cy(), Button::Left, 1, Mods::default(), Instant::now());
    let cmds = port.take_commands();
    assert!(
        cmds.iter().any(
            |c| matches!(c, Command::Model(m) if m.id == "claude-sonnet-5-5" && m.variant.as_deref() == Some("high"))
        ),
        "expected effort change command, got {cmds:?}"
    );

    // Mode button opens the host's permission-mode menu (same menu, wording and IDs as the tab
    // context menu) instead of a duplicate composer cascade.
    draw_at(&mut pane, 1100, 640, true);
    let mode_r = pane.composer.hit_rect(ToolbarHit::Mode).unwrap();
    let ev = pane.pointer_press(mode_r.cx(), mode_r.cy(), Button::Left, 1, Mods::default(), Instant::now());
    assert!(matches!(ev, Some(PaneEvent::OpenModeMenu(_))), "expected OpenModeMenu event, got {ev:?}");
    assert_eq!(pane.composer.picker_kind(), None);

    // Handover and Clear emit their events.
    draw_at(&mut pane, 1100, 640, true);
    let handover_r = pane.composer.hit_rect(ToolbarHit::Handover).unwrap();
    assert_eq!(click(&mut pane, handover_r), Some(PaneEvent::Handover));
    let clear_r = pane.composer.hit_rect(ToolbarHit::Clear).unwrap();
    assert_eq!(click(&mut pane, clear_r), Some(PaneEvent::Clear { from_editor: false }));

    // Details toggles side panel; Context opens it.
    let details_r = pane.composer.hit_rect(ToolbarHit::Details).unwrap();
    let was_open = pane.panel_is_open();
    let _ = click(&mut pane, details_r);
    draw_at(&mut pane, 1100, 640, true);
    assert_ne!(pane.panel_is_open(), was_open);
    if pane.panel_is_open() {
        let details_r = pane.composer.hit_rect(ToolbarHit::Details).unwrap();
        let _ = click(&mut pane, details_r);
        draw_at(&mut pane, 1100, 640, true);
        assert!(!pane.panel_is_open());
    }
    let context_r = pane.composer.hit_rect(ToolbarHit::Context).unwrap();
    let _ = click(&mut pane, context_r);
    draw_at(&mut pane, 1100, 640, true);
    assert!(pane.panel_is_open());
}

/// With no level chosen the bar shows the provider's own default for the model, where it is known,
/// and never a level nobody chose.
#[test]
fn native_effort_shows_the_providers_default_until_a_level_is_chosen() {
    let mut status = native_status();
    status.model.as_mut().unwrap().variant = None;
    let label = |status: &Status| super::super::composer::native_effort_label(status).0;
    assert_eq!(label(&status), "default ▾");
    status.models[0].default_variant = Some("low".into());
    assert_eq!(label(&status), "low ▾");
    let (mut pane, _) = make_native_pane(status.clone());
    draw_at(&mut pane, 1100, 640, true);
    let r = pane.composer.hit_rect(ToolbarHit::Effort).unwrap();
    let _ = pane.pointer_press(r.cx(), r.cy(), Button::Left, 1, Mods::default(), Instant::now());
    draw_at(&mut pane, 1100, 640, true);
    assert_eq!(pane.composer.picker_row(0).1, "Default (low)");
    status.model.as_mut().unwrap().variant = Some("max".into());
    assert_eq!(label(&status), "max ▾");
}

#[test]
fn native_slash_pins_sort_first_and_star_toggles_pin() {
    let mut status = native_status();
    status.commands = vec![
        crate::opencode_chat::types::CommandInfo { name: "zebra".into(), description: "Last".into() },
        crate::opencode_chat::types::CommandInfo { name: "alpha".into(), description: "First".into() },
    ];
    let (mut pane, _port) = make_native_pane(status);
    pane.composer.native_prefs.pins = vec!["zebra".into()];
    draw_at(&mut pane, 1100, 640, true);

    let cmds_r = pane.composer.hit_rect(ToolbarHit::Commands).unwrap();
    let _ = pane.pointer_press(cmds_r.cx(), cmds_r.cy(), Button::Left, 1, Mods::default(), Instant::now());
    assert!(pane.composer.slash_open());
    draw_at(&mut pane, 1100, 640, true);

    // Pinned "zebra" is row 0; clicking its star toggles pin for "zebra".
    let star0 = pane.composer.slash_star_rect(0).expect("star button on native slash row 0");
    let ev = click(&mut pane, star0);
    assert_eq!(ev, Some(PaneEvent::TogglePinCommand("zebra".into())));
}

#[test]
fn native_clear_asks_before_stopping_work_and_starts_fresh_session() {
    let mut st = crate::state::AppState::new(crate::source::Source::Demo, Some(true), Default::default());
    let dir = crate::testing::Scratch::created("cs-native-clear");
    let mut status = native_status();
    status.session = Some("sess-old".into());
    status.run = RunState::Running;
    status.link = LinkState::Ready { version: "native".into() };
    let (pane, _port) = make_native_pane(status);
    let native = crate::native_chat_tab::NativeTab {
        scheduled: None,
        session: "sess-old".into(),
        endpoint: "Demo".into(),
        model: "claude-sonnet-5-5".into(),
        effort: Some("medium".into()),
        mode: NativeMode::Ask,
        network: false,
    };
    st.config.native_agent.endpoints.push(claude_switch_core::config::Endpoint {
        name: "Demo".into(),
        format: claude_switch_core::config::NativeFormat::Anthropic,
        base_url: "http://127.0.0.1:1".into(),
        models: vec![claude_switch_core::config::NativeModel {
            id: "claude-sonnet-5-5".into(),
            window: claude_switch_core::config::ModelWindow { reported: Some(200_000), ..Default::default() },
            efforts: vec!["low".into(), "medium".into(), "high".into()],
            image_input: None,
            gateway_provider: None,
            default_effort: None,
        }],
        ..Default::default()
    });
    let t = crate::tabs::NewTab { label: "Native".into(), color: [0; 3], session: None, account: None };
    let id = st.tabs.open(t, crate::term::Term::empty((10, 10)));
    let tab = st.tabs.get_mut(id).unwrap();
    tab.folder = Some(dir.to_path_buf());
    tab.native = Some(native);
    tab.opencode_chat = Some(Box::new(pane));
    st.tabs.active = Some(id);

    // Asking to clear while running opens a confirmation dialog that warns about the running turn.
    st.ask_native_clear(id, false);
    let Some(crate::dialogs::Dialog::Confirm {
        title,
        text,
        then: crate::dialogs::Pending::NativeClear { tab: tid, session, from_editor, snapshot },
        ..
    }) = &st.dialog
    else {
        panic!("expected NativeClear confirm dialog");
    };
    assert_eq!(*tid, id);
    assert_eq!(session, "sess-old");
    assert!(title.contains("Stop work"), "title should warn about running work: {title}");
    assert!(text.contains("running turn"), "text should mention running turn: {text}");

    // Confirming starts a fresh session ID in the same tab, preserving endpoint/model/effort.
    let session = session.clone();
    let from_editor = *from_editor;
    let snapshot = snapshot.clone();
    st.dialog = None;
    st.confirm_native_clear(id, &session, from_editor, &snapshot);
    let after = st.tabs.get(id).unwrap().native.as_ref().unwrap();
    assert_ne!(after.session, "sess-old");
    assert_eq!(after.endpoint, "Demo");
    assert_eq!(after.model, "claude-sonnet-5-5");
    assert_eq!(after.effort.as_deref(), Some("medium"));

    // The fresh conversation keeps the tab's mode, which the bar shows and changes.
    assert_eq!(after.mode, NativeMode::Ask);
    let shown = |st: &crate::state::AppState| st.native_composer_prefs(st.tabs.get(id).unwrap()).mode;
    for mode in [NativeMode::Edits, NativeMode::Open] {
        st.set_native_mode(id, mode);
        assert_eq!((shown(&st), st.tabs.get(id).unwrap().native.as_ref().unwrap().mode), (mode, mode));
    }
    assert!(st.config.native_agent.rules.is_empty(), "a mode is no saved rule: {:?}", st.config.native_agent.rules);
    let rules = st.native_rules(&dir, st.tabs.get(id).unwrap().native.as_ref().unwrap());
    assert!(rules.open && !rules.all_tools);
    assert!(rules.allows(&dir, claude_switch_agent::command_safety::Shell::Bash, "WebFetch", &serde_json::Value::Null));
    st.set_native_mode(id, NativeMode::Ask);
    assert_eq!(shown(&st), NativeMode::Ask);
    let rules = st.native_rules(&dir, st.tabs.get(id).unwrap().native.as_ref().unwrap());
    assert!(!rules.open);
    assert!(!rules.allows(
        &dir,
        claude_switch_agent::command_safety::Shell::Bash,
        "WebFetch",
        &serde_json::Value::Null
    ));

    // Handover opens the existing Compact dialog via the unified tab handover path.
    st.ask_tab_compact(id, None);
    assert!(matches!(st.dialog, Some(crate::dialogs::Dialog::Compact(_))));
}

#[test]
fn native_mode_button_opens_mains_tab_mode_menu() {
    use crate::native_chat_tab::{NATIVE_ALL_TOOLS, NATIVE_ASK, NATIVE_AUTO, NATIVE_EDITS, NATIVE_OPEN, NATIVE_PLAN};

    let mut st = crate::state::AppState::new(crate::source::Source::Demo, Some(true), Default::default());
    let dir = crate::testing::Scratch::created("cs-native-mode-menu");
    let mut status = native_status();
    status.session = Some("sess-mode".into());
    status.link = LinkState::Ready { version: "native".into() };
    let (mut pane, _port) = make_native_pane(status);
    draw_at(&mut pane, 1100, 640, true);
    let mode_r = pane.composer.hit_rect(ToolbarHit::Mode).expect("Mode chip");
    let ev = pane.pointer_press(mode_r.cx(), mode_r.cy(), Button::Left, 1, Mods::default(), Instant::now());
    let Some(PaneEvent::OpenModeMenu([x, y, w, h])) = ev else {
        panic!("expected OpenModeMenu from Mode chip click, got {ev:?}");
    };

    let t = crate::tabs::NewTab { label: "Native".into(), color: [0; 3], session: None, account: None };
    let id = st.tabs.open(t, crate::term::Term::empty((10, 10)));
    let tab = st.tabs.get_mut(id).unwrap();
    tab.folder = Some(dir.to_path_buf());
    tab.native = Some(crate::native_chat_tab::NativeTab {
        scheduled: None,
        session: "sess-mode".into(),
        endpoint: "Demo".into(),
        model: "claude-sonnet-5-5".into(),
        effort: None,
        mode: NativeMode::Ask,
        network: false,
    });
    tab.opencode_chat = Some(Box::new(pane));
    st.tabs.active = Some(id);

    // Opening the composer's Mode menu uses main's MenuKind::Tab(id) with the exact same rows,
    // wording, notes, and row IDs as the tab context menu's permission section.
    let mode_items = st.native_mode_menu_items(id);
    let tab_items = st.native_tab_menu_items(id);
    let start = tab_items.iter().position(|i| i.id == NATIVE_ASK).expect("NATIVE_ASK in tab menu");
    let tab_slice = &tab_items[start..start + mode_items.len()];
    assert_eq!(
        mode_items.iter().map(|i| (i.id, i.label.as_str(), i.enabled, i.checked)).collect::<Vec<_>>(),
        tab_slice.iter().map(|i| (i.id, i.label.as_str(), i.enabled, i.checked)).collect::<Vec<_>>(),
        "Mode button menu must match main's tab menu wording, state, and row IDs exactly"
    );
    let ids = [NATIVE_ASK, NATIVE_PLAN, NATIVE_EDITS, NATIVE_OPEN, NATIVE_AUTO, NATIVE_ALL_TOOLS];
    let rows: Vec<u32> = mode_items.iter().map(|i| i.id).filter(|i| ids.contains(i)).collect();
    assert_eq!(
        rows,
        [NATIVE_ASK, NATIVE_PLAN, NATIVE_EDITS, NATIVE_OPEN, NATIVE_AUTO],
        "the five modes and no old switch"
    );
    #[cfg(windows)]
    {
        let auto_row = mode_items.iter().find(|i| i.id == NATIVE_AUTO).unwrap();
        assert!(!auto_row.enabled, "Windows auto mode stays locked while WINDOWS_AUTO_MODE_APPROVED is false");
    }

    st.open_native_mode_menu(id, mdshared_ui::gfx::Rect::new(x as f32, y as f32, w as f32, h as f32));
    let Some((crate::state::MenuKind::Tab(tid), menu)) = &st.menu else { panic!("no mode menu") };
    assert_eq!(*tid, id);
    assert!(!menu.items[0].separator_before, "no line above the menu's first row");

    // Each row of it sets the tab's one mode, and exactly that one is checked.
    let now = Instant::now();
    for (row, mode) in
        [(NATIVE_EDITS, NativeMode::Edits), (NATIVE_OPEN, NativeMode::Open), (NATIVE_ASK, NativeMode::Ask)]
    {
        st.tab_menu_chosen(now, id, row);
        assert_eq!(st.tabs.get(id).unwrap().native.as_ref().unwrap().mode, mode);
        let checked: Vec<u32> = st.native_mode_menu_items(id).iter().filter(|i| i.checked).map(|i| i.id).collect();
        assert_eq!(checked, [row]);
    }
}

/// There is one mode per tab: after a change from the bar or from the tab's menu, the button's word
/// is that of the one row checked in the menu.
#[test]
fn the_bar_and_the_tab_menu_show_the_same_mode_after_a_change_from_either() {
    use crate::native_chat_tab::{NATIVE_ASK, NATIVE_AUTO, NATIVE_EDITS, NATIVE_OPEN};
    use crate::opencode_chat_tab::{ChatPane, HostAction};

    let _sb = claude_switch_agent::sandbox::testing::SandboxOverride::availability(
        claude_switch_agent::sandbox::Availability::Ready,
    );
    let dir = crate::testing::Scratch::created("cs-native-one-mode");
    let mut st = crate::state::AppState::new(crate::source::Source::Demo, Some(true), Default::default());
    let t = crate::tabs::NewTab { label: "Native".into(), color: [0; 3], session: None, account: None };
    let id = st.tabs.open(t, crate::term::Term::empty((10, 10)));
    let tab = st.tabs.get_mut(id).unwrap();
    tab.folder = Some(dir.to_path_buf());
    tab.native = Some(crate::native_chat_tab::NativeTab {
        scheduled: None,
        session: "sess-one-mode".into(),
        endpoint: "Demo".into(),
        model: "claude-sonnet-5-5".into(),
        effort: None,
        mode: NativeMode::NEW_TAB,
        network: false,
    });
    st.tabs.active = Some(id);

    let (mut pane, _port) = make_native_pane(native_status());
    let mut same = |st: &crate::state::AppState, word: &str| {
        // As the window does before it draws the pane.
        ChatPane::sync_composer_prefs(&mut pane, st.native_composer_prefs(st.tabs.get(id).unwrap()));
        let bar = pane.composer.mode_button_text().trim_end_matches(" ▾").to_owned();
        let modes = [NATIVE_ASK, NATIVE_EDITS, NATIVE_OPEN, NATIVE_AUTO];
        let menu: Vec<String> = st
            .native_tab_menu_items(id)
            .iter()
            .filter(|row| row.checked && modes.contains(&row.id))
            .map(|row| row.label.split(':').next().unwrap().to_owned())
            .collect();
        assert_eq!((bar.as_str(), menu), (word, vec![word.to_owned()]));
    };
    same(&st, "Open");
    let now = Instant::now();
    for (mode, word) in [(NativeMode::Edits, "Edits"), (NativeMode::Ask, "Ask"), (NativeMode::Open, "Open")] {
        let pick = vec![HostAction::PickMode(mode)];
        st.apply_opencode_actions_with(id, now, pick, |_| false, |_| Ok(()));
        same(&st, word);
    }
    for (row, word) in [(NATIVE_EDITS, "Edits"), (NATIVE_OPEN, "Open"), (NATIVE_ASK, "Ask")] {
        st.tab_menu_chosen(now, id, row);
        same(&st, word);
    }
    // The sandbox, once its check is through.
    st.put_native_mode(id, NativeMode::Sandbox);
    same(&st, "Sandbox");
}
#[test]
fn permissions_command_sets_the_tabs_one_mode_and_the_newest_choice_wins() {
    // The sandbox counts as available here, also on Windows, where it stays locked.
    let _sb = claude_switch_agent::sandbox::testing::SandboxOverride::availability(
        claude_switch_agent::sandbox::Availability::Ready,
    );
    let mut st = crate::state::AppState::new(crate::source::Source::Demo, Some(true), Default::default());
    let dir = crate::testing::Scratch::created("cs-b1-permissions");
    let t = crate::tabs::NewTab { label: "Native".into(), color: [0; 3], session: None, account: None };
    let id = st.tabs.open(t, crate::term::Term::empty((10, 10)));
    let tab = st.tabs.get_mut(id).unwrap();
    tab.folder = Some(dir.to_path_buf());
    tab.native = Some(crate::native_chat_tab::NativeTab {
        scheduled: None,
        session: "sess-b1".into(),
        endpoint: "Demo".into(),
        model: "claude-sonnet-5-5".into(),
        effort: None,
        mode: NativeMode::Sandbox,
        network: true,
    });
    st.tabs.active = Some(id);

    let state = |st: &crate::state::AppState| {
        let native = st.tabs.get(id).unwrap().native.as_ref().unwrap();
        let rules = st.native_rules(&dir, native);
        assert!(!rules.all_tools && st.config.native_agent.rules.is_empty(), "a mode saves no rule");
        (native.mode, native.network, (rules.auto, rules.folder_edits, rules.open))
    };
    assert_eq!(state(&st), (NativeMode::Sandbox, true, (true, false, false)));
    // Another mode takes the sandbox's place, its network access included.
    st.set_native_mode(id, NativeMode::Open);
    assert_eq!(state(&st), (NativeMode::Open, false, (false, false, true)));
    st.set_native_mode(id, NativeMode::Edits);
    assert_eq!(state(&st), (NativeMode::Edits, false, (false, true, false)));

    // The sandbox comes on after its check; until then the tab stays as it was.
    let gen_before = st.native_page.auto_check_generation;
    st.set_native_mode(id, NativeMode::Sandbox);
    assert_eq!(state(&st).0, NativeMode::Edits);
    assert!(st.native_page.auto_check.is_some(), "the check runs");

    // A mode picked meanwhile wins over the check, also the one the tab has.
    st.set_native_mode(id, NativeMode::Edits);
    assert!(st.native_page.auto_check.is_none(), "the check is dropped");
    assert_ne!(st.native_page.auto_check_generation, gen_before, "one that ends late is not heard");
    assert_eq!(state(&st).0, NativeMode::Edits);
}
fn prompt_item(
    offset: u64,
    text: &str,
    synthetic: bool,
) -> (claude_switch_core::transcript::ItemId, claude_switch_core::transcript::Item) {
    (
        claude_switch_core::transcript::ItemId { offset, block: 0 },
        claude_switch_core::transcript::Item {
            timestamp: None,
            kind: claude_switch_core::transcript::ItemKind::Prompt {
                text: text.into(),
                uuid: Some(format!("m{offset}")),
                pastes: Vec::new(),
                pictures: Vec::new(),
                synthetic,
                queued: false,
            },
        },
    )
}

#[test]
fn native_composer_up_down_recalls_prompts_and_preserves_draft() {
    let mut status = native_status();
    status.session = Some("sess-recall".into());
    status.has_earlier = true;
    let (mut pane, port) = make_native_pane(status);
    port.push(crate::opencode_chat::types::Update::Items {
        reset: true,
        upsert: vec![
            prompt_item(10, "first prompt", false),
            prompt_item(20, "synthetic notice", true),
            prompt_item(30, "second prompt", false),
            prompt_item(40, "second prompt", false),
        ],
        remove: Vec::new(),
        message_ids: Default::default(),
    });
    pane.drain();
    draw_at(&mut pane, 1100, 640, true);

    // Type a draft, then browse Up/Down through earlier prompts (skipping synthetic & adjacent dupes).
    let now = Instant::now();
    pane.text("my unfinished draft", now);
    assert_eq!(pane.composer.text(), "my unfinished draft");

    pane.key(Some(&KeyName::Up), Mods::default(), None, false, now);
    assert_eq!(pane.composer.text(), "second prompt");

    pane.key(Some(&KeyName::Up), Mods::default(), None, false, now);
    assert_eq!(pane.composer.text(), "first prompt");

    // Pressing Up at the oldest loaded prompt triggers Command::Earlier.
    pane.key(Some(&KeyName::Up), Mods::default(), None, false, now);
    assert!(port.take_commands().iter().any(|c| matches!(c, Command::Earlier)));
    port.push(crate::opencode_chat::types::Update::Items {
        reset: false,
        upsert: vec![prompt_item(5, "older page prompt", false)],
        remove: Vec::new(),
        message_ids: Default::default(),
    });
    pane.drain();
    assert_eq!(pane.composer.text(), "older page prompt");

    // Pressing Down steps forward and restores the exact saved draft.
    pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
    assert_eq!(pane.composer.text(), "first prompt");
    pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
    assert_eq!(pane.composer.text(), "second prompt");
    pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
    assert_eq!(pane.composer.text(), "my unfinished draft");

    // Escape during recall also restores the saved draft.
    pane.key(Some(&KeyName::Up), Mods::default(), None, false, now);
    assert_eq!(pane.composer.text(), "second prompt");
    pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
    assert_eq!(pane.composer.text(), "my unfinished draft");
}

/// A tab whose history holds `prompts`, oldest first, drawn once.
fn pane_with_prompts(prompts: &[&str]) -> (OpenCodePane, FakePort) {
    let mut status = native_status();
    status.session = Some("sess-drafts".into());
    let (mut pane, port) = make_native_pane(status);
    port.push(Update::Items {
        reset: true,
        upsert: prompts.iter().zip(1..).map(|(text, i)| prompt_item(10 * i, text, false)).collect(),
        remove: Vec::new(),
        message_ids: Default::default(),
    });
    pane.drain();
    draw_at(&mut pane, 700, 640, true);
    (pane, port)
}

fn press(pane: &mut OpenCodePane, name: KeyName, mods: Mods) {
    pane.key(Some(&name), mods, None, false, Instant::now());
    draw_at(pane, 700, 640, true);
}

fn ctrl() -> Mods {
    Mods { ctrl: true, ..Mods::default() }
}

/// Up in the empty box recalls the last prompt also while a permission card waits. It never enters
/// the card, where the next Up and Enter could allow every shell command. Tab still does.
#[test]
fn up_in_an_empty_box_recalls_a_prompt_and_leaves_a_waiting_card_alone() {
    use crate::opencode_chat::types::{Ask, AskKey, PermissionAsk};
    let (mut pane, port) = pane_with_prompts(&["old prompt"]);
    let mut status = native_status();
    status.session = Some("sess-drafts".into());
    status.asks = vec![Ask::Permission(PermissionAsk {
        preview: Default::default(),
        native_scope: None,
        for_session: false,
        covers: Default::default(),
        key: AskKey { session: "sess-drafts".into(), id: "waiting".into(), revision: 1 },
        subagent: None,
        action: "shell".into(),
        resources: vec!["cargo test".into()],
        save: vec!["cargo test".into()],
        message: None,
        incomplete: false,
    })];
    port.push_status(status);
    pane.drain();
    draw_at(&mut pane, 700, 640, true);
    // The card takes keys only a moment after it showed up.
    let armed = Instant::now() + std::time::Duration::from_secs(1);
    port.take_commands();

    pane.key(Some(&KeyName::Up), Mods::default(), None, false, armed);
    assert!(!pane.asks.has_focus());
    assert_eq!(pane.composer.text(), "old prompt");
    pane.key(Some(&KeyName::Up), Mods::default(), None, false, armed);
    pane.key(Some(&KeyName::Escape), Mods::default(), None, false, armed);
    assert!(!pane.asks.has_focus());
    assert_eq!(pane.composer.text(), "");
    let answered = |port: &FakePort| port.take_commands().iter().any(|c| matches!(c, Command::Permission { .. }));
    assert!(!answered(&port), "no key answered the card");

    pane.key(Some(&KeyName::Tab), Mods::default(), None, false, armed);
    assert!(pane.asks.has_focus());
}

/// Up and Down move between the lines a long paragraph wraps to. Only the first and the last of
/// them lead to another prompt.
#[test]
fn up_and_down_in_a_wrapped_paragraph_move_the_caret_and_keep_the_draft() {
    let long = "words that wrap over a few lines ".repeat(8);
    let (mut pane, _) = pane_with_prompts(&["older", &long]);
    let draft = "my own long paragraph without a break ".repeat(8);
    pane.text(&draft, Instant::now());
    draw_at(&mut pane, 700, 640, true);
    let mut steps = 0;
    loop {
        press(&mut pane, KeyName::Up, Mods::default());
        if pane.composer.text() != draft {
            break;
        }
        steps += 1;
        assert!(steps < 20, "Up on the first line shows the last prompt");
    }
    assert!(steps >= 2, "{steps} steps through a paragraph of several lines");
    assert_eq!(pane.composer.text(), long);
    // The caret is at the start of the recalled prompt, which wraps too.
    press(&mut pane, KeyName::Down, Mods::default());
    assert_eq!(pane.composer.text(), long, "Down goes to the prompt's own next line");
    press(&mut pane, KeyName::End, ctrl());
    press(&mut pane, KeyName::Down, Mods::default());
    assert_eq!(pane.composer.text(), draft);
}

/// Editing or sending a recalled prompt takes the draft's place. Ctrl+Z brings the draft back with
/// everything that was in it.
#[test]
fn ctrl_z_brings_back_the_draft_after_a_recalled_prompt_was_edited_or_sent() {
    use crate::opencode_chat_tab::ChatPane;
    let file = std::env::temp_dir().join(format!("cs-set-aside-{}.txt", std::process::id()));
    std::fs::write(&file, "notes").unwrap();
    let (mut pane, port) = pane_with_prompts(&["old prompt"]);
    pane.text("keep me ", Instant::now());
    let _ = pane.paste("a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl", None, Instant::now());
    let picture = claude_switch_core::transcript::Picture::inline("image/png", vec![1, 2, 3]);
    pane.composer
        .put_back(&crate::opencode_chat::types::PromptText { pictures: vec![picture].into(), ..Default::default() });
    pane.composer.attach_files(std::slice::from_ref(&file));
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while ChatPane::unsaved_pictures(&pane) {
        pane.composer.collect_pictures();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    let draft = pane.composer.prompt();
    assert!(draft.full.contains("keep me") && draft.full.contains("cs-set-aside"));
    assert_eq!((draft.pastes.len(), draft.pictures.len()), (1, 1));

    // Edited: Ctrl+Z takes the edit back first, then the recalled prompt.
    press(&mut pane, KeyName::Up, Mods::default());
    pane.text("!", Instant::now());
    assert_eq!(pane.composer.text(), "!old prompt");
    press(&mut pane, KeyName::Char('z'), ctrl());
    assert_eq!(pane.composer.text(), "old prompt");
    press(&mut pane, KeyName::Char('z'), ctrl());
    assert_eq!(pane.composer.prompt(), draft);
    press(&mut pane, KeyName::Char('y'), ctrl());
    assert_eq!(pane.composer.text(), "old prompt");
    press(&mut pane, KeyName::Char('z'), ctrl());
    assert_eq!(pane.composer.prompt(), draft);

    // The same from the box's own menu, whose first row is Undo.
    press(&mut pane, KeyName::Char('y'), ctrl());
    assert_eq!(pane.composer.text(), "old prompt");
    press(&mut pane, KeyName::F(10), Mods { shift: true, ..Mods::default() });
    press(&mut pane, KeyName::Down, Mods::default());
    press(&mut pane, KeyName::Enter, Mods::default());
    assert_eq!(pane.composer.prompt(), draft);

    // Sent.
    press(&mut pane, KeyName::Home, ctrl());
    press(&mut pane, KeyName::Up, Mods::default());
    assert_eq!(pane.composer.text(), "old prompt");
    press(&mut pane, KeyName::Enter, Mods::default());
    assert_eq!(pane.composer.text(), "");
    drop(port);
    press(&mut pane, KeyName::Char('z'), ctrl());
    assert_eq!(pane.composer.prompt(), draft);
    let _ = std::fs::remove_file(&file);
}

/// A queued message that is taken back, or refused, belongs with the user's draft, not with the old
/// prompt that is shown in its place.
#[test]
fn a_message_that_comes_back_during_recall_joins_the_draft() {
    let returned = || Update::PutBack { id: "m1".into(), text: "came back".into() };
    for hidden in [false, true] {
        let (mut pane, port) = pane_with_prompts(&["old prompt"]);
        pane.text("my draft", Instant::now());
        press(&mut pane, KeyName::Up, Mods::default());
        assert_eq!(pane.composer.text(), "old prompt");
        if hidden {
            pane.composer.hide();
        }
        port.push(returned());
        pane.drain();
        let saved = crate::opencode_chat_tab::ChatPane::draft(&pane).unwrap();
        assert_eq!(saved.prompt.full, "my draft\n\ncame back", "hidden={hidden}");
        draw_at(&mut pane, 700, 640, true);
        assert_eq!(pane.composer.text(), "my draft\n\ncame back", "hidden={hidden}");
    }
}

/// A pasted card is one glyph in the editor. A goal gets its text, and one that is too long stays
/// in the box.
#[test]
fn goal_command_takes_the_text_of_pasted_cards() {
    let (mut pane, _) = pane_with_prompts(&[]);
    let lines = (0..12).map(|i| format!("step {i}")).collect::<Vec<_>>();
    let _ = pane.paste(&lines.join("\n"), None, Instant::now());
    press(&mut pane, KeyName::Home, ctrl());
    pane.text("/goal finish ", Instant::now());
    let event = pane.key(Some(&KeyName::Enter), Mods::default(), None, false, Instant::now());
    let Some(PaneEvent::OpenGoal { text: Some(text), from_editor: true }) = event else { panic!("{event:?}") };
    assert_eq!(text, format!("finish {}", lines.join("\n")));

    pane.composer.clear_draft();
    let long = (0..90).map(|i| format!("step {i}")).collect::<Vec<_>>().join("\n");
    let _ = pane.paste(&long, None, Instant::now());
    press(&mut pane, KeyName::Home, ctrl());
    pane.text("/goal ", Instant::now());
    let event = pane.key(Some(&KeyName::Enter), Mods::default(), None, false, Instant::now());
    assert!(!matches!(event, Some(PaneEvent::OpenGoal { .. })), "{event:?}");
    assert!(pane.composer.limit_notice().unwrap().contains("at most 400 characters"));
    assert_eq!(pane.composer.text(), format!("/goal {long}"));
}

/// The box moves along when the tab goes to another folder, and `@` must list the new one.
#[test]
fn at_lists_the_new_folder_after_the_tab_moved() {
    use crate::opencode_chat_tab::ChatPane;
    let root = std::env::temp_dir().join(format!("cs-at-moved-{}", std::process::id()));
    let pane_in = |name: &str| {
        let folder = root.join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(format!("{name}-file.txt")), "x").unwrap();
        let port = FakePort::new();
        port.push_status(native_status());
        let mut pane = OpenCodePane::new(Box::new(port), folder, String::new());
        pane.set_native();
        pane.enable_files(Vec::new());
        pane.drain();
        pane
    };
    let (mut old, mut new) = (pane_in("before"), pane_in("after"));
    let state = ChatPane::take_ui_state(&mut old).unwrap();
    ChatPane::restore_ui_state(&mut new, state, true);
    draw_at(&mut new, 700, 640, true);
    new.text("@file", Instant::now());
    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    while new.composer.files_loading() {
        new.composer.collect_files();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    press(&mut new, KeyName::Enter, Mods::default());
    assert_eq!(new.composer.text(), "@after-file.txt ");
    let _ = std::fs::remove_dir_all(&root);
}

/// An all-tools rule from before the modes holds in every mode: "Ask" alone would be untrue.
#[test]
fn the_mode_button_says_when_a_rule_allows_everything() {
    use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel};
    let mut st = crate::state::AppState::new(crate::source::Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![Endpoint {
        name: "Test".into(),
        format: NativeFormat::Anthropic,
        base_url: "http://127.0.0.1:1".into(),
        models: vec![NativeModel {
            id: "sonnet".into(),
            window: claude_switch_core::config::ModelWindow { reported: Some(200_000), ..Default::default() },
            efforts: Vec::new(),
            image_input: None,
            gateway_provider: None,
            default_effort: None,
        }],
        ..Default::default()
    }];
    let id = st.open_native_agent_tab(&PathBuf::from("C:\\work\\demo"), None, None).unwrap();
    let (mut pane, _) = make_native_pane(native_status());
    let mut label = |st: &crate::state::AppState| {
        pane.composer.native_prefs = st.native_composer_prefs(st.tabs.get(id).unwrap());
        pane.composer.mode_button_text()
    };
    st.set_native_mode(id, NativeMode::Ask);
    assert_eq!(label(&st), "Ask ▾");
    st.toggle_native_all_tools(id);
    assert_eq!(label(&st), "Ask · all allowed ▾");
    // The web tools and MCP tools of such a rule do not ask in Sandbox mode either.
    st.put_native_mode(id, NativeMode::Sandbox);
    assert_eq!(label(&st), "Sandbox · all allowed ▾");
    st.set_native_mode(id, NativeMode::Open);
    assert_eq!(label(&st), "Open ▾");
}

/// The next file that is taken must not clear the word about those that were not.
#[test]
fn files_left_out_of_a_batch_are_said_after_the_batch() {
    let file = std::env::temp_dir().join(format!("cs-batch-{}.txt", std::process::id()));
    std::fs::write(&file, "x").unwrap();
    let (mut pane, _) = pane_with_prompts(&[]);
    pane.composer.attach_files(&["bad\"one".into(), "bad\"two".into(), file.clone()]);
    let notice = pane.composer.limit_notice().expect("files were left out");
    assert!(notice.starts_with("2 files were left out."), "{notice}");
    let _ = std::fs::remove_file(&file);
}

#[test]
fn native_composer_ctrl_r_searches_prompts_and_fills_without_sending() {
    let mut status = native_status();
    status.session = Some("sess-ctrl-r".into());
    let (mut pane, port) = make_native_pane(status);
    port.push(crate::opencode_chat::types::Update::Items {
        reset: true,
        upsert: vec![
            prompt_item(10, "fix the push bug", false),
            prompt_item(20, "run the tests", false),
            prompt_item(30, "push tags to remote", false),
        ],
        remove: Vec::new(),
        message_ids: Default::default(),
    });
    pane.drain();
    draw_at(&mut pane, 1100, 640, true);

    let now = Instant::now();
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    pane.key(Some(&KeyName::Char('r')), ctrl, None, false, now);
    assert!(pane.composer.history_open());
    draw_at(&mut pane, 1100, 640, true);
    assert!(pane.composer.history_bounds().h > 0.0);

    // Filter by "push", press Ctrl+R again to move to the older match, Enter fills without sending.
    pane.key(Some(&KeyName::Char('p')), Mods::default(), Some("p"), false, now);
    pane.key(Some(&KeyName::Char('u')), Mods::default(), Some("u"), false, now);
    pane.key(Some(&KeyName::Char('s')), Mods::default(), Some("s"), false, now);
    pane.key(Some(&KeyName::Char('h')), Mods::default(), Some("h"), false, now);
    assert_eq!(pane.composer.history_query(), "push");
    pane.key(Some(&KeyName::Char('r')), ctrl, None, false, now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(!pane.composer.history_open());
    assert_eq!(pane.composer.text(), "fix the push bug");
    assert!(port.take_commands().is_empty(), "Enter in Ctrl+R fills the draft without sending");
}

#[test]
fn native_slash_commands_with_args_choices_validation_and_attachments() {
    let mut status = native_status();
    status.models.push(ModelInfo {
        provider: "gw".into(),
        id: "claude-opus-5-5".into(),
        name: "claude-opus-5-5".into(),
        variants: vec!["low".into(), "medium".into(), "high".into(), "max".into()],
        hidden_alias: false,
        note: None,
        default_variant: None,
        images: Some(true),
    });
    status.commands = vec![
        crate::opencode_chat::types::CommandInfo { name: "review".into(), description: "Review code".into() },
        crate::opencode_chat::types::CommandInfo { name: "my-skill".into(), description: "Run skill".into() },
    ];
    let (mut pane, port) = make_native_pane(status);
    draw_at(&mut pane, 1100, 640, true);
    let now = Instant::now();

    let send_line = |pane: &mut OpenCodePane, line: &str| {
        pane.composer.clear_draft();
        pane.text(line, now);
        pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now)
    };

    // 1. /compact is allowed and dispatches Command::Compact.
    let _ = send_line(&mut pane, "/compact");
    assert!(port.take_commands().iter().any(|c| matches!(c, Command::Compact { .. })), "/compact must dispatch");

    // 2. /clear and /new trigger Clear confirmation.
    assert_eq!(send_line(&mut pane, "/clear"), Some(PaneEvent::Clear { from_editor: true }));
    assert_eq!(send_line(&mut pane, "/new"), Some(PaneEvent::Clear { from_editor: true }));

    // 3. /context opens panel; /tasks opens Tasks tab.
    pane.set_panel_open(false);
    draw_at(&mut pane, 1100, 640, true);
    assert!(!pane.panel_is_open());
    let _ = send_line(&mut pane, "/context");
    draw_at(&mut pane, 1100, 640, true);
    assert!(pane.panel_is_open());
    pane.set_panel_open(false);
    draw_at(&mut pane, 1100, 640, true);
    let _ = send_line(&mut pane, "/tasks");
    draw_at(&mut pane, 1100, 640, true);
    assert!(pane.panel_is_open());

    // 4. /permissions with and without args.
    let ev = send_line(&mut pane, "/permissions");
    assert!(matches!(ev, Some(PaneEvent::OpenModeMenu(_))), "expected OpenModeMenu from /permissions, got {ev:?}");
    assert_eq!(pane.composer.picker_kind(), None);
    assert_eq!(send_line(&mut pane, "/permissions edits"), Some(PaneEvent::PickMode(NativeMode::Edits)));
    for (arg, mode) in [
        ("ask", NativeMode::Ask),
        ("open", NativeMode::Open),
        ("sandbox", NativeMode::Sandbox),
        // What the command took before the tab had one mode.
        ("all", NativeMode::Open),
        ("auto", NativeMode::Sandbox),
    ] {
        assert_eq!(send_line(&mut pane, &format!("/permissions {arg}")), Some(PaneEvent::PickMode(mode)), "{arg}");
    }
    let _ = send_line(&mut pane, "/permissions invalid");
    assert!(pane.composer.limit_notice().unwrap().contains("Unknown permission mode"));
    assert!(port.take_commands().is_empty());

    // 5. /goal with and without args.
    assert_eq!(send_line(&mut pane, "/goal"), Some(PaneEvent::OpenGoal { text: None, from_editor: true }));
    assert_eq!(
        send_line(&mut pane, "/goal finish tests"),
        Some(PaneEvent::OpenGoal { text: Some("finish tests".into()), from_editor: true })
    );

    // 6. /effort with and without args.
    let _ = send_line(&mut pane, "/effort");
    assert_eq!(pane.composer.picker_kind(), Some(PickerKind::Effort));
    let _ = pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
    let _ = send_line(&mut pane, "/effort max");
    assert!(port.take_commands().iter().any(|c| matches!(c, Command::Model(m) if m.variant.as_deref() == Some("max"))));
    let _ = send_line(&mut pane, "/effort bogus");
    assert!(pane.composer.limit_notice().unwrap().contains("Unsupported effort"));
    assert!(port.take_commands().is_empty());

    // 7. /model with and without args.
    let _ = send_line(&mut pane, "/model");
    assert_eq!(pane.composer.picker_kind(), Some(PickerKind::Model));
    let _ = pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
    let _ = send_line(&mut pane, "/model opus");
    assert!(port.take_commands().iter().any(|c| matches!(c, Command::Model(m) if m.id == "claude-opus-5-5")));
    let _ = send_line(&mut pane, "/model nonexistent");
    assert!(pane.composer.limit_notice().unwrap().contains("No model matches"));
    assert!(port.take_commands().is_empty());

    // 8. Argument choice button in slash menu directly dispatches /effort choice.
    pane.composer.clear_draft();
    pane.text("/eff", now);
    draw_at(&mut pane, 1100, 640, true);
    let arg_btn = pane.composer.slash_arg_rect(0, 0).expect("effort choice button in slash menu");
    let _ = click(&mut pane, arg_btn);
    assert!(port.take_commands().iter().any(|c| matches!(c, Command::Model(m) if m.variant.as_deref() == Some("low"))));

    // 9. Mistyped / unsupported commands are NEVER sent to the model as text.
    let _ = send_line(&mut pane, "/compct");
    assert!(port.take_commands().is_empty(), "mistyped command must not be sent");
    assert!(pane.composer.limit_notice().unwrap().contains("/compact"), "should suggest /compact");
    assert_eq!(pane.composer.text(), "/compct", "draft kept for correction");

    let _ = send_line(&mut pane, "/totallyunknown");
    assert!(port.take_commands().is_empty(), "unsupported command must not be sent");
    assert!(pane.composer.limit_notice().unwrap().contains("Unknown command"));

    // 10. Custom commands and skills still dispatch, and local commands work with pictures attached.
    let _ = send_line(&mut pane, "/review HEAD~1");
    assert!(
        port.take_commands()
            .iter()
            .any(|c| matches!(c, Command::NativeSlash { name, text, .. } if name == "review" && text == "HEAD~1"))
    );

    let _ = send_line(&mut pane, "/my-skill run");
    assert!(
        port.take_commands()
            .iter()
            .any(|c| matches!(c, Command::NativeSlash { name, text, .. } if name == "my-skill" && text == "run"))
    );

    // Finding 48: local command with a picture attached works and preserves the picture;
    // custom command/skill with a picture attached dispatches Command::NativeSlash with the picture.
    pane.composer.clear_draft();
    let pic = claude_switch_core::transcript::Picture::inline(
        "image/png",
        crate::view::chat::clipboard::Picture::sample_png(64).to_png().unwrap(),
    );
    pane.composer
        .put_back(&crate::opencode_chat::types::PromptText { pictures: vec![pic].into(), ..Default::default() });
    pane.text("/effort high", now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(
        port.take_commands().iter().any(|c| matches!(c, Command::Model(m) if m.variant.as_deref() == Some("high")))
    );
    assert_eq!(pane.composer.prompt().pictures.len(), 1, "local slash command keeps attached picture");

    pane.text("/my-skill inspect", now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(
        port.take_commands().iter().any(|c| matches!(c, Command::NativeSlash { name, prompt, .. } if name == "my-skill" && prompt.pictures.len() == 1)),
        "custom command/skill carries attached picture"
    );
}

#[test]
fn native_attach_distinguishes_pictures_from_files_folders_and_spaces() {
    let scratch = crate::testing::Scratch::created("cs-native-attach");
    let zip = scratch.join("archive.zip");
    let spaced = scratch.join("my notes file.txt");
    let folder = scratch.join("sub folder");
    let png = scratch.join("photo.png");
    std::fs::write(&zip, b"PK\x03\x04dummy zip bytes").unwrap();
    std::fs::write(&spaced, b"hello notes").unwrap();
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(&png, crate::view::chat::clipboard::Picture::sample_png(64).to_png().unwrap()).unwrap();

    let (mut pane, port) = make_native_pane(native_status());
    draw_at(&mut pane, 1100, 640, true);

    // Attach several items at once: a picture, a .zip, a spaced filename, and a folder.
    crate::opencode_chat_tab::ChatPane::attach_pictures(
        &mut pane,
        &[png.clone(), zip.clone(), spaced.clone(), folder.clone()],
    );
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while pane.composer.picture_issue().is_some() {
        pane.drain();
        assert!(Instant::now() < deadline, "picture should finish loading: {:?}", pane.composer.limit_notice());
        std::thread::yield_now();
    }
    assert!(pane.composer.limit_notice().is_none(), "no error notice for non-image files or folders");

    draw_at(&mut pane, 1100, 640, true);
    // Picture stayed a picture; the 3 non-picture items became removable file path chips across 2 pages.
    assert_eq!(pane.composer.prompt().pictures.len(), 1);
    assert!(pane.composer.hit_rect(ToolbarHit::RemoveFile(2)).is_some());
    let more = pane.composer.hit_rect(ToolbarHit::MorePastes).expect("page switcher for 4 chips");
    let _ = click(&mut pane, more);
    draw_at(&mut pane, 1100, 640, true);
    assert!(pane.composer.hit_rect(ToolbarHit::RemovePicture(0)).is_some());
    assert!(pane.composer.hit_rect(ToolbarHit::RemoveFile(0)).is_some());
    assert!(pane.composer.hit_rect(ToolbarHit::RemoveFile(1)).is_some());

    // Sending combines quoted paths (for names with spaces / folders) with draft text and picture.
    let now = Instant::now();
    pane.text("please check these", now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    let cmds = port.take_commands();
    let Some(Command::Send { text, .. }) = cmds.iter().find(|c| matches!(c, Command::Send { .. })) else {
        panic!("expected Command::Send, got {cmds:?}");
    };
    assert_eq!(text.pictures.len(), 1);
    assert!(text.full.contains(&zip.display().to_string()), "zip path included: {}", text.full);
    assert!(text.full.contains(&format!("\"{}\"", spaced.display())), "spaced path quoted: {}", text.full);
    assert!(text.full.contains(&format!("\"{}\"", folder.display())), "spaced folder quoted: {}", text.full);
    assert!(text.full.ends_with("please check these"), "draft text preserved: {}", text.full);

    // Removing a file chip drops only that path. The files stand in the order their checks ended.
    crate::opencode_chat_tab::ChatPane::attach_pictures(&mut pane, &[zip.clone(), spaced.clone()]);
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while pane.composer.unsaved_pictures() {
        pane.composer.collect_pictures();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    draw_at(&mut pane, 1100, 640, true);
    let rm0 = pane.composer.hit_rect(ToolbarHit::RemoveFile(0)).unwrap();
    let _ = click(&mut pane, rm0);
    let left = pane.composer.prompt().full;
    assert!(left.contains("archive.zip") != left.contains("my notes file.txt"), "one of the two stays: {left}");
}

#[test]
fn native_composer_shift_enter_continues_lists_keeps_indent_ends_empty_and_skips_fences() {
    let (mut pane, _port) = make_native_pane(native_status());
    draw_at(&mut pane, 1100, 640, true);
    let now = Instant::now();
    let shift = Mods { shift: true, ..Mods::default() };

    // Hyphen list with indent, continue, then end on empty item.
    pane.text("  - first", now);
    pane.key(Some(&KeyName::Enter), shift, None, false, now);
    assert_eq!(pane.composer.text(), "  - first\n  - ");
    pane.key(Some(&KeyName::Enter), shift, None, false, now);
    assert_eq!(pane.composer.text(), "  - first\n  ");

    // Star list.
    pane.composer.clear_draft();
    pane.text("* alpha", now);
    pane.key(Some(&KeyName::Enter), shift, None, false, now);
    assert_eq!(pane.composer.text(), "* alpha\n* ");

    // Numbered list increments and keeps indent.
    pane.composer.clear_draft();
    pane.text("\t9. nine", now);
    pane.key(Some(&KeyName::Enter), shift, None, false, now);
    assert_eq!(pane.composer.text(), "\t9. nine\n\t10. ");

    // Inside a fenced code block, Shift+Enter inserts a plain newline without continuing the list.
    pane.composer.clear_draft();
    pane.text("```md\n- inside fence", now);
    pane.key(Some(&KeyName::Enter), shift, None, false, now);
    assert_eq!(pane.composer.text(), "```md\n- inside fence\n");

    // After closing the fence, list continuation works again.
    pane.text("```\n- outside", now);
    pane.key(Some(&KeyName::Enter), shift, None, false, now);
    assert_eq!(pane.composer.text(), "```md\n- inside fence\n```\n- outside\n- ");
}

#[test]
fn native_composer_send_stays_in_place_and_stop_has_its_own_slot() {
    let mut status = native_status();
    status.run = RunState::Idle;
    let (mut pane, port) = make_native_pane(status.clone());
    let now = Instant::now();

    // Idle with draft: Send is armed at its fixed slot; Stop is absent.
    pane.text("hello", now);
    draw_at(&mut pane, 1100, 640, true);
    let send_rect = pane.composer.hit_rect(ToolbarHit::Send).expect("armed Send when idle with text");
    assert!(pane.composer.hit_rect(ToolbarHit::Stop).is_none());

    // Running with EMPTY draft: Stop stands in its own smaller slot left of Send (never over Send).
    pane.composer.clear_draft();
    status.run = RunState::Running;
    port.push_status(status.clone());
    pane.drain();
    draw_at(&mut pane, 1100, 640, true);
    let stop_empty = pane.composer.hit_rect(ToolbarHit::Stop).expect("Stop while running with empty draft");
    assert!(
        stop_empty.right() <= send_rect.x && stop_empty.w < send_rect.w,
        "Stop ({stop_empty:?}) sits left of Send ({send_rect:?})"
    );
    assert!(pane.composer.hit_rect(ToolbarHit::Send).is_none(), "Send is unarmed when draft is empty");

    // Running with a draft: Send is at the exact same rect and Stop stays at the exact same slot.
    pane.text("follow up", now);
    draw_at(&mut pane, 1100, 640, true);
    assert_eq!(pane.composer.hit_rect(ToolbarHit::Send), Some(send_rect));
    assert_eq!(pane.composer.hit_rect(ToolbarHit::Stop), Some(stop_empty));

    // Stopping: Stop is dimmed/unclickable, Send stays in place.
    status.run = RunState::Stopping;
    port.push_status(status);
    pane.drain();
    draw_at(&mut pane, 1100, 640, true);
    assert_eq!(pane.composer.hit_rect(ToolbarHit::Send), Some(send_rect));
    assert!(pane.composer.hit_rect(ToolbarHit::Stop).is_none());
}

#[test]
fn native_composer_ctrl_shift_c_copies_transcript_selection() {
    let mut status = native_status();
    status.session = Some("sess-copy".into());
    let (mut pane, port) = make_native_pane(status);
    let now = Instant::now();
    port.push(Update::Items {
        message_ids: Arc::new(BTreeMap::from([(1, "m1".into()), (2, "m2".into())])),
        reset: true,
        upsert: vec![
            (
                ItemId { offset: 1, block: 0 },
                Item {
                    timestamp: None,
                    kind: ItemKind::Prompt {
                        text: "hello transcript".into(),
                        uuid: Some("m1".into()),
                        pastes: Vec::new(),
                        pictures: Vec::new(),
                        synthetic: false,
                        queued: false,
                    },
                },
            ),
            (
                ItemId { offset: 2, block: 0 },
                Item {
                    timestamp: None,
                    kind: ItemKind::Assistant { markdown: "copied answer text".into(), thought: false },
                },
            ),
        ],
        remove: Vec::new(),
    });
    pane.drain();
    draw_at(&mut pane, 1100, 640, true);
    assert!(pane.ui.select_everything(), "select transcript text");

    // Ctrl+Shift+C with no composer selection copies the transcript selection.
    let ctrl_shift = Mods { ctrl: true, shift: true, ..Mods::default() };
    let ev = pane.key(Some(&KeyName::Char('C')), ctrl_shift, None, false, now);
    match ev {
        Some(PaneEvent::Copy(text)) => {
            assert!(text.contains("copied answer text"), "expected transcript selection, got {text:?}");
        }
        other => panic!("expected PaneEvent::Copy from Ctrl+Shift+C, got {other:?}"),
    }

    // With text selected in the composer, Ctrl+Shift+C copies the composer selection first.
    pane.text("draft copy", now);
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    pane.key(Some(&KeyName::Char('a')), ctrl, None, false, now);
    assert!(pane.composer.has_selection());
    let ev = pane.key(Some(&KeyName::Char('C')), ctrl_shift, None, false, now);
    assert_eq!(ev, Some(PaneEvent::Copy("draft copy".into())));
}

#[test]
fn native_welcome_shows_starter_actions_and_fills_without_sending() {
    let mut status = native_status();
    status.session = None;
    let (mut pane, port) = make_native_pane(status.clone());

    // Default starters appear under the composer on an empty native welcome page.
    draw_at(&mut pane, 1100, 640, true);
    let labels: Vec<&str> = pane.welcome_starts.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(labels, vec!["/sessions", "/compact", "/context", "Paste a picture"]);
    assert_eq!(pane.welcome_hits.len(), 4);

    // Pinned commands come first in their pin order.
    let prefs = NativeComposerPrefs { pins: vec!["goal".into(), "effort".into()], ..Default::default() };
    pane.composer.native_prefs = prefs;
    draw_at(&mut pane, 1100, 640, true);
    let labels: Vec<&str> = pane.welcome_starts.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(labels, vec!["/goal", "/effort", "Paste a picture"]);

    // Clicking a command starter fills `/cmd ` in the editor and sends nothing.
    let goal_rect = pane.welcome_hits[0].0;
    click(&mut pane, goal_rect);
    assert_eq!(pane.composer.text(), "/goal ");
    assert!(port.take_commands().is_empty(), "starter action must never send");

    // Non-native (OpenCode) welcome keeps no starter pills.
    let oc_port = FakePort::new();
    let mut oc_status = ready_status();
    oc_status.session = None;
    oc_port.push_status(oc_status);
    let mut oc = OpenCodePane::new(Box::new(oc_port), PathBuf::from("C:\\work\\demo"), String::new());
    oc.drain();
    draw_at(&mut oc, 1100, 640, true);
    assert!(oc.welcome_hits.is_empty(), "OpenCode welcome stays unchanged");
}

#[test]
fn native_goal_commands_in_composer_context_menu_and_command_palette() {
    use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel};

    // 1. Composer context menu has Set goal… (and Edit goal… when a goal exists).
    let mut status = native_status();
    let (mut pane, port) = make_native_pane(status.clone());
    let now = Instant::now();
    draw_at(&mut pane, 1100, 640, true);

    pane.menu_key(now);
    assert!(pane.composer.popup_open());
    // Up wraps to the last item ("Set goal…") and Enter chooses it.
    pane.key(Some(&KeyName::Up), Mods::default(), None, false, now);
    let ev = pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert_eq!(ev, Some(PaneEvent::OpenGoal { text: None, from_editor: false }));

    // With an active native goal, the context menu item still dispatches OpenGoal(None).
    status.native_goal = Some(crate::native_chat::goal::Line {
        title: "Goal · Running".into(),
        detail: "Ship composer".into(),
        active: true,
        checking: false,
        exhausted: false,
    });
    port.push_status(status);
    pane.drain();
    draw_at(&mut pane, 1100, 640, true);
    pane.menu_key(now);
    pane.key(Some(&KeyName::Up), Mods::default(), None, false, now);
    let ev = pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert_eq!(ev, Some(PaneEvent::OpenGoal { text: None, from_editor: false }));

    // 2. Command palette includes Set goal… / Edit goal… on native tabs and opens the goal dialog.
    let mut st = crate::state::AppState::new(crate::source::Source::Demo, None, Default::default());
    st.config.native_agent.endpoints = vec![Endpoint {
        name: "Test".into(),
        format: NativeFormat::Anthropic,
        base_url: "http://127.0.0.1:1".into(),
        models: vec![NativeModel {
            id: "claude-sonnet-5-5".into(),
            window: claude_switch_core::config::ModelWindow { reported: Some(200_000), ..Default::default() },
            efforts: vec!["low".into(), "medium".into(), "high".into()],
            image_input: None,
            gateway_provider: None,
            default_effort: None,
        }],
        ..Default::default()
    }];
    let id = st.open_native_agent_tab(&PathBuf::from("C:\\work\\demo"), None, None).unwrap();
    st.show_tab(id);
    st.open_palette();
    let palette = st.palette.take().unwrap();
    assert_eq!(palette.label_of(crate::actions::SET_GOAL), Some("Set goal…"));
    st.command(now, crate::actions::SET_GOAL, None);
    assert!(matches!(
        st.dialog,
        Some(crate::dialogs::Dialog::Name { then: crate::dialogs::NameFor::Goal(gid), .. }) if gid == id
    ));
}

#[test]
fn native_pasted_text_cards_survive_sending_and_reopen() {
    use std::sync::mpsc;
    use std::time::Duration;

    use crate::native_chat::{Meter, NativePort};
    use crate::opencode_chat::types::Port;
    use claude_switch_agent::fake::{self, FakeModel, Tokens};
    use claude_switch_agent::{Config, Format, Secret, Session};

    let server = FakeModel::start(vec![fake::anthropic_turn(&["Got your pasted log."], &[], Tokens::default())]);
    let scratch = crate::testing::Scratch::created("cs-native-paste-persist");
    let history_file = scratch.join("session.jsonl");
    let make_config = || {
        let mut config = Config::new(Format::Anthropic, format!("{}/v1", server.url), Secret::new("k"), "sonnet");
        config.cwd = scratch.to_path_buf();
        config.claude_home = None;
        config.system_prompt = "Test.".into();
        config
    };

    let pasted_block = "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\n";
    let prefix = "Check this log:\n";
    let suffix = "\nWhat failed?";
    let full = format!("{prefix}{pasted_block}{suffix}");
    let expected_range = prefix.len()..(prefix.len() + pasted_block.len());

    // 1. Exercise full composer -> paste card -> stage -> rollback/retry -> send -> NativePort -> JSONL.
    {
        use crate::opencode_chat_tab::ChatPane;

        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let wake: crate::opencode_chat_tab::Wake = Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        let session = Session::open_file("native-paste-1", make_config(), &history_file, wake.clone()).unwrap();
        session.history_file().unwrap().set_title("Paste persist").unwrap();
        let model_ref = ModelRef { provider: "Claude".into(), id: "sonnet".into(), variant: None };
        let ep = claude_switch_core::config::Endpoint {
            name: "Claude".into(),
            format: claude_switch_core::config::NativeFormat::Anthropic,
            base_url: format!("{}/v1", server.url),
            models: vec![claude_switch_core::config::NativeModel {
                id: "sonnet".into(),
                window: claude_switch_core::config::ModelWindow { reported: Some(200_000), ..Default::default() },
                efforts: Vec::new(),
                image_input: None,
                gateway_provider: None,
                default_effort: None,
            }],
            ..Default::default()
        };
        let meter = Arc::new(Meter::for_endpoint(&ep, model_ref.clone(), std::slice::from_ref(&ep)));
        meter.prompt_suggestions.store(false, std::sync::atomic::Ordering::Relaxed);
        let port = NativePort::new(session, model_ref, Some(200_000), meter, wake);
        let mut pane = OpenCodePane::new(Box::new(port), scratch.to_path_buf(), String::new());
        pane.set_native();
        pane.drain();

        let now = Instant::now();
        pane.text(prefix, now);
        let _ = pane.paste(pasted_block, None, now);
        pane.text(suffix, now);
        let composed = ChatPane::draft(&pane).expect("composed draft must exist");
        assert_eq!(composed.prompt.full, full);
        assert_eq!(composed.prompt.pastes, vec![expected_range.clone()], "composer creates paste card range");

        // Simulate a failed checkpoint write and rollback -> paste card must survive put_back for retry.
        pane.defer_checkpoint = true;
        let _ = pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
        pane.defer_checkpoint = false;
        pane.tag_staged_ops(1);
        assert!(pane.rollback_staged_ops(1, "checkpoint failed"));
        let recovered = ChatPane::draft(&pane).expect("rollback puts draft back");
        assert_eq!(recovered.prompt.full, full);
        assert_eq!(recovered.prompt.pastes, vec![expected_range.clone()], "paste card survives staging rollback");

        // Retry send through composer Enter -> NativePort -> FakeModel.
        let _ = pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut idle = false;
        while Instant::now() < deadline {
            pane.drain();
            if pane.status.run == RunState::Idle
                && pane.model.items.values().any(|i| matches!(i.kind, ItemKind::Assistant { .. }))
            {
                idle = true;
                break;
            }
            let _ = rx.recv_timeout(Duration::from_millis(50));
        }
        assert!(idle, "turn should finish");
        assert_eq!(server.model_requests().len(), 1, "exact 1 model request after rollback + retry");
        let sent_pastes = pane
            .model
            .items
            .values()
            .find_map(|i| match &i.kind {
                ItemKind::Prompt { text, pastes, .. } if text == &full => Some(pastes.clone()),
                _ => None,
            })
            .expect("sent prompt item should be present");
        assert_eq!(sent_pastes, vec![expected_range.clone()], "paste card survives full composer send");
    }

    // 2. Reopen the session from the JSONL file and verify the paste card survives reopen.
    let wake: crate::opencode_chat_tab::Wake = Arc::new(|| {});
    let reopened = Session::open_file("native-paste-1", make_config(), &history_file, wake.clone()).unwrap();
    let shown = reopened.shown();
    let reopened_prompt = shown
        .iter()
        .find(|s| matches!(&s.kind, claude_switch_agent::shown::ShownKind::Prompt(t) if t == &full))
        .expect("reopened prompt must exist in history");
    assert_eq!(reopened_prompt.pastes, vec![expected_range.clone()], "paste card survives reopen");

    let model_ref = ModelRef { provider: "Claude".into(), id: "sonnet".into(), variant: None };
    let port2 = NativePort::new(reopened, model_ref, Some(200_000), Arc::new(Meter::default()), wake);
    let mut reopened_pastes = None;
    for u in port2.drain() {
        if let Update::Items { upsert, .. } = u {
            for (_, item) in upsert {
                if let ItemKind::Prompt { text, pastes, .. } = item.kind
                    && text == full
                {
                    reopened_pastes = Some(pastes);
                }
            }
        }
    }
    assert_eq!(reopened_pastes, Some(vec![expected_range]), "reopened NativePort emits prompt paste ranges");
}

#[test]
fn native_next_prompt_suggestion_follows_setting_and_tab_accepts_without_sending() {
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;
    use std::time::Duration;

    use crate::native_chat::{Meter, NativePort};
    use crate::opencode_chat::types::{Port, PromptText};
    use claude_switch_agent::fake::{self, FakeModel, Tokens};
    use claude_switch_agent::{Config, Format, Secret, Session};

    // 1. Composer UI: hidden when setting is off, shown and accepted via Tab (or click) when on.
    let mut status = native_status();
    status.next_prompt = Some("Run the unit tests next".into());
    let (mut pane, port) = make_native_pane(status.clone());
    let now = Instant::now();

    // Setting off (default): chip is not shown and Tab does not fill it.
    draw_at(&mut pane, 1100, 640, true);
    assert!(pane.composer.hit_rect(ToolbarHit::NextPrompt).is_none());
    pane.key(Some(&KeyName::Tab), Mods::default(), None, false, now);
    assert_eq!(pane.composer.text(), "");

    // Turn setting on: chip appears and Tab accepts it into the editor without sending.
    let prefs = NativeComposerPrefs { prompt_suggestions: true, ..Default::default() };
    pane.composer.native_prefs = prefs;
    draw_at(&mut pane, 1100, 640, true);
    assert!(pane.composer.hit_rect(ToolbarHit::NextPrompt).is_some(), "suggestion chip shown when enabled");
    pane.key(Some(&KeyName::Tab), Mods::default(), None, false, now);
    assert_eq!(pane.composer.text(), "Run the unit tests next");
    assert!(port.take_commands().is_empty(), "Tab acceptance must never send");

    // Clicking a new suggestion chip also fills without sending.
    pane.composer.clear_draft();
    status.next_prompt = Some("Add a changelog note".into());
    port.push_status(status.clone());
    pane.drain();
    draw_at(&mut pane, 1100, 640, true);
    let chip = pane.composer.hit_rect(ToolbarHit::NextPrompt).expect("new suggestion chip");
    click(&mut pane, chip);
    assert_eq!(pane.composer.text(), "Add a changelog note");
    assert!(port.take_commands().is_empty());

    // 2. End-to-end stand-in model generation gated by `Meter::prompt_suggestions`.
    let server = FakeModel::start(vec![
        fake::anthropic_turn(&["All checks pass."], &[], Tokens::default()),
        fake::anthropic_turn(&["Inspect the diff before committing"], &[], Tokens::default()),
    ]);
    let scratch = crate::testing::Scratch::created("cs-native-next-prompt");
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake: crate::opencode_chat_tab::Wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Anthropic, format!("{}/v1", server.url), Secret::new("k"), "sonnet");
    config.cwd = scratch.to_path_buf();
    config.claude_home = None;
    config.system_prompt = "Test.".into();
    let session = Session::open("native-suggest-1", config, Default::default(), wake.clone()).unwrap();
    let meter = Arc::new(Meter::default());
    meter.prompt_suggestions.store(true, Ordering::Relaxed);
    let model_ref = ModelRef { provider: "Claude".into(), id: "sonnet".into(), variant: None };
    let port = NativePort::new(session, model_ref, Some(200_000), meter.clone(), wake);
    let _ = port.drain();
    assert!(port.send(Command::Send {
        operation: 1,
        id: "msg-suggest-1".into(),
        text: PromptText { full: "Run the checks".into(), ..Default::default() },
    }));

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut suggested = None;
    while Instant::now() < deadline {
        for u in port.drain() {
            if let Update::Status(st) = u
                && st.next_prompt.is_some()
            {
                suggested = st.next_prompt;
            }
        }
        if suggested.is_some() {
            break;
        }
        let _ = rx.recv_timeout(Duration::from_millis(50));
    }
    assert_eq!(suggested.as_deref(), Some("Inspect the diff before committing"));

    // Turning the setting off clears the suggestion on the next drain.
    meter.prompt_suggestions.store(false, Ordering::Relaxed);
    let mut cleared = false;
    for u in port.drain() {
        if let Update::Status(st) = u
            && st.next_prompt.is_none()
        {
            cleared = true;
        }
    }
    assert!(cleared, "turning prompt_suggestions off clears status.next_prompt");
}

/// The bar's menus, the recall popup, attachments and paste cards, light and dark, at a normal and a
/// narrow width: each stays inside the window. Written as pictures into `CS_NATIVE_COMPOSER_SHOTS`.
#[test]
fn native_composer_popups_fit_and_can_be_drawn() {
    let dir = std::env::var_os("CS_NATIVE_COMPOSER_SHOTS").map(PathBuf::from);
    if let Some(d) = &dir {
        std::fs::create_dir_all(d).unwrap();
    }
    let files = crate::testing::Scratch::created("cs-native-composer-shots");
    let (zip, notes, png) = (files.join("archive.zip"), files.join("my notes.txt"), files.join("photo.png"));
    std::fs::write(&zip, b"zip").unwrap();
    std::fs::write(&notes, b"notes").unwrap();
    std::fs::write(&png, crate::view::chat::clipboard::Picture::sample_png(64).to_png().unwrap()).unwrap();
    let talk = || {
        let mut status = native_status();
        status.session = Some("sess-shot".into());
        let (mut pane, port) = make_native_pane(status);
        port.push(Update::Items {
            reset: true,
            upsert: vec![
                prompt_item(10, "Fix the push bug", false),
                prompt_item(20, "Run the tests", false),
                prompt_item(30, "Push tags to the remote", false),
            ],
            remove: Vec::new(),
            message_ids: Default::default(),
        });
        pane.drain();
        pane
    };
    let now = Instant::now();
    for (width, w) in [("normal", 1100_u32), ("narrow", 480)] {
        for (theme, dark) in [("light", false), ("dark", true)] {
            let h = 640_u32;
            let pal = if dark { dark_pal() } else { light_pal() };
            let win = Rect::new(0.0, 0.0, w as f32, h as f32);
            let inside = |r: Rect| r.x >= 0.0 && r.y >= 0.0 && r.right() <= win.w && r.bottom() <= win.h;
            let shot = |pane: &mut OpenCodePane, name: &str, menu: Option<&mut mdshared_ui::menu::Menu<u32>>| {
                let mut gfx = Gfx::new();
                let mut bmp = Bitmap::new(w, h);
                let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
                pane.draw(&mut p, &pal, win, now, false, true);
                if let Some(menu) = menu {
                    menu.draw(&mut p, &pal, win.w, win.h);
                }
                if let Some(d) = &dir {
                    bmp.write_png(&d.join(format!("{name}-{width}-{theme}.png"))).unwrap();
                }
            };

            // The Mode menu as the window opens it, at the button (in the overflow menu when narrow).
            let mut pane = talk();
            shot(&mut pane, "bar", None);
            let button = pane.composer.hit_rect(ToolbarHit::Mode).or(pane.composer.hit_rect(ToolbarHit::Overflow));
            let mut st = crate::state::AppState::new(crate::source::Source::Demo, Some(dark), Default::default());
            let t = crate::tabs::NewTab { label: "Native".into(), color: [0; 3], session: None, account: None };
            let id = st.tabs.open(t, crate::term::Term::empty((10, 10)));
            st.tabs.get_mut(id).unwrap().native = Some(crate::native_chat_tab::NativeTab {
                scheduled: None,
                session: "sess-shot".into(),
                endpoint: "gw".into(),
                model: "claude-sonnet-5-5".into(),
                effort: None,
                mode: NativeMode::Open,
                network: false,
            });
            st.open_native_mode_menu(id, button.expect("Mode or the overflow button"));
            let (_, mut menu) = st.menu.take().unwrap();
            shot(&mut pane, "mode-menu", Some(&mut menu));

            // The effort menu, or what the narrow bar folds away.
            let open = if width == "normal" { ToolbarHit::Effort } else { ToolbarHit::Overflow };
            let r = pane.composer.hit_rect(open).unwrap();
            let _ = pane.pointer_press(r.cx(), r.cy(), Button::Left, 1, Mods::default(), now);
            shot(&mut pane, if width == "normal" { "effort-menu" } else { "overflow-menu" }, None);
            assert!(inside(pane.composer.picker_row(0).0), "{width}: the first row is in the window");

            let mut pane = talk();
            shot(&mut pane, "bar", None);
            pane.text("/", now);
            assert!(pane.composer.slash_open());
            shot(&mut pane, "slash-menu", None);
            let mut pane = talk();
            shot(&mut pane, "bar", None);
            pane.text("/permissions ", now);
            shot(&mut pane, "slash-permissions", None);

            let mut pane = talk();
            shot(&mut pane, "bar", None);
            pane.key(Some(&KeyName::Char('r')), Mods { ctrl: true, ..Mods::default() }, None, false, now);
            shot(&mut pane, "recall", None);
            assert!(inside(pane.composer.history_bounds()), "{width}: the recall popup is in the window");

            // A picture, two files and a pasted block wait in the box.
            let mut pane = talk();
            crate::opencode_chat_tab::ChatPane::attach_pictures(&mut pane, &[png.clone(), zip.clone(), notes.clone()]);
            let deadline = Instant::now() + std::time::Duration::from_secs(5);
            while pane.composer.picture_issue().is_some() {
                pane.drain();
                assert!(Instant::now() < deadline, "the picture loads");
                std::thread::yield_now();
            }
            pane.text("What failed here?\n", now);
            let _ = pane.paste("line 1\nline 2\nline 3\nline 4\nline 5\nline 6\n", None, now);
            shot(&mut pane, "attachments", None);
            for hit in [ToolbarHit::Send, ToolbarHit::Attach] {
                if let Some(r) = pane.composer.hit_rect(hit) {
                    assert!(inside(r), "{width}: the bar stays in the window with attachments");
                }
            }
        }
    }
}

#[test]
fn native_composer_offscreen_screenshots() {
    let dir = std::env::var_os("CS_NATIVE_COMPOSER_SHOTS").map(PathBuf::from);
    if let Some(ref d) = dir {
        std::fs::create_dir_all(d).unwrap();
    }
    let now = Instant::now();
    let render = |pane: &mut OpenCodePane, w: u32, h: u32, dark: bool| {
        let mut gfx = Gfx::new();
        let mut bmp = Bitmap::new(w, h);
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        let pal = if dark { dark_pal() } else { light_pal() };
        pane.draw(&mut p, &pal, Rect::new(0.0, 0.0, w as f32, h as f32), now, false, true);
        bmp
    };

    // 1. Active conversation (normal dark + narrow dark): paste card, running Stop+Send, file chip.
    let mut active_status = native_status();
    active_status.session = Some("sess-shot".into());
    active_status.run = RunState::Running;
    let (mut active, port) = make_native_pane(active_status);
    active.composer.native_prefs.mode = NativeMode::Edits;
    let pasted = "error[E0308]: mismatched types\n  --> src/lib.rs:42:9\n   |\n42 |     foo(bar)\n   |         ^^^\n";
    let prompt_full = format!("Fix this compiler error:\n{pasted}");
    let paste_start = "Fix this compiler error:\n".len();
    let paste_range = paste_start..(paste_start + pasted.len());
    port.push(Update::Items {
        message_ids: Arc::new(BTreeMap::from([(1, "m1".into()), (2, "m2".into())])),
        reset: true,
        upsert: vec![
            (
                ItemId { offset: 1, block: 0 },
                Item {
                    timestamp: None,
                    kind: ItemKind::Prompt {
                        text: prompt_full,
                        uuid: Some("m1".into()),
                        pastes: vec![paste_range],
                        pictures: Vec::new(),
                        synthetic: false,
                        queued: false,
                    },
                },
            ),
            (
                ItemId { offset: 2, block: 0 },
                Item {
                    timestamp: None,
                    kind: ItemKind::Assistant {
                        markdown: "Looking at `src/lib.rs:42` and updating the call site.".into(),
                        thought: false,
                    },
                },
            ),
        ],
        remove: Vec::new(),
    });
    active.drain();
    active.text("Also check the unit tests", now);
    let bmp_normal_dark = render(&mut active, 1100, 640, true);
    assert!(active.composer.hit_rect(ToolbarHit::Send).is_some());
    assert!(active.composer.hit_rect(ToolbarHit::Stop).is_some());

    let bmp_narrow_dark = render(&mut active, 480, 640, true);
    assert!(active.composer.hit_rect(ToolbarHit::Overflow).is_some());

    // 2. Welcome page (normal light + narrow light): starter pills + next-prompt suggestion chip.
    let mut welcome_status = native_status();
    welcome_status.session = None;
    welcome_status.next_prompt = Some("Summarize the recent commits in this branch".into());
    let (mut welcome, _) = make_native_pane(welcome_status);
    welcome.composer.native_prefs.prompt_suggestions = true;
    welcome.composer.native_prefs.mode = NativeMode::Ask;
    let bmp_normal_light = render(&mut welcome, 1100, 640, false);
    assert!(!welcome.welcome_hits.is_empty());
    assert!(welcome.composer.hit_rect(ToolbarHit::NextPrompt).is_some());

    let bmp_narrow_light = render(&mut welcome, 480, 640, false);
    assert!(welcome.composer.hit_rect(ToolbarHit::Overflow).is_some());

    if let Some(d) = dir {
        bmp_normal_dark.write_png(&d.join("native-composer-normal-dark.png")).unwrap();
        bmp_normal_light.write_png(&d.join("native-composer-normal-light.png")).unwrap();
        bmp_narrow_dark.write_png(&d.join("native-composer-narrow-dark.png")).unwrap();
        bmp_narrow_light.write_png(&d.join("native-composer-narrow-light.png")).unwrap();
    }
}

#[test]
fn duplicate_model_ids_across_endpoints_require_disambiguation_and_chips_carry_endpoint() {
    let mut status = native_status();
    status.model =
        Some(ModelRef { provider: "Primary".into(), id: "shared-sonnet".into(), variant: Some("high".into()) });
    status.models = vec![
        ModelInfo {
            provider: "Primary".into(),
            id: "shared-sonnet".into(),
            name: "shared-sonnet".into(),
            variants: vec!["low".into(), "high".into()],
            hidden_alias: false,
            note: None,
            default_variant: None,
            images: Some(true),
        },
        ModelInfo {
            provider: "Backup".into(),
            id: "shared-sonnet".into(),
            name: "shared-sonnet".into(),
            variants: vec!["high".into()],
            hidden_alias: false,
            note: None,
            default_variant: None,
            images: Some(true),
        },
    ];
    let (mut pane, port) = make_native_pane(status);
    let now = Instant::now();
    let send_line = |pane: &mut OpenCodePane, line: &str| {
        pane.composer.clear_draft();
        pane.text(line, now);
        pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now)
    };

    // 1. Typing an ambiguous unqualified `/model shared-sonnet` asks instead of picking Primary.
    let _ = send_line(&mut pane, "/model shared-sonnet");
    assert!(port.take_commands().is_empty(), "ambiguous /model must not silently switch");
    assert_eq!(pane.composer.picker_kind(), Some(PickerKind::Model), "ambiguous /model opens the picker to ask");
    let notice = pane.composer.limit_notice().unwrap_or_default().to_owned();
    assert!(
        notice.contains("Primary/shared-sonnet") && notice.contains("Backup/shared-sonnet"),
        "notice must list qualified endpoint/model options: {notice}"
    );
    assert_eq!(pane.composer.text(), "/model shared-sonnet", "ambiguous command text stays in editor");

    // 2. Typing qualified `/model Backup/shared-sonnet` selects Backup unambiguously.
    let _ = pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
    pane.composer.clear_draft();
    let _ = send_line(&mut pane, "/model Backup/shared-sonnet");
    let cmds = port.take_commands();
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            Command::Model(m) if m.provider == "Backup" && m.id == "shared-sonnet" && m.variant.as_deref() == Some("high")
        )),
        "qualified /model must pick exact endpoint and model: {cmds:?}"
    );

    // 3. Clicking the second endpoint's inline `/model` chip in the slash menu selects Backup directly.
    pane.composer.clear_draft();
    pane.text("/model", now);
    draw_at(&mut pane, 1100, 640, true);
    let chip = pane.composer.slash_arg_rect(0, 1).expect("second endpoint model chip must render");
    let _ = click(&mut pane, chip);
    let cmds = port.take_commands();
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            Command::Model(m) if m.provider == "Backup" && m.id == "shared-sonnet"
        )),
        "clicking Backup's /model chip must carry endpoint Backup: {cmds:?}"
    );
}

#[test]
fn reversible_draft_preserves_cards_files_and_preparing_pictures_across_recall_ctrl_r_and_autosave() {
    use crate::opencode_chat_tab::ChatPane;
    use crate::view::chat::clipboard::{Picture as ClipPicture, worker::Task};

    let mut status = native_status();
    status.session = Some("sess-rev".into());
    let (mut pane, port) = make_native_pane(status);
    let now = Instant::now();
    port.push(Update::Items {
        message_ids: Arc::new(BTreeMap::from([(1, "m1".into())])),
        reset: true,
        upsert: vec![(
            ItemId { offset: 1, block: 0 },
            Item {
                timestamp: None,
                kind: ItemKind::Prompt {
                    uuid: None,
                    text: "older prompt".into(),
                    pastes: Vec::new(),
                    pictures: Vec::new(),
                    synthetic: false,
                    queued: false,
                },
            },
        )],
        remove: Vec::new(),
    });
    pane.drain();

    // Build a real draft with typed text, a paste card, an attached file, and a still-preparing picture.
    let dir = std::env::temp_dir().join(format!("cs-rev-draft-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let file_a = dir.join("notes.txt");
    let file_b = dir.join("extra.txt");
    std::fs::write(&file_a, "hello").unwrap();
    std::fs::write(&file_b, "world").unwrap();

    pane.text("keep me ", now);
    let big_paste = (0..12).map(|i| format!("pasted line {i}")).collect::<Vec<_>>().join("\n");
    let _ = pane.paste(&big_paste, None, now);
    pane.composer.attach_files(std::slice::from_ref(&file_a));
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while ChatPane::unsaved_pictures(&pane) {
        pane.composer.collect_pictures();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    let sample = ClipPicture::sample_png(64);
    let (tx, task) = Task::controlled();
    pane.composer.add_controlled_picture_for_test(sample.bytes(), task);
    assert!(ChatPane::unsaved_pictures(&pane), "preparing picture must be tracked before recall");

    // 1. Up recall replaces visible text, yet autosave (`ChatPane::draft`) keeps the REAL draft and
    //    `unsaved_pictures()` still reports the preparing picture.
    let _ = pane.key(Some(&KeyName::Up), Mods::default(), None, false, now);
    assert_eq!(pane.composer.text(), "older prompt");
    assert!(ChatPane::unsaved_pictures(&pane), "preparing picture must remain tracked while browsing recall");
    let saved_while_browsing = ChatPane::draft(&pane).expect("autosave must keep real draft during recall");
    assert!(saved_while_browsing.prompt.full.contains("keep me"), "{:?}", saved_while_browsing.prompt.full);
    assert!(saved_while_browsing.prompt.full.contains("pasted line 0"), "{:?}", saved_while_browsing.prompt.full);
    assert!(saved_while_browsing.prompt.full.contains("notes.txt"), "{:?}", saved_while_browsing.prompt.full);
    assert!(!saved_while_browsing.prompt.pastes.is_empty(), "paste card range preserved in autosave");
    assert!(!saved_while_browsing.prompt.full.contains("older prompt"));

    // Finish the preparing picture WHILE still browsing recall, then press Escape to restore.
    tx.send(Ok(sample)).unwrap();
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while ChatPane::unsaved_pictures(&pane) {
        pane.composer.collect_pictures();
        assert!(Instant::now() < deadline, "preparing picture should finish while browsing recall");
        std::thread::yield_now();
    }
    let _ = pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
    let restored = ChatPane::draft(&pane).expect("Escape restores full draft");
    assert!(restored.prompt.full.contains("keep me") && restored.prompt.full.contains("pasted line 0"));
    assert!(restored.prompt.full.contains("notes.txt"));
    assert_eq!(restored.prompt.pastes.len(), 1, "paste card restored");
    assert_eq!(restored.prompt.pictures.len(), 1, "preparing picture survived Up/Escape intact");

    // 2. Ctrl+R choice enters the same reversible transaction: autosave keeps real draft and
    //    Escape restores text + card + file + picture.
    let ctrl = Mods { ctrl: true, ..Default::default() };
    let _ = pane.key(Some(&KeyName::Char('r')), ctrl, None, false, now);
    let _ = pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert_eq!(pane.composer.text(), "older prompt");
    let during_ctrl_r = ChatPane::draft(&pane).expect("autosave must keep real draft after Ctrl+R fill");
    assert!(during_ctrl_r.prompt.full.contains("keep me") && during_ctrl_r.prompt.pictures.len() == 1);
    let _ = pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
    let after_esc = ChatPane::draft(&pane).expect("Escape after Ctrl+R restores real draft");
    assert!(after_esc.prompt.full.contains("keep me") && after_esc.prompt.pictures.len() == 1);
    assert_eq!(after_esc.prompt.pastes.len(), 1);

    // 3. Attaching a file during recall commits the recalled text so pressing Down does NOT clobber it.
    let _ = pane.key(Some(&KeyName::Up), Mods::default(), None, false, now);
    assert_eq!(pane.composer.text(), "older prompt");
    pane.composer.attach_files(std::slice::from_ref(&file_b));
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while ChatPane::unsaved_pictures(&pane) {
        pane.composer.collect_pictures();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    let _ = pane.key(Some(&KeyName::Down), Mods::default(), None, false, now);
    let committed = ChatPane::draft(&pane).expect("committed draft after attaching file during recall");
    assert!(committed.prompt.full.contains("older prompt") && committed.prompt.full.contains("extra.txt"));

    // 4. Welcome starter pills hide when a draft exists, and starter fill is reversible via Escape.
    let mut welcome_status = native_status();
    welcome_status.session = None;
    let (mut welcome, _) = make_native_pane(welcome_status);
    welcome.text("draft on welcome", now);
    draw_at(&mut welcome, 1100, 640, true);
    assert!(welcome.welcome_hits.is_empty(), "starter pills must not appear over a non-empty draft");
    let _ = welcome.composer.fill_starter_command(welcome.model.generation, "goal");
    assert_eq!(welcome.composer.text(), "/goal ");
    let _ = welcome.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
    assert_eq!(welcome.composer.text(), "draft on welcome", "Escape must undo starter command fill");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ctrl_r_history_popup_loads_older_history_on_up() {
    let mut status = native_status();
    status.session = Some("sess-ctrlr-earlier".into());
    status.has_earlier = true;
    let (mut pane, port) = make_native_pane(status.clone());
    let now = Instant::now();
    port.push(Update::Items {
        message_ids: Arc::new(BTreeMap::from([(2, "m2".into())])),
        reset: true,
        upsert: vec![(
            ItemId { offset: 2, block: 0 },
            Item {
                timestamp: None,
                kind: ItemKind::Prompt {
                    uuid: None,
                    text: "recent prompt".into(),
                    pastes: Vec::new(),
                    pictures: Vec::new(),
                    synthetic: false,
                    queued: false,
                },
            },
        )],
        remove: Vec::new(),
    });
    pane.drain();

    // Open Ctrl+R and search for an older prompt that is not loaded yet.
    let ctrl = Mods { ctrl: true, ..Default::default() };
    let _ = pane.key(Some(&KeyName::Char('r')), ctrl, None, false, now);
    pane.text("ancient", now);
    // Pressing Up asks the port for older history as the popup promises.
    let _ = pane.key(Some(&KeyName::Up), Mods::default(), None, false, now);
    let cmds = port.take_commands();
    assert!(cmds.iter().any(|c| matches!(c, Command::Earlier)), "Ctrl+R Up must load older history: {cmds:?}");

    // Deliver the older page; Ctrl+R now matches and fills it on Enter.
    status.has_earlier = false;
    port.push_status(status);
    port.push(Update::Items {
        message_ids: Arc::new(BTreeMap::from([(1, "m1".into()), (2, "m2".into())])),
        reset: true,
        upsert: vec![
            (
                ItemId { offset: 1, block: 0 },
                Item {
                    timestamp: None,
                    kind: ItemKind::Prompt {
                        uuid: None,
                        text: "ancient deploy script".into(),
                        pastes: Vec::new(),
                        pictures: Vec::new(),
                        synthetic: false,
                        queued: false,
                    },
                },
            ),
            (
                ItemId { offset: 2, block: 0 },
                Item {
                    timestamp: None,
                    kind: ItemKind::Prompt {
                        uuid: None,
                        text: "recent prompt".into(),
                        pastes: Vec::new(),
                        pictures: Vec::new(),
                        synthetic: false,
                        queued: false,
                    },
                },
            ),
        ],
        remove: Vec::new(),
    });
    pane.drain();
    let _ = pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert_eq!(pane.composer.text(), "ancient deploy script");
}

#[test]
fn native_slash_grammar_handles_malformed_escape_and_real_paths() {
    let (mut pane, port) = make_native_pane(native_status());
    let now = Instant::now();
    let send = |pane: &mut OpenCodePane, line: &str| {
        pane.composer.clear_draft();
        pane.text(line, now);
        pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now)
    };

    // 1. Malformed command forms stay in the editor with an explanatory hint and send nothing.
    for bad in ["/compact/", "/model/opus", "/ compact", "/"] {
        pane.composer.clear_draft();
        pane.text(bad, now);
        if pane.composer.popup_open() {
            let _ = pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
        }
        let _ = pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
        assert!(port.take_commands().is_empty(), "malformed `{bad}` must not send");
        assert_eq!(pane.composer.text(), bad, "malformed `{bad}` must stay in editor");
        assert!(pane.composer.limit_notice().is_some(), "malformed `{bad}` must show a hint");
    }

    // 2. Leading-space escape really sends literal text without running any command.
    for escaped in [" /compact", " /unknown"] {
        let _ = send(&mut pane, escaped);
        let cmds = port.take_commands();
        assert!(
            cmds.iter().any(|c| matches!(c, Command::Send { text, .. } if text.full == escaped)),
            "leading-space escape `{escaped}` must send literal text: {cmds:?}"
        );
    }

    // 3. Prompts starting with a real absolute path still send as normal prompts.
    for path_prompt in ["/usr/local/bin/foo", "/tmp/report.txt please check this"] {
        let _ = send(&mut pane, path_prompt);
        let cmds = port.take_commands();
        assert!(
            cmds.iter().any(|c| matches!(c, Command::Send { text, .. } if text.full == path_prompt)),
            "real path prompt `{path_prompt}` must send as normal text: {cmds:?}"
        );
    }
}

#[test]
fn slash_commands_shortcuts_and_attachments_share_one_ownership_and_send_gate() {
    use crate::opencode_chat::types::{CommandInfo, Outgoing, SendState};
    use crate::opencode_chat_tab::ChatPane;
    use crate::view::chat::clipboard::{Picture as ClipPicture, worker::Task};
    use crate::view::opencode::composer;

    let mut status = native_status();
    status.commands.push(CommandInfo { name: "review".into(), description: "Review code".into() });
    status.commands.push(CommandInfo { name: "mcp".into(), description: "MCP servers".into() });
    status.commands.push(CommandInfo { name: "subagents".into(), description: "Subagent limit".into() });
    let (mut pane, port) = make_native_pane(status.clone());
    let now = Instant::now();

    let dir = std::env::temp_dir().join(format!("cs-slash-own-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let sample_file = dir.join("main.rs");
    std::fs::write(&sample_file, "fn main() {}").unwrap();

    let attach_ready_pic = |pane: &mut OpenCodePane| {
        let sample = ClipPicture::sample_png(48);
        let (tx, task) = Task::controlled();
        pane.composer.add_controlled_picture_for_test(sample.bytes(), task);
        tx.send(Ok(sample)).unwrap();
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while ChatPane::unsaved_pictures(pane) {
            pane.composer.collect_pictures();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
    };

    let attach_and_wait = |pane: &mut OpenCodePane, path: &std::path::PathBuf| {
        pane.composer.attach_files(std::slice::from_ref(path));
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while ChatPane::unsaved_pictures(pane) {
            pane.composer.collect_pictures();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
    };

    // 1. `/compact` with attached file + picture consumes ONLY `/compact` and keeps BOTH.
    attach_and_wait(&mut pane, &sample_file);
    attach_ready_pic(&mut pane);
    pane.text("/compact", now);
    let _ = pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    let cmds = port.take_commands();
    assert!(cmds.iter().any(|c| matches!(c, Command::Compact { .. })), "{cmds:?}");
    let kept = ChatPane::draft(&pane).expect("attachments must remain after /compact");
    assert!(kept.prompt.full.contains("main.rs") && !kept.prompt.full.contains("/compact"), "{:?}", kept.prompt.full);
    assert_eq!(kept.prompt.pictures.len(), 1, "picture must remain after /compact");

    // 2. `/mcp` and `/subagents` with attached picture consume only command text and keep picture.
    for cmd_line in ["/mcp", "/subagents 4"] {
        pane.text(cmd_line, now);
        let _ = pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
        let cmds = port.take_commands();
        assert!(
            cmds.iter().any(|c| matches!(c, Command::NativeSlash { .. })),
            "`{cmd_line}` with picture must dispatch cleanly: {cmds:?}"
        );
        let kept = ChatPane::draft(&pane).expect("attachments must remain after local server command");
        assert_eq!(kept.prompt.pictures.len(), 1);
        assert!(kept.prompt.full.contains("main.rs"));
    }

    // 3. Exact-token custom command `/review` submitted via the OPEN slash menu with an attached
    //    file expands the file path into `text` and `raw`.
    pane.composer.clear_draft();
    attach_and_wait(&mut pane, &sample_file);
    pane.text("/review", now);
    assert!(pane.composer.popup_open(), "slash menu must be open for exact /review");
    let _ = pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    let cmds = port.take_commands();
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            Command::NativeSlash { name, text, .. } if name == "review" && text.contains("main.rs")
        )),
        "open slash menu Enter must carry attached file path into /review args: {cmds:?}"
    );

    // 4. Configured shortcut (`RunOwn`) keeps unrelated editor draft and attachments untouched.
    pane.composer.clear_draft();
    pane.text("unrelated draft", now);
    attach_and_wait(&mut pane, &sample_file);
    pane.composer.native_prefs.own_commands = vec!["ping".into()];
    draw_at(&mut pane, 1100, 640, true);
    let own_rect = pane.composer.hit_rect(ToolbarHit::Own(0)).expect("configured shortcut button");
    let _ = click(&mut pane, own_rect);
    let cmds = port.take_commands();
    assert!(cmds.iter().any(|c| matches!(c, Command::Send { text, .. } if text.full == "ping")), "{cmds:?}");
    let kept = ChatPane::draft(&pane).expect("shortcut must not clear unrelated draft");
    assert!(kept.prompt.full.contains("unrelated draft") && kept.prompt.full.contains("main.rs"));

    // 5. Queue cap (`MAX_OUTGOING_UNSENT`) and size limit (`MAX_DRAFT_BYTES`) apply to custom slash
    //    commands AND configured shortcuts too.
    let mut full_status = status.clone();
    full_status.outgoing = (0..composer::MAX_OUTGOING_UNSENT)
        .map(|i| Outgoing { id: format!("u{i}"), text: format!("msg {i}").into(), state: SendState::Queued })
        .collect();
    port.push_status(full_status);
    pane.drain();
    pane.composer.clear_draft();
    pane.text("/review check this", now);
    let _ = pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(port.take_commands().is_empty(), "/review must obey MAX_OUTGOING_UNSENT");
    assert!(pane.composer.limit_notice().is_some());

    draw_at(&mut pane, 1100, 640, true);
    let own_rect = pane.composer.hit_rect(ToolbarHit::Own(0)).unwrap();
    let _ = click(&mut pane, own_rect);
    assert!(port.take_commands().is_empty(), "configured shortcut must obey MAX_OUTGOING_UNSENT");

    // Size limit on `/review` via shortcut.
    port.push_status(status);
    pane.drain();
    let huge = format!("/review {}", "a".repeat(composer::MAX_DRAFT_BYTES + 16));
    pane.composer.native_prefs.own_commands = vec![huge];
    draw_at(&mut pane, 1100, 640, true);
    let own_rect = pane.composer.hit_rect(ToolbarHit::Own(0)).unwrap();
    let _ = click(&mut pane, own_rect);
    assert!(port.take_commands().is_empty(), "oversized slash command must obey MAX_DRAFT_BYTES");
    assert!(pane.composer.limit_notice().is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn native_clear_warns_on_attachments_pending_pictures_unfinished_answers_and_rechecks_on_confirm() {
    use crate::native_chat_tab::NativeTab;
    use crate::opencode_chat::types::{Ask, AskKey, Field, FieldKind, FormAsk};
    use crate::view::chat::clipboard::{Picture as ClipPicture, worker::Task};
    use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel};

    let mut status = native_status();
    status.session = None;
    status.run = RunState::Idle;
    let (mut pane, port) = make_native_pane(status.clone());
    let now = Instant::now();

    let dir = std::env::temp_dir().join(format!("cs-clear-c4-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let attached = dir.join("keep.txt");
    std::fs::write(&attached, "important").unwrap();

    // Add a pending form ask and type an unfinished answer into it BEFORE typing `/clear`
    // (which opens the slash popup).
    let mut with_ask = status.clone();
    with_ask.asks.push(Ask::Form(FormAsk {
        key: AskKey { id: "ask-1".into(), session: "sess-fresh".into(), revision: 0 },
        subagent: None,
        title: "Details".into(),
        description: String::new(),
        fields: Some(vec![Field {
            key: "q1".into(),
            title: "Reason".into(),
            description: String::new(),
            required: true,
            kind: FieldKind::Text,
        }]),
    }));
    port.push_status(with_ask);
    pane.drain();
    draw_at(&mut pane, 1100, 640, true);
    let armed = Instant::now() + std::time::Duration::from_secs(1);
    assert!(pane.asks.enter_focus(true));
    let _ = pane.text("wait, check path first", armed);
    if !pane.asks.has_drafts() {
        let _ = pane.key(Some(&KeyName::Tab), Mods::default(), None, false, armed);
        let _ = pane.text("wait, check path first", armed);
    }
    assert!(pane.asks.has_drafts(), "ask form must hold unfinished answer");
    pane.asks.clear_focus();

    // Editor-originated `/clear` on a fresh session with attached file + preparing picture + unfinished ask answer.
    pane.composer.attach_files(std::slice::from_ref(&attached));
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while pane.composer.unsaved_pictures() {
        pane.composer.collect_pictures();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    let sample = ClipPicture::sample_png(48);
    let (_tx, task) = Task::controlled();
    pane.composer.add_controlled_picture_for_test(sample.bytes(), task);
    pane.text("/clear", now);

    let mut st = crate::state::AppState::new(crate::source::Source::Demo, None, Default::default());
    st.config.native_agent.endpoints.push(Endpoint {
        name: "Demo".into(),
        format: NativeFormat::Anthropic,
        base_url: "http://127.0.0.1:1".into(),
        models: vec![NativeModel {
            id: "claude-sonnet-5-5".into(),
            window: claude_switch_core::config::ModelWindow { reported: Some(200_000), ..Default::default() },
            efforts: vec!["medium".into()],
            image_input: None,
            gateway_provider: None,
            default_effort: None,
        }],
        ..Default::default()
    });
    let t = crate::tabs::NewTab { label: "Native".into(), color: [0; 3], session: None, account: None };
    let id = st.tabs.open(t, crate::term::Term::empty((10, 10)));
    let tab = st.tabs.get_mut(id).unwrap();
    tab.folder = Some(dir.clone());
    tab.native = Some(NativeTab {
        endpoint: "Demo".into(),
        model: "claude-sonnet-5-5".into(),
        effort: Some("medium".into()),
        session: "sess-fresh".into(),
        scheduled: None,
        mode: NativeMode::Ask,
        network: false,
    });
    tab.opencode_chat = Some(Box::new(pane));
    st.tabs.active = Some(id);

    // 1. Editor-originated `/clear` MUST warn about attachments, pending pictures, and unfinished answers.
    st.ask_native_clear(id, true);
    let Some(crate::dialogs::Dialog::Confirm {
        text,
        then: crate::dialogs::Pending::NativeClear { session, from_editor, snapshot, .. },
        ..
    }) = st.dialog.take()
    else {
        panic!("expected NativeClear dialog even for from_editor=true with attachments/pictures/answers");
    };
    assert!(text.contains("attachments"), "must warn about attachments: {text}");
    assert!(text.contains("pictures still loading"), "must warn about pending pictures: {text}");
    assert!(text.contains("unfinished answers"), "must warn about unfinished answers: {text}");
    assert!(snapshot.has_draft && snapshot.has_pending_pictures && snapshot.has_unfinished_answers);

    // 2. While dialog is open, draft changes (user attaches a second file) -> confirm MUST NOT clear silently!
    let extra = dir.join("extra.txt");
    std::fs::write(&extra, "more").unwrap();
    st.tabs.get_mut(id).unwrap().opencode_chat.as_mut().unwrap().attach_pictures(std::slice::from_ref(&extra));
    st.confirm_native_clear(id, &session, from_editor, &snapshot);
    assert_eq!(
        st.tabs.get(id).unwrap().native.as_ref().unwrap().session,
        "sess-fresh",
        "changing draft while Clear dialog is open must abort clearing"
    );
    assert!(
        matches!(
            st.dialog,
            Some(crate::dialogs::Dialog::Confirm { then: crate::dialogs::Pending::NativeClear { .. }, .. })
        ),
        "aborted clear must re-open updated confirmation dialog"
    );

    // 3. If preparation fails (e.g. endpoint vanished before confirm), Clear leaves the original
    //    session, pane, and unsent attachments recoverable.
    let Some(crate::dialogs::Dialog::Confirm {
        then: crate::dialogs::Pending::NativeClear { session: s2, from_editor: fe2, snapshot: snap2, .. },
        ..
    }) = st.dialog.take()
    else {
        unreachable!();
    };
    let saved_endpoints = std::mem::take(&mut st.config.native_agent.endpoints);
    st.confirm_native_clear(id, &s2, fe2, &snap2);
    assert_eq!(
        st.tabs.get(id).unwrap().native.as_ref().unwrap().session,
        "sess-fresh",
        "failed Clear must keep original session intact"
    );
    assert!(
        st.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap().draft().is_some(),
        "failed Clear must preserve unsent draft/attachments"
    );
    st.config.native_agent.endpoints = saved_endpoints;

    // 4. Confirming with the refreshed unchanged snapshot succeeds through replace_native_tab(Clear),
    //    resetting conversation-specific tab state (goal ring, anchor, history flag) and starting fresh.
    st.tabs.get_mut(id).unwrap().native_goal_ring = Some(true);
    st.tabs.get_mut(id).unwrap().native_had_history = true;
    st.confirm_native_clear(id, &s2, fe2, &snap2);
    let tab_after = st.tabs.get(id).unwrap();
    assert_ne!(tab_after.native.as_ref().unwrap().session, "sess-fresh");
    assert_eq!(tab_after.native_goal_ring, None, "Clear must reset goal ring via replace_native_tab");
    assert!(!tab_after.native_had_history, "Clear must reset history flag via replace_native_tab");
    assert!(tab_after.chat_anchor.is_none(), "Clear must reset scroll anchor");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn opencode_preserves_background_running_slash_catalog_and_ctrl_shift_c() {
    use crate::opencode_chat::panels::{Child, ChildState, WorkerRun};
    use crate::opencode_chat::types::CommandInfo;
    use crate::opencode_chat_tab::ChatPane;
    use crate::view::opencode::slash;

    // 1. K9: OpenCode background_running ignores children and workers; native counts them.
    let mut st_bg = ready_status();
    st_bg.session = Some("sess-bg".into());
    st_bg.panels.children = Arc::new(vec![Child {
        model: None,
        id: "c1".into(),
        parent: "sess-bg".into(),
        workflow_managed: false,
        name: "general".into(),
        title: "helper".into(),
        state: ChildState::Running,
        started: 0,
        ended: None,
        call: String::new(),
        work: Default::default(),
    }]);
    st_bg.panels.workers = vec![WorkerRun {
        job: "w1".into(),
        call: "call-1".into(),
        input: Default::default(),
        started: Some(0),
        state: Some(Arc::new(claude_switch_core::bridge::Job {
            id: "w1".into(),
            label: Some("job".into()),
            worker: Some("w".into()),
            model: None,
            effort: None,
            effort_default: false,
            directory: PathBuf::new(),
            dir: PathBuf::new(),
            state: claude_switch_core::bridge::State::Running,
            session: None,
            reply: None,
            review: None,
            owner_gone: false,
            takes_messages: false,
            started_ms: 0,
            running_ms: Some(0),
            finished_ms: None,
            last_event_ms: None,
            last_tool: None,
            in_flight: None,
            waiting: None,
            owner: Some(1),
            child_pid: None,
            saved_ms: 0,
            log: PathBuf::new(),
        })),
    }];
    let port_oc = FakePort::new();
    port_oc.push_status(st_bg.clone());
    let mut oc_pane = OpenCodePane::new(Box::new(port_oc), PathBuf::from("/repo"), String::new());
    oc_pane.drain();
    assert!(
        !ChatPane::background_running(&oc_pane),
        "OpenCode background_running must preserve its shell-only predicate"
    );

    let (nat_pane, _) = make_native_pane(st_bg);
    assert!(
        ChatPane::background_running(&nat_pane),
        "native background_running must still count active children and workers"
    );

    // 2. C11: OpenCode slash catalog must not hide server commands named like native built-ins.
    let mut oc_status = ready_status();
    oc_status.client_commands = None;
    for name in ["goal", "context", "tasks", "clear", "new", "effort", "permissions"] {
        oc_status.commands.push(CommandInfo { name: name.into(), description: format!("Server {name}") });
    }
    let catalog = slash::catalog_for(&oc_status, false, &[]);
    for name in ["goal", "context", "tasks", "clear", "new", "effort", "permissions"] {
        assert!(
            catalog.iter().any(|e| e.name == name),
            "OpenCode server command `/{name}` must not be hidden by native built-ins"
        );
    }

    // 3. C12: Shared Ui preserves OpenCode/Claude Ctrl+Shift+C (not intercepted when allow_shift_copy == false).
    assert!(!oc_pane.ui.allow_shift_copy, "OpenCode Ui must keep allow_shift_copy disabled");
    assert!(nat_pane.ui.allow_shift_copy, "Native Ui must enable allow_shift_copy");
}

#[test]
fn native_file_detection_runs_off_ui_thread_and_retains_corrupt_picture_failure() {
    let dir = std::env::temp_dir().join(format!("cs-c10-worker-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let txt = dir.join("readme.md");
    std::fs::write(&txt, "# hello").unwrap();
    let bad_png = dir.join("broken.png");
    // Valid PNG magic header so sniffer recognizes PNG, followed by invalid PNG payload.
    std::fs::write(&bad_png, b"\x89PNG\r\n\x1a\nnot a valid png body").unwrap();

    let (mut pane, _) = make_native_pane(native_status());
    pane.composer.attach_files(&[txt.clone(), bad_png.clone()]);
    assert!(pane.composer.unsaved_pictures(), "attach_files must classify off the UI thread via an async chip");
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while !pane.composer.prompt().full.contains("readme.md") || pane.composer.limit_notice().is_none() {
        pane.composer.collect_pictures();
        assert!(Instant::now() < deadline, "async file classification should finish");
        std::thread::yield_now();
    }
    assert!(pane.composer.prompt().full.contains("readme.md"), "non-image file becomes an attached file path");
    assert!(
        pane.composer.picture_issue().is_some() && pane.composer.limit_notice().is_some(),
        "corrupt image failure must stay visible in composer state and notice"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn next_prompt_suggestion_never_executes_as_command_counts_cost_and_cancels_on_stop() {
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;
    use std::time::Duration;

    use crate::native_chat::{Meter, NativePort};
    use crate::opencode_chat::types::{Port, PromptText};
    use claude_switch_agent::fake::{self, FakeModel, Tokens};
    use claude_switch_agent::{Config, Format, Secret, Session};

    // 1. C13: Command-like suggestions are never displayed and never execute as slash commands.
    let mut st = native_status();
    st.next_prompt = Some("/clear".into());
    let (mut pane, _) = make_native_pane(st);
    pane.composer.native_prefs.prompt_suggestions = true;
    let now = Instant::now();
    let _ = pane.key(Some(&KeyName::Tab), Mods::default(), None, false, now);
    assert!(pane.composer.text().is_empty(), "command-like `/clear` suggestion must never be offered or accepted");

    // 2. C14 (cost accounting): Suggestion call's token usage is counted into total_cost_nanos.
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["Done."], &[], Tokens { input: 20_000, output: 1_000, ..Default::default() }),
        fake::anthropic_turn(
            &["Run the integration tests next"],
            &[],
            Tokens { input: 10_000, output: 500, ..Default::default() },
        ),
    ]);
    let (tx, rx) = mpsc::channel::<()>();
    let wake: crate::opencode_chat_tab::Wake = Arc::new(move || {
        let _ = tx.send(());
    });
    let mut cfg = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "claude-sonnet-4-5");
    cfg.system_prompt = "Test.".into();
    let session = Session::open("c14-cost", cfg, Default::default(), wake.clone()).unwrap();
    let meter = Arc::new(Meter::default());
    meter.prompt_suggestions.store(true, Ordering::Relaxed);
    let port = NativePort::new(
        session,
        ModelRef { provider: "Claude".into(), id: "claude-sonnet-4-5".into(), variant: None },
        Some(200_000),
        meter,
        wake,
    );
    let _ = port.drain();
    assert!(port.send(Command::Send { operation: 1, id: "m1".into(), text: PromptText::from("check build") }));
    let mut cost_after_turn = 0u64;
    let mut final_cost = 0u64;
    let mut got_suggestion = None;
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        for u in port.drain() {
            if let Update::Status(s) = u {
                if cost_after_turn == 0 && s.panels.context.total_cost_nanos > 0 {
                    cost_after_turn = s.panels.context.total_cost_nanos;
                }
                final_cost = s.panels.context.total_cost_nanos;
                if s.next_prompt.is_some() {
                    got_suggestion = s.next_prompt.clone();
                }
            }
        }
        if got_suggestion.is_some() && final_cost > cost_after_turn {
            break;
        }
        let _ = rx.recv_timeout(Duration::from_millis(50));
    }
    assert_eq!(got_suggestion.as_deref(), Some("Run the integration tests next"));
    assert!(
        final_cost > cost_after_turn,
        "suggestion call usage must increase total_cost_nanos (turn={cost_after_turn}, final={final_cost})"
    );

    // 3. C14 (cancelled by Stop): Stop while suggestion is in flight prevents Event::NextPrompt.
    let (release, gate) = mpsc::channel();
    let model2 = FakeModel::start(vec![
        fake::anthropic_turn(&["All set."], &[], Tokens { input: 100, output: 20, ..Default::default() }),
        fake::Reply::Gate(gate, Box::new(fake::anthropic_turn(&["Should never appear"], &[], Tokens::default()))),
    ]);
    let (tx2, rx2) = mpsc::channel::<()>();
    let wake2: crate::opencode_chat_tab::Wake = Arc::new(move || {
        let _ = tx2.send(());
    });
    let mut cfg2 = Config::new(Format::Anthropic, &model2.url, Secret::new("k"), "claude-sonnet-4-5");
    cfg2.system_prompt = "Test.".into();
    let session2 = Session::open("c14-stop", cfg2, Default::default(), wake2.clone()).unwrap();
    let meter2 = Arc::new(Meter::default());
    meter2.prompt_suggestions.store(true, Ordering::Relaxed);
    let port2 = NativePort::new(
        session2,
        ModelRef { provider: "Claude".into(), id: "claude-sonnet-4-5".into(), variant: None },
        Some(200_000),
        meter2,
        wake2,
    );
    let _ = port2.drain();
    assert!(port2.send(Command::Send { operation: 1, id: "m1".into(), text: PromptText::from("hello") }));
    let deadline = Instant::now() + Duration::from_secs(15);
    while model2.model_requests().len() < 2 {
        let _ = port2.drain();
        assert!(Instant::now() < deadline, "waiting for suggestion request to reach server");
        let _ = rx2.recv_timeout(Duration::from_millis(20));
    }
    assert!(port2.send(Command::Stop));
    let _ = port2.drain();
    let _ = release.send(());
    std::thread::sleep(Duration::from_millis(120));
    let mut saw_suggestion = None;
    for u in port2.drain() {
        if let Update::Status(s) = u
            && s.next_prompt.is_some()
        {
            saw_suggestion = s.next_prompt;
        }
    }
    assert!(saw_suggestion.is_none(), "Stop must cancel in-flight suggestion: {saw_suggestion:?}");
}

#[test]
fn gateway_picker_labels_and_aliases() {
    use claude_switch_agent::fake::FakeModel;
    use claude_switch_core::config::{Endpoint, NativeFormat};
    use serde_json::json;

    let fake = FakeModel::start(vec![]);
    let route = |id, provider| json!({"id": id, "owned_by": "model-gateway", "gateway_provider": provider});
    fake.set_models(
        200,
        json!({"data": [
            route("default", "Claude"), route("opus", "Claude"), route("sonnet", "Claude"),
            route("haiku", "Claude"), route("fable", "Claude"), route("named-claude", "Claude"),
            route("named-gpt", "Codex"), route("named-gemini", "Antigravity")
        ]}),
    );
    let mut st = crate::state::AppState::new(crate::source::Source::Demo, None, Default::default());
    let gateway = Endpoint {
        name: "gw".into(),
        format: NativeFormat::Anthropic,
        base_url: fake.url.clone(),
        ..Default::default()
    };
    let other = Endpoint {
        name: "other".into(),
        base_url: "https://other.example".into(),
        models: vec![claude_switch_core::config::NativeModel { id: "opus".into(), ..Default::default() }],
        ..Default::default()
    };
    let config = crate::native_chat_tab::agent_config(&gateway, String::new(), "");
    let read = claude_switch_agent::probe::models_named_checked(&config, &[]).unwrap();
    st.config.native_agent.endpoints = vec![gateway, other];
    crate::dialogs::merge_native_models(&mut st.config.native_agent, 0, read);

    for (endpoint, id) in [("gw", "named-claude"), ("gw", "opus"), ("other", "opus")] {
        let mut status = native_status();
        status.model = Some(ModelRef { provider: endpoint.into(), id: id.into(), variant: None });
        crate::native_chat::apply_models_to_status(&mut status, &st.native_models(), None);
        assert!(!status.native_model_unlisted);
        let (mut pane, port) = make_native_pane(status);
        draw_at(&mut pane, 1100, 640, true);
        let button = pane.composer.hit_rect(ToolbarHit::Model).unwrap();
        pane.pointer_press(button.cx(), button.cy(), Button::Left, 1, Mods::default(), Instant::now());
        let rows = pane.composer.picker_menu_items(0);
        let saved_alias = endpoint == "gw" && id == "opus";
        assert_eq!(rows.contains(&("opus · Claude", true)), saved_alias);
        for row in [
            "default · Claude",
            "sonnet · Claude",
            "haiku · Claude",
            "fable · Claude",
            "default",
            "sonnet",
            "haiku",
            "fable",
        ] {
            assert!(!rows.iter().any(|(label, _)| *label == row), "{rows:?}");
        }
        assert!(rows.contains(&("named-claude · Claude", id == "named-claude")));
        assert!(rows.contains(&("named-gpt · Codex", false)));
        assert!(rows.contains(&("named-gemini · Antigravity", false)));
        assert_eq!(rows.iter().filter(|(label, _)| *label == "opus").count(), 1, "{rows:?}");

        if endpoint == "other" {
            let now = Instant::now();
            pane.key(Some(&KeyName::Escape), Mods::default(), None, false, now);
            pane.text("/model", now);
            draw_at(&mut pane, 1100, 640, true);
            let first = pane.composer.slash_arg_rect(0, 0).expect("first model shortcut");
            click(&mut pane, first);
            let commands = port.take_commands();
            assert!(
                commands.iter().any(|c| matches!(c, Command::Model(m) if m.id == "named-claude")),
                "the first model shortcut must skip the floating gateway aliases: {commands:?}"
            );
        }
    }
}

fn listed_model(provider: &str, id: &str, backend: Option<&str>, hidden_alias: bool) -> ModelInfo {
    ModelInfo {
        note: None,
        provider: provider.into(),
        id: id.into(),
        name: backend.map_or_else(|| id.into(), |b| format!("{id} · {b}")),
        variants: Vec::new(),
        hidden_alias,
        default_variant: None,
        images: None,
    }
}

#[test]
fn model_command_leaves_out_hidden_gateway_aliases() {
    let run = |selected: &str, with_other: bool, line: &str| {
        let mut status = native_status();
        status.model = Some(ModelRef { provider: "gw".into(), id: selected.into(), variant: None });
        status.models.push(listed_model("gw", "opus", Some("Claude"), true));
        status.models.push(listed_model("gw", "claude-opus-5-5", Some("Claude"), false));
        if with_other {
            status.models.push(listed_model("other", "opus", None, false));
        }
        let (mut pane, port) = make_native_pane(status);
        draw_at(&mut pane, 1100, 640, true);
        port.take_commands();
        let now = Instant::now();
        pane.text(line, now);
        pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
        let picked = port.take_commands().into_iter().find_map(|c| match c {
            Command::Model(m) => Some(format!("{}/{}", m.provider, m.id)),
            _ => None,
        });
        (picked, pane.composer.limit_notice().unwrap_or_default().to_owned())
    };
    let picked = |selected, with_other, line| run(selected, with_other, line).0;

    let named = "claude-sonnet-5-5";
    assert_eq!(picked(named, false, "/model opus").as_deref(), Some("gw/claude-opus-5-5"));
    assert_eq!(picked(named, true, "/model opus").as_deref(), Some("other/opus"), "no false ambiguity");
    // The full name still reaches the alias, and a selected one counts as any other model.
    assert_eq!(picked(named, true, "/model gw/opus").as_deref(), Some("gw/opus"));
    let (none, notice) = run("opus", true, "/model opus");
    assert_eq!(none, None);
    assert!(notice.contains("gw/opus") && notice.contains("other/opus"), "{notice}");
}

#[test]
fn a_refresh_under_a_held_model_shortcut_never_picks_another_model() {
    for hides in [true, false] {
        let mut status = native_status();
        status.model = Some(ModelRef { provider: "gw".into(), id: "model-d".into(), variant: None });
        status.models =
            ["opus", "model-a", "model-b", "model-c", "model-d"].map(|id| listed_model("gw", id, None, false)).into();
        let (mut pane, port) = make_native_pane(status);
        let now = Instant::now();
        pane.text("/model", now);
        draw_at(&mut pane, 1100, 640, true);
        let chip = pane.composer.slash_arg_rect(0, 0).expect("first model shortcut");
        port.take_commands();
        pane.pointer_press(chip.cx(), chip.cy(), Button::Left, 1, Mods::default(), now);

        let mut fresh = pane.status.clone();
        fresh.models[0].hidden_alias = hides;
        fresh.models[0].images = Some(true);
        port.push_status(fresh);
        pane.drain();
        draw_at(&mut pane, 1100, 640, true);
        let under = pane.composer.slash_arg_rect(0, 0).expect("a shortcut in its place");
        assert!(under.contains(chip.cx(), chip.cy()));
        pane.pointer_release(chip.cx(), chip.cy(), Button::Left, Mods::default(), now);

        let picked: Vec<_> = port
            .take_commands()
            .into_iter()
            .filter_map(|c| match c {
                Command::Model(m) => Some(m.id),
                _ => None,
            })
            .collect();
        let expected: &[&str] = if hides { &[] } else { &["opus"] };
        assert_eq!(picked, expected, "alias hidden while held: {hides}");
    }
}

/// The window reads old model lists again when the model menu opens: the bar's button, the overflow
/// menu, `/model` and an ambiguous `/model name` all say that it did.
#[test]
fn every_way_to_the_model_menu_says_that_it_opened() {
    let now = Instant::now();
    let mut status = native_status();
    let mut other = status.models[0].clone();
    other.provider = "backup".into();
    status.models.push(other);
    let opened = |ev: Option<PaneEvent>, pane: &OpenCodePane, way: &str| {
        assert_eq!(pane.composer.picker_kind(), Some(PickerKind::Model), "{way}");
        assert_eq!(ev, Some(PaneEvent::NativeModelPickerOpened), "{way}");
    };

    let (mut pane, _port) = make_native_pane(status.clone());
    draw_at(&mut pane, 1100, 640, true);
    let button = pane.composer.hit_rect(ToolbarHit::Model).unwrap();
    let ev = pane.pointer_press(button.cx(), button.cy(), Button::Left, 1, Mods::default(), now);
    opened(ev, &pane, "the button");

    for line in ["/model", "/model claude-sonnet-5-5"] {
        let (mut pane, _port) = make_native_pane(status.clone());
        draw_at(&mut pane, 1100, 640, true);
        pane.text(line, now);
        let ev = pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
        opened(ev, &pane, line);
    }

    let (mut pane, _port) = make_native_pane(status);
    pane.composer.native_prefs.chips =
        vec![Control::Effort, Control::Context, Control::Mode, Control::Handover, Control::Clear, Control::Model];
    draw_at(&mut pane, 400, 640, true);
    let more = pane.composer.hit_rect(ToolbarHit::Overflow).expect("overflow button");
    pane.pointer_press(more.cx(), more.cy(), Button::Left, 1, Mods::default(), now);
    draw_at(&mut pane, 400, 640, true);
    let row = pane.composer.picker_menu_items(0).iter().position(|(l, _)| l.starts_with("Model: ")).expect("a row");
    let row = pane.composer.picker_row(row).0;
    let ev = pane.pointer_press(row.cx(), row.cy(), Button::Left, 1, Mods::default(), now);
    opened(ev, &pane, "the overflow menu");
}

/// A model its endpoint no longer lists has no known effort levels; naming it keeps the tab's own.
#[test]
fn naming_the_unlisted_model_keeps_its_effort() {
    let mut status = native_status();
    status.native_model_unlisted = true;
    status.models[0].variants.clear();
    let current = status.model.clone().unwrap();
    let (mut pane, port) = make_native_pane(status);
    draw_at(&mut pane, 1100, 640, true);
    let now = Instant::now();
    pane.text("/model claude-sonnet-5-5", now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert_eq!(port.take_commands(), vec![Command::Model(current)]);
}

#[test]
fn a_staged_slash_command_returns_to_the_box_when_the_target_changes() {
    let mut status = native_status();
    status
        .commands
        .push(crate::opencode_chat::types::CommandInfo { name: "review".into(), description: "Review code".into() });
    let (mut pane, port) = make_native_pane(status);
    pane.defer_checkpoint = true;
    let now = Instant::now();
    pane.text("/review main", now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(matches!(pane.pending_ops[0].kind, super::super::StagedOpKind::Slash { .. }));
    port.set_native_endpoint(claude_switch_core::config::Endpoint { name: "other".into(), ..Default::default() });
    pane.tag_staged_ops(1);
    pane.dispatch_staged_ops(1);
    assert_eq!(pane.composer.text(), "/review main");
    assert!(port.take_commands().is_empty());
}

#[test]
fn refused_shortcut_send_reports_a_send_failure() {
    use crate::opencode_chat::types::PromptText;
    let (mut pane, port) = make_native_pane(native_status());
    port.set_reject_sends(true);
    pane.stage_prompt_with_cleanup(PromptText::from("check"), false, super::super::composer::DraftCleanup::Keep);
    assert_eq!(pane.composer.limit_notice(), Some("Could not send right now — try again."));
}

#[test]
fn idle_offer_guards_the_button_and_send_now_but_allows_compact() {
    use super::super::OutgoingHit;
    use crate::opencode_chat::types::{Outgoing, SendState};
    use crate::opencode_chat_tab::ChatPane;
    let mut status = native_status();
    status.next_prompt = Some("Check the change".into());
    status.outgoing.push(Outgoing { id: "held".into(), text: "Held prompt".into(), state: SendState::Held });
    let (mut pane, port) = make_native_pane(status);
    let now = Instant::now();
    pane.set_idle_notice(Some("Continue here"));
    pane.composer.native_prefs.prompt_suggestions = true;
    draw_at(&mut pane, 1100, 640, true);
    pane.key(Some(&KeyName::Tab), Mods::default(), None, false, now);
    assert_eq!(pane.draft(), "Check the change");
    let scratch = crate::testing::Scratch::created("idle-file");
    let file = scratch.join("notes.txt");
    std::fs::write(&file, "notes").unwrap();
    pane.composer.attach_files(&[file]);
    let deadline = now + std::time::Duration::from_secs(10);
    while pane.unsaved_pictures() {
        pane.composer.collect_pictures();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    let before = ChatPane::draft(&pane).unwrap();
    assert!(before.prompt.full.contains("notes.txt"));
    draw_at(&mut pane, 1100, 640, true);
    let button = pane.composer.hit_rect(ToolbarHit::Send).unwrap();
    click(&mut pane, button);
    pane.activate_outgoing(OutgoingHit::SendNow("held".into()), now);
    assert!(port.take_commands().is_empty());
    assert_eq!(ChatPane::draft(&pane), Some(before));
    assert!(!pane.awaiting_checkpoint());
    pane.composer.clear_draft();
    pane.text("/compact", now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(matches!(port.take_commands().as_slice(), [Command::Compact { .. }]));
}

#[test]
fn automatic_summary_has_a_working_clock_but_handover_is_separate() {
    let mut status = native_status();
    status.native_writing = true;
    let (mut pane, _) = make_native_pane(status.clone());
    pane.drain();
    assert!(pane.working_label_for_test(Instant::now()).unwrap().starts_with("Compacting…"));
    status.native_handover_writing = true;
    let (mut pane, _) = make_native_pane(status);
    pane.drain();
    assert!(pane.working_label_for_test(Instant::now()).is_none());
}

/// A native chat's effort menu ends with Workflows, where a Claude tab's has Ultracode: checked
/// while the agent may start workflows by itself, and choosing it tells the session.
#[test]
fn the_native_effort_menu_turns_workflows_on_and_off_for_the_chat() {
    let open = |status: &Status| {
        let (mut pane, port) = make_native_pane(status.clone());
        draw_at(&mut pane, 1100, 640, true);
        let r = pane.composer.hit_rect(ToolbarHit::Effort).unwrap();
        let _ = pane.pointer_press(r.cx(), r.cy(), Button::Left, 1, Mods::default(), Instant::now());
        assert_eq!(pane.composer.picker_kind(), Some(PickerKind::Effort));
        draw_at(&mut pane, 1100, 640, true);
        (pane, port)
    };
    let mut status = native_status();
    // A status that says nothing of it (OpenCode's, or a native one before its session does).
    let (pane, _) = open(&status);
    let levels = pane.composer.picker_menu_items(0);
    assert_eq!(levels.len(), 5, "{levels:?}");
    assert!(!levels.iter().any(|(label, _)| *label == "Workflows"));
    for on in [false, true] {
        status.native_workflows = Some(on);
        let (mut pane, port) = open(&status);
        let items = pane.composer.picker_menu_items(0);
        assert_eq!(items[..5], levels[..], "the levels stay as they are");
        assert_eq!(items[5], ("Workflows", on));
        let (row, label) = pane.composer.picker_row(5);
        assert_eq!(label, "Workflows");
        let _ = pane.pointer_press(row.cx(), row.cy(), Button::Left, 1, Mods::default(), Instant::now());
        assert_eq!(port.take_commands(), [Command::Workflows(!on)], "it asks for the other state");
        assert_eq!(pane.composer.picker_kind(), None);
    }
    // A model without effort levels still has the switch.
    status.models[0].variants.clear();
    status.model.as_mut().unwrap().variant = None;
    let (pane, _) = open(&status);
    assert_eq!(pane.composer.picker_menu_items(0), [("No effort levels for this model", false), ("Workflows", true)]);
}
