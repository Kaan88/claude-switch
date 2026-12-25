//! For tests: native tabs on a given pane, and a pane that only keeps its text.

use std::time::Instant;

use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::host::{Button, KeyPress};
use mdshared_ui::keys::Mods;
use mdshared_ui::theme::Palette;

use super::{ChatPane, Drained, DrawCtx, InputOutcome};
use crate::native_chat_tab::{Live, NativeMode, NativeTab};
use crate::opencode_chat::types::{Attach, DraftText};
use crate::state::AppState;

#[derive(Default)]
pub(crate) struct StubPane {
    pub attach: Attach,
    pub draft: DraftText,
    pub running: bool,
    /// See [`ChatPane::background_running`].
    pub background: bool,
}

impl ChatPane for StubPane {
    fn draw(&mut self, p: &mut Painter, pal: &Palette, area: Rect, _ctx: DrawCtx) -> bool {
        p.fill(area, pal.page);
        false
    }
    fn key(&mut self, _now: Instant, _key: &KeyPress) -> InputOutcome {
        InputOutcome::handled(false)
    }
    fn paste(&mut self, _now: Instant, text: &str, _html: Option<&str>) -> InputOutcome {
        self.draft.prompt.full.push_str(text);
        InputOutcome { handled: true, redraw: true, save: true, ..Default::default() }
    }
    fn pointer_press(&mut self, _: Instant, _: f32, _: f32, _: Button, _: u32, _: Mods) -> InputOutcome {
        InputOutcome::handled(false)
    }
    fn pointer_move(&mut self, _: Instant, _: f32, _: f32, _: Mods) -> InputOutcome {
        InputOutcome::ignored()
    }
    fn pointer_release(&mut self, _: Instant, _: f32, _: f32, _: Button, _: Mods) -> InputOutcome {
        InputOutcome::ignored()
    }
    fn wheel(&mut self, _: Instant, _: f32, _: f32, _: f32, _: f32, _: bool) -> bool {
        true
    }
    fn focus(&mut self, _now: Instant, _focused: bool) -> bool {
        false
    }
    fn press_lost(&mut self) {}
    fn tick(&mut self, _now: Instant) -> InputOutcome {
        InputOutcome::ignored()
    }
    fn deadline(&self) -> Option<Instant> {
        None
    }
    fn drain(&mut self, _now: Instant) -> Drained {
        Drained::default()
    }
    fn title(&self) -> Option<&str> {
        None
    }
    fn draft(&self) -> Option<DraftText> {
        (!self.draft.is_empty()).then(|| self.draft.clone())
    }
    fn attach(&self) -> Attach {
        self.attach.clone()
    }
    fn running(&self) -> bool {
        self.running
    }
    fn background_running(&self) -> bool {
        self.background
    }
}

/// What a native tab in a test runs on.
pub(crate) fn native(session: &str) -> NativeTab {
    NativeTab {
        scheduled: None,
        session: session.into(),
        endpoint: "gw".into(),
        model: "test-model".into(),
        effort: None,
        mode: NativeMode::Ask,
        network: false,
    }
}

impl AppState {
    /// Opens and shows a native tab on `pane`, starting no agent.
    pub(crate) fn open_test_pane(&mut self, pane: Box<dyn ChatPane>) -> u64 {
        let attach = pane.attach();
        let session = attach.session.or(attach.planned_session).unwrap_or_else(crate::opencode_chat::new_session_id);
        let id = self.show_native_tab(attach.folder, pane, native(&session));
        self.native_lives.insert(id, Live::default());
        id
    }

    /// [`open_test_pane`](Self::open_test_pane) with a [`StubPane`] that holds this work.
    pub(crate) fn open_test_chat(&mut self, attach: Attach, draft: Option<DraftText>) -> u64 {
        self.open_test_pane(Box::new(StubPane { attach, draft: draft.unwrap_or_default(), ..Default::default() }))
    }
}
