//! A subagent's page: the worker page's facts, buttons, usage and result, from what the chat knows
//! of it. Its conversation, with the box to message it, stays one press away.

use mdshared_ui::gfx::{Face, Painter, Rect, Wrap};
use mdshared_ui::theme::Palette;

use super::{PAD, buttons, fact_line, usage_view};
use crate::dialogs::{Dialog, Pending};
use crate::opencode_chat::panels::{AgentView, ChildState, ChildWork};
use crate::state::{AppState, Target};

/// The subagent shown in place of a worker job, and how far its page is scrolled.
pub(crate) struct AgentPage {
    pub(crate) tab: u64,
    pub(crate) id: String,
    full: bool,
    facts: Scroll,
    text: Scroll,
}

#[derive(Default)]
struct Scroll {
    area: Rect,
    offset: f32,
    max: f32,
}

impl Scroll {
    fn wheel(&mut self, x: f32, y: f32, dy: f32) -> bool {
        let before = self.offset;
        if self.area.contains(x, y) {
            self.offset = (self.offset - dy).clamp(0., self.max);
        }
        self.offset != before
    }

    /// The content's height is known only once it is drawn.
    fn end(&mut self, p: &mut Painter, pal: &Palette, height: f32) {
        self.max = (height - self.area.h).max(0.);
        self.offset = self.offset.min(self.max);
        if let Some((track, thumb)) = mdshared_ui::scroll::scrollbar(self.area, height, self.area.h, self.offset) {
            mdshared_ui::scroll::draw_scrollbar(p, pal, track, thumb, false);
        }
    }
}

impl AgentPage {
    pub(super) fn wheel(&mut self, x: f32, y: f32, dy: f32) -> bool {
        self.text.wheel(x, y, dy) || self.facts.wheel(x, y, dy)
    }
}

impl AppState {
    pub(crate) fn open_agent_details(&mut self, tab: u64, id: String, full: bool) {
        if self.tabs.active != Some(tab) {
            return;
        }
        self.tab_pointer_lost(Some(tab));
        self.workers.message.focused = false;
        self.workers.agent = Some(AgentPage { tab, id, full, facts: Scroll::default(), text: Scroll::default() });
        self.tabs.other_jobs = None;
        self.tabs.worker_details = true;
    }

    /// The tab whose subagent the page shows, while it is shown.
    pub(crate) fn agent_page_tab(&self) -> Option<u64> {
        self.workers.agent.as_ref().filter(|_| self.tabs.worker_details).map(|page| page.tab)
    }

    fn agent_view(&self) -> Option<AgentView> {
        let page = self.workers.agent.as_ref()?;
        self.tabs.get(page.tab)?.opencode_chat.as_ref()?.agent_view(&page.id)
    }

    /// Its time goes on while it works.
    pub(super) fn agent_page_ticks(&self) -> bool {
        self.agent_view().is_some_and(|view| view.child.state.active())
    }

    pub(super) fn agent_activate(&mut self, t: Target) {
        let Some(page) = &mut self.workers.agent else { return };
        let (tab, id) = (page.tab, page.id.clone());
        match t {
            Target::WorkerBack => self.tabs.back_from_workers(),
            Target::WorkerResult => page.full = !page.full,
            Target::WorkerCall | Target::AgentTranscript | Target::AgentMessage => {
                let Some(pane) = self.tabs.get_mut(tab).and_then(|t| t.opencode_chat.as_mut()) else { return };
                let left = if t == Target::WorkerCall {
                    pane.show_agent_call(&id)
                } else {
                    pane.open_agent(&id, t == Target::AgentMessage)
                };
                if left {
                    self.tabs.worker_details = false;
                }
            }
            Target::WorkerCancel => {
                let Some(view) = self.agent_view().filter(AgentView::controllable) else { return };
                self.dialog = Some(Dialog::Confirm {
                    title: "Stop this subagent?".into(),
                    text: format!("Ends \"{}\". What it already changed stays.", title(&view)),
                    ok: "Stop agent".into(),
                    then: Pending::StopAgent { tab, id, started: view.child.started },
                });
            }
            _ => {}
        }
    }

    pub(crate) fn stop_agent(&mut self, tab: u64, id: &str, started: i64) {
        if let Some(pane) = self.tabs.get_mut(tab).and_then(|t| t.opencode_chat.as_mut()) {
            pane.stop_agent(id, started);
        }
    }
}

fn title(view: &AgentView) -> String {
    let first = view.child.title.trim().lines().next().unwrap_or("").trim();
    if first.is_empty() { view.child.name.clone() } else { first.to_owned() }
}

/// What the subagent used, only where a count was reported.
fn usage_rows(work: &ChildWork) -> Vec<(&'static str, [String; 1])> {
    let Some(u) = &work.usage else { return Vec::new() };
    let count = usage_view::count;
    let mut rows = vec![("Requests", [u.calls.max(1).to_string()])];
    // Without a report on the cache all that is known is the whole input.
    match u.cache_read {
        Some(read) => {
            rows.push(("Fresh input", [count(u.input.saturating_sub(read))]));
            rows.push(("Cached", [count(read)]));
        }
        None => rows.push(("Input", [count(u.input)])),
    }
    rows.push(("Output", [count(u.output)]));
    if let Some(thinking) = u.reasoning {
        rows.push(("Reasoning", [count(thinking)]));
    }
    rows.push(("Total", [count(u.input.saturating_add(u.output))]));
    if let Some(nanos) = work.cost_nanos {
        rows.push(("Cost", [format!("~${:.4}", nanos as f64 / 1e9)]));
    }
    rows
}

fn heading(view: &AgentView) -> &'static str {
    match (view.child.work.result.is_some(), view.child.state) {
        (true, ChildState::Failed | ChildState::Stopped) => "Why it ended",
        (true, _) => "Result",
        _ => "Latest text",
    }
}

/// Draws the page into `area`, under the Back button.
pub(super) fn draw(st: &mut AppState, p: &mut Painter, pal: &Palette, area: Rect, wide: bool, facts_w: f32) {
    let Some(view) = st.agent_view() else {
        let text = "This subagent is no longer in the chat.";
        p.text(Face::Ui, 13., area.x + PAD, area.y + 40., text, pal.muted, area.w - 2. * PAD);
        return;
    };
    let whole = view.child.work.result.clone().or_else(|| view.child.work.text.clone());
    if wide {
        let main = Rect::new(area.x, area.y, area.w - facts_w, area.h);
        p.fill(main, pal.page);
        let (x, w) = (main.x + PAD, (main.w - 2. * PAD).max(40.));
        p.text(Face::Semibold, 17., x, main.y + 24., &title(&view), pal.text, w);
        p.text(Face::Semibold, 13., x, main.y + 60., heading(&view), pal.text, w);
        let body = Rect::new(main.x, main.y + 76., main.w, (main.h - 88.).max(0.));
        let clip = p.clip(body);
        let page = st.workers.agent.as_mut().expect("the page is shown");
        page.text.area = body;
        let height = match &whole {
            Some(text) => {
                let y = body.y - page.text.offset;
                p.paragraph_wrapped(Face::Ui, 13., x, y, w, text, pal.text, Wrap::Words) + 12.
            }
            None => {
                let text = "Not kept here. Open the transcript to read what it wrote.";
                p.text(Face::Ui, 13., x, body.y + 10., text, pal.muted, w);
                0.
            }
        };
        page.text.end(p, pal, height);
        p.restore(clip);
        p.fill(Rect::new(main.right() - p.px(), main.y, p.px(), main.h), pal.line);
    }
    let side = if wide { Rect::new(area.right() - facts_w, area.y, facts_w, area.h) } else { area };
    draw_facts(st, p, pal, side, &view, whole.as_deref().filter(|_| !wide));
}

/// The facts column; with `inline`, the text goes under them.
fn draw_facts(st: &mut AppState, p: &mut Painter, pal: &Palette, area: Rect, view: &AgentView, inline: Option<&str>) {
    p.fill(area, pal.page);
    let clip = p.clip(area);
    let first_hit = st.hits.len();
    let page = st.workers.agent.as_mut().expect("the page is shown");
    page.facts.area = area;
    if inline.is_some() {
        page.text.area = Rect::default();
    }
    let (offset, full) = (page.facts.offset, page.full);
    let (x, w) = (area.x + PAD, (area.w - 2. * PAD).max(40.));
    let mut y = area.y + 22. - offset;
    y += p.paragraph_wrapped(Face::Semibold, 18., x, y, w, &title(view), pal.text, Wrap::Words) + 4.;
    p.text(Face::Ui, 12., x, y + 8., &format!("Subagent · {}", view.child.name), pal.muted, w);
    y += 26.;
    for (label, value) in &view.facts {
        let ink = if *label == "Status" && view.child.state.active() { pal.accent } else { pal.text };
        y += fact_line(p, pal, x, y, w, label, value, ink);
    }
    y += 12.;
    let long = inline.is_some_and(|text| text.chars().count() > 320 || text.lines().count() > 4);
    let mut row = vec![(Target::AgentTranscript, "Open transcript")];
    if view.call {
        row.push((Target::WorkerCall, "Show call"));
    }
    if long && view.child.work.result.is_some() {
        row.push((Target::WorkerResult, if full { "Less" } else { "Full result" }));
    }
    if view.controllable() {
        row.push((Target::AgentMessage, "Message"));
        row.push((Target::WorkerCancel, "Stop agent…"));
    }
    y = buttons(st, p, pal, x, y, w, &row) + 22.;
    let rows = usage_rows(&view.child.work);
    if !rows.is_empty() {
        p.fill(Rect::new(x, y - 8., w, p.px()), pal.line);
        y += usage_view::table(p, pal, x, y, w, ["This run"], rows);
        let note = "Counted since its latest start in this window.";
        y += p.paragraph_wrapped(Face::Ui, 12., x, y + 4., w, note, pal.muted, Wrap::Words) + 22.;
    }
    if let Some(text) = inline {
        p.fill(Rect::new(x, y - 8., w, p.px()), pal.line);
        p.text(Face::Semibold, 13., x, y + 10., heading(view), pal.text, w);
        y += 26.;
        let start;
        // The latest text is its end already, and there is no button for more of it.
        let shown = if full || !long || view.child.work.result.is_none() {
            text
        } else {
            start = text.lines().take(4).collect::<Vec<_>>().join("\n").chars().take(320).collect::<String>() + "…";
            &start
        };
        y += p.paragraph_wrapped(Face::Ui, 13., x, y, w, shown, pal.text, Wrap::Words) + 16.;
    }
    let height = y + offset - area.y;
    for (r, _) in &mut st.hits[first_hit..] {
        let bottom = r.bottom().min(area.bottom());
        r.y = r.y.max(area.y);
        r.h = (bottom - r.y).max(0.);
    }
    st.workers.agent.as_mut().expect("the page is shown").facts.end(p, pal, height);
    p.restore(clip);
}
