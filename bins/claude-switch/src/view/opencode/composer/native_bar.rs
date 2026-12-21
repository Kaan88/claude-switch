//! Native agent composer toolbar: uses Settings › Chat's configured chip slots, order and own
//! commands, shares Claude Chat's chip look (`view::chat::composer`), omits OpenCode's hidden
//! terminal control, and folds remaining chips into an overflow menu at narrow widths.

use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::menu::{Item, MarkedItem};
use mdshared_ui::submenu::{Cascade, MarkedNode};
use mdshared_ui::theme::Palette;

use crate::opencode_chat::types::{ModelRef, Status};
use crate::view::chat::Control;
use crate::view::chat::composer::{
    COMPACT_LABEL, EFFORT_CHIP_MAX, HANDOVER_LABEL, compact_model, draw_effort_pill, own_chip_fit, tokens,
};

use super::{
    CHIP_H, Composer, PILL_FONT, PickerChoice, PickerKind, SEND, STOP_SLOT, ToolbarHit, chip_width, pill_width,
};

const NATIVE_MODEL_MAX_W: f32 = 140.0;

/// Permission mode shown in a native tab's composer bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NativeMode {
    #[default]
    Ask,
    Edits,
    AllTools,
    Auto,
}

impl NativeMode {
    pub fn chip_label(self) -> &'static str {
        match self {
            Self::Ask => "Ask ▾",
            Self::Edits => "Edits allowed ▾",
            Self::AllTools => "All tools ▾",
            Self::Auto => "Auto ▾",
        }
    }

    pub fn menu_label(self) -> &'static str {
        match self {
            Self::Ask => "Ask before edits and tools",
            Self::Edits => "Allow edits in this folder",
            Self::AllTools => "Allow all tools in this folder",
            Self::Auto => "Auto mode",
        }
    }
}

/// Host preferences and live native tab state reflected in the native composer bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeComposerPrefs {
    pub chips: Vec<Control>,
    pub own_commands: Vec<String>,
    pub pins: Vec<String>,
    pub mode: NativeMode,
    pub auto_available: bool,
    pub prompt_suggestions: bool,
}

impl Default for NativeComposerPrefs {
    fn default() -> Self {
        Self {
            chips: crate::view::chat::composer::chips_of(&claude_switch_core::config::ChatPrefs::default()),
            own_commands: Vec::new(),
            pins: Vec::new(),
            mode: NativeMode::Ask,
            auto_available: claude_switch_agent::sandbox::available().is_ok(),
            prompt_suggestions: false,
        }
    }
}

/// A chip that did not fit on the narrow toolbar row and moved into the overflow menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum OverflowItem {
    Model,
    Effort,
    Context,
    Mode,
    Handover,
    Compact,
    Clear,
    Commands,
    Own(usize, String),
}

enum PlannedKind {
    State(ToolbarHit, bool),
    Effort(String),
    Pill(ToolbarHit, bool),
}

struct PlannedChip {
    label: String,
    width: f32,
    kind: PlannedKind,
    overflow: OverflowItem,
    is_own: bool,
}

pub(super) fn native_model_label(status: &Status, separate_effort: bool) -> String {
    let Some(cur) = &status.model else {
        return "Model ▾".into();
    };
    let raw = status
        .models
        .iter()
        .find(|m| m.provider == cur.provider && m.id == cur.id)
        .map(|m| if m.name.is_empty() { m.id.as_str() } else { m.name.as_str() })
        .unwrap_or(cur.id.as_str());
    let base = if raw.starts_with("claude-") || raw.starts_with("Demo ") { compact_model(raw) } else { raw.to_owned() };
    if separate_effort {
        format!("{base} ▾")
    } else {
        match &cur.variant {
            Some(v) if !v.is_empty() => format!("{base} · {v} ▾"),
            _ => format!("{base} ▾"),
        }
    }
}

pub(in crate::view::opencode) fn current_model_variants(status: &Status) -> &[String] {
    let Some(cur) = &status.model else {
        return &[];
    };
    status.models.iter().find(|m| m.provider == cur.provider && m.id == cur.id).map_or(&[], |m| m.variants.as_slice())
}

pub(super) fn native_effort_label(status: &Status) -> (String, String) {
    let variants = current_model_variants(status);
    let cur = status.model.as_ref().and_then(|m| m.variant.as_deref()).filter(|v| !v.is_empty());
    let level = match cur {
        Some(v) => v,
        None if variants.iter().any(|v| v == "high") => "high",
        None if !variants.is_empty() => "default",
        None => "—",
    };
    (format!("{level} ▾"), level.to_owned())
}

pub(super) fn native_context_label(status: &Status) -> String {
    match status.panels.context.tokens {
        Some(n) => format!("Context {}", tokens(n)),
        None => "Context —".into(),
    }
}

pub(super) fn build_effort_cascade(status: &Status, anchor: Rect) -> Cascade<PickerChoice> {
    let Some(cur) = &status.model else {
        let nodes = vec![MarkedNode::new(Item::new(PickerChoice::Empty, "No model selected").enabled(false))];
        return Cascade::new_marked(nodes, anchor).min_width(170.0).keys_cancel_wait(true);
    };
    let variants = current_model_variants(status);
    if variants.is_empty() {
        let nodes =
            vec![MarkedNode::new(Item::new(PickerChoice::Empty, "No effort levels for this model").enabled(false))];
        return Cascade::new_marked(nodes, anchor).min_width(210.0).keys_cancel_wait(true);
    }
    let cur_variant = cur.variant.as_deref().filter(|v| !v.is_empty());
    let mut nodes = Vec::with_capacity(variants.len() + 1);
    let default_ref = ModelRef { provider: cur.provider.clone(), id: cur.id.clone(), variant: None };
    nodes.push(MarkedNode::new(Item::new(PickerChoice::Model(default_ref), "Default").radio(cur_variant.is_none())));
    for v in variants {
        let v_ref = ModelRef { provider: cur.provider.clone(), id: cur.id.clone(), variant: Some(v.clone()) };
        nodes.push(MarkedNode::new(
            Item::new(PickerChoice::Model(v_ref), v.clone()).radio(cur_variant == Some(v.as_str())),
        ));
    }
    Cascade::new_marked(nodes, anchor).min_width(160.0).keys_cancel_wait(true)
}

pub(super) fn build_mode_cascade(prefs: &NativeComposerPrefs, anchor: Rect) -> Cascade<PickerChoice> {
    use crate::text_hint::TextHint as _;
    let mut nodes = vec![
        MarkedNode::new(
            Item::new(PickerChoice::Mode(NativeMode::Ask), NativeMode::Ask.menu_label())
                .radio(prefs.mode == NativeMode::Ask),
        ),
        MarkedNode::new(
            Item::new(PickerChoice::Mode(NativeMode::Edits), NativeMode::Edits.menu_label())
                .radio(prefs.mode == NativeMode::Edits),
        ),
        MarkedNode::new(
            Item::new(PickerChoice::Mode(NativeMode::AllTools), NativeMode::AllTools.menu_label())
                .text_hint("outside any sandbox")
                .radio(prefs.mode == NativeMode::AllTools),
        ),
    ];
    if prefs.auto_available || prefs.mode == NativeMode::Auto {
        nodes.push(MarkedNode::new(
            Item::new(PickerChoice::Mode(NativeMode::Auto), NativeMode::Auto.menu_label())
                .text_hint("sandboxed commands")
                .enabled(prefs.auto_available)
                .radio(prefs.mode == NativeMode::Auto),
        ));
    }
    Cascade::new_marked(nodes, anchor).min_width(250.0).keys_cancel_wait(true)
}

pub(super) fn build_overflow_cascade(
    items: &[OverflowItem],
    status: &Status,
    prefs: &NativeComposerPrefs,
    anchor: Rect,
) -> Cascade<PickerChoice> {
    let mut nodes = Vec::with_capacity(items.len());
    for item in items {
        let node = match item {
            OverflowItem::Model => MarkedNode::new(Item::new(
                PickerChoice::Overflow(item.clone()),
                format!("Model: {}", native_model_label(status, true).trim_end_matches(" ▾")),
            )),
            OverflowItem::Effort => {
                let (_, level) = native_effort_label(status);
                MarkedNode::new(Item::new(PickerChoice::Overflow(item.clone()), format!("Effort: {level}")))
            }
            OverflowItem::Context => {
                MarkedNode::new(Item::new(PickerChoice::Overflow(item.clone()), native_context_label(status)))
            }
            OverflowItem::Mode => {
                let children = build_mode_children(prefs);
                let label = format!("Mode: {}", prefs.mode.chip_label().trim_end_matches(" ▾"));
                let item: MarkedItem<PickerChoice> = Item::new(PickerChoice::Empty, label).into();
                MarkedNode::submenu(item, children)
            }
            OverflowItem::Handover => MarkedNode::new(Item::new(PickerChoice::Overflow(item.clone()), HANDOVER_LABEL)),
            OverflowItem::Compact => MarkedNode::new(Item::new(PickerChoice::Overflow(item.clone()), COMPACT_LABEL)),
            OverflowItem::Clear => MarkedNode::new(Item::new(PickerChoice::Overflow(item.clone()), "Clear")),
            OverflowItem::Commands => {
                MarkedNode::new(Item::new(PickerChoice::Overflow(item.clone()), "Commands (/ …)"))
            }
            OverflowItem::Own(_, line) => {
                MarkedNode::new(Item::new(PickerChoice::Overflow(item.clone()), line.clone()))
            }
        };
        nodes.push(node);
    }
    if nodes.is_empty() {
        nodes.push(MarkedNode::new(Item::new(PickerChoice::Empty, "No hidden controls").enabled(false)));
    }
    Cascade::new_marked(nodes, anchor).min_width(200.0).keys_cancel_wait(true)
}

fn build_mode_children(prefs: &NativeComposerPrefs) -> Vec<MarkedNode<PickerChoice>> {
    use crate::text_hint::TextHint as _;
    let mut nodes = vec![
        MarkedNode::new(
            Item::new(PickerChoice::Mode(NativeMode::Ask), NativeMode::Ask.menu_label())
                .radio(prefs.mode == NativeMode::Ask),
        ),
        MarkedNode::new(
            Item::new(PickerChoice::Mode(NativeMode::Edits), NativeMode::Edits.menu_label())
                .radio(prefs.mode == NativeMode::Edits),
        ),
        MarkedNode::new(
            Item::new(PickerChoice::Mode(NativeMode::AllTools), NativeMode::AllTools.menu_label())
                .text_hint("outside any sandbox")
                .radio(prefs.mode == NativeMode::AllTools),
        ),
    ];
    if prefs.auto_available || prefs.mode == NativeMode::Auto {
        nodes.push(MarkedNode::new(
            Item::new(PickerChoice::Mode(NativeMode::Auto), NativeMode::Auto.menu_label())
                .text_hint("sandboxed commands")
                .enabled(prefs.auto_available)
                .radio(prefs.mode == NativeMode::Auto),
        ));
    }
    nodes
}

impl Composer {
    fn plan_native_chips(&self, p: &mut Painter, status: &Status) -> Vec<PlannedChip> {
        let has_effort = self.native_prefs.chips.contains(&Control::Effort);
        let mut out = Vec::with_capacity(self.native_prefs.chips.len() + self.native_prefs.own_commands.len());
        for &control in &self.native_prefs.chips {
            let planned = match control {
                Control::Model => {
                    let label = native_model_label(status, has_effort);
                    let width = chip_width(p, &label, NATIVE_MODEL_MAX_W);
                    PlannedChip {
                        label,
                        width,
                        kind: PlannedKind::State(ToolbarHit::Model, self.picker_kind() == Some(PickerKind::Model)),
                        overflow: OverflowItem::Model,
                        is_own: false,
                    }
                }
                Control::Effort => {
                    let (label, level) = native_effort_label(status);
                    let width =
                        (p.measure(Face::Semibold, PILL_FONT, &label) + 36.0).ceil().clamp(68.0, EFFORT_CHIP_MAX);
                    PlannedChip {
                        label,
                        width,
                        kind: PlannedKind::Effort(level),
                        overflow: OverflowItem::Effort,
                        is_own: false,
                    }
                }
                Control::Context => {
                    let label = native_context_label(status);
                    let width = (p.measure(Face::Semibold, PILL_FONT, &label) + 16.0).ceil().max(64.0);
                    PlannedChip {
                        label,
                        width,
                        kind: PlannedKind::State(ToolbarHit::Context, false),
                        overflow: OverflowItem::Context,
                        is_own: false,
                    }
                }
                Control::Mode => {
                    let label = self.native_prefs.mode.chip_label().to_owned();
                    let width = (p.measure(Face::Semibold, PILL_FONT, &label) + 16.0).ceil().max(52.0);
                    PlannedChip {
                        label,
                        width,
                        kind: PlannedKind::State(ToolbarHit::Mode, self.picker_kind() == Some(PickerKind::Mode)),
                        overflow: OverflowItem::Mode,
                        is_own: false,
                    }
                }
                Control::Handover => PlannedChip {
                    label: HANDOVER_LABEL.to_owned(),
                    width: 64.0,
                    kind: PlannedKind::Pill(ToolbarHit::Handover, false),
                    overflow: OverflowItem::Handover,
                    is_own: false,
                },
                Control::Compact => PlannedChip {
                    label: COMPACT_LABEL.to_owned(),
                    width: 64.0,
                    kind: PlannedKind::Pill(ToolbarHit::Compact, status.compaction.is_active()),
                    overflow: OverflowItem::Compact,
                    is_own: false,
                },
                Control::Clear => PlannedChip {
                    label: "Clear".to_owned(),
                    width: 44.0,
                    kind: PlannedKind::Pill(ToolbarHit::Clear, false),
                    overflow: OverflowItem::Clear,
                    is_own: false,
                },
                Control::Commands => {
                    let width = pill_width(p, "/ …");
                    PlannedChip {
                        label: "/ …".to_owned(),
                        width,
                        kind: PlannedKind::Pill(
                            ToolbarHit::Commands,
                            self.slash.is_open() || self.picker_kind() == Some(PickerKind::Sessions),
                        ),
                        overflow: OverflowItem::Commands,
                        is_own: false,
                    }
                }
                _ => continue,
            };
            out.push(planned);
        }
        for (i, line) in self.native_prefs.own_commands.iter().enumerate() {
            if line.is_empty() {
                continue;
            }
            if let Some((label, width)) = own_chip_fit(p, line) {
                out.push(PlannedChip {
                    label: label.to_owned(),
                    width,
                    kind: PlannedKind::Pill(ToolbarHit::Own(i), false),
                    overflow: OverflowItem::Own(i, line.clone()),
                    is_own: true,
                });
            }
        }
        out
    }

    pub(super) fn native_right_width(&self, p: &mut Painter, panel_room: bool) -> (f32, f32, f32) {
        let attach_w = pill_width(p, "Attach…");
        let details_w = if panel_room { pill_width(p, "Details") } else { 0.0 };
        let right_w =
            attach_w + 4.0 + if details_w > 0.0 { details_w + 4.0 } else { 0.0 } + STOP_SLOT + 4.0 + SEND + 1.0;
        (attach_w, details_w, right_w)
    }

    pub(super) fn measure_native_stacked(
        &self,
        p: &mut Painter,
        inner_w: f32,
        status: &Status,
        panel_room: bool,
    ) -> bool {
        let chips = self.plan_native_chips(p, status);
        let builtin_count = chips.iter().filter(|c| !c.is_own).count();
        let left_w: f32 = if builtin_count == 0 {
            0.0
        } else {
            chips.iter().filter(|c| !c.is_own).map(|c| c.width).sum::<f32>()
                + 4.0 * builtin_count.saturating_sub(1) as f32
                + 1.0
        };
        let (_, _, right_w) = self.native_right_width(p, panel_room);
        inner_w < left_w + right_w + 8.0
    }

    pub(super) fn draw_native_toolbar(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        status: &Status,
        panel_room: bool,
        panel_open: bool,
    ) {
        let r = self.layout.toolbar;
        let mut x = r.x + 1.0;
        let top = r.y + (SEND - CHIP_H) / 2.0;

        let (attach_w, details_w, right_w) = self.native_right_width(p, panel_room);
        let left_limit = if self.layout.stacked { r.right() - 1.0 } else { (r.right() - right_w).max(x) };
        let chips = self.plan_native_chips(p, status);

        let all_builtin_w: f32 = {
            let builtins: Vec<f32> = chips.iter().filter(|c| !c.is_own).map(|c| c.width).collect();
            if builtins.is_empty() { 0.0 } else { builtins.iter().sum::<f32>() + 4.0 * (builtins.len() - 1) as f32 }
        };
        let all_w: f32 = if chips.is_empty() {
            0.0
        } else {
            chips.iter().map(|c| c.width).sum::<f32>() + 4.0 * (chips.len() - 1) as f32
        };

        let more_w = pill_width(p, "···");
        let need_overflow =
            x + all_builtin_w > left_limit + 0.5 || (self.layout.stacked && x + all_w > left_limit + 0.5);
        let draw_limit = if need_overflow { (left_limit - more_w - 4.0).max(x) } else { left_limit };

        self.overflow_items.clear();
        let mut overflowing = false;
        for chip in chips {
            if overflowing {
                self.overflow_items.push(chip.overflow);
                continue;
            }
            if x + chip.width <= draw_limit + 0.5 {
                let rect = Rect::new(x, top, chip.width, CHIP_H);
                self.draw_planned_chip(p, pal, rect, &chip);
                x += chip.width + 4.0;
            } else if x == r.x + 1.0 && !chip.is_own && draw_limit - x >= 44.0 {
                let w = (draw_limit - x).max(0.0);
                let rect = Rect::new(x, top, w, CHIP_H);
                self.draw_planned_chip(p, pal, rect, &chip);
                x += w + 4.0;
            } else if !chip.is_own || self.layout.stacked {
                overflowing = true;
                self.overflow_items.push(chip.overflow);
            }
        }
        if !self.overflow_items.is_empty() && x + more_w <= left_limit + 1.0 {
            let more_r = Rect::new(x, top, more_w, CHIP_H);
            let picked = self.picker_kind() == Some(PickerKind::Overflow);
            self.draw_toolbar_pill(p, pal, more_r, "···", ToolbarHit::Overflow, picked, false);
        }

        self.draw_native_send_row(p, pal, status, r, attach_w, details_w, panel_open);
    }

    fn draw_planned_chip(&mut self, p: &mut Painter, pal: &Palette, rect: Rect, chip: &PlannedChip) {
        match &chip.kind {
            PlannedKind::State(hit, picked) => {
                self.draw_toolbar_pill(p, pal, rect, &chip.label, *hit, *picked, true);
            }
            PlannedKind::Effort(level) => {
                let hit = ToolbarHit::Effort;
                let picked = self.picker_kind() == Some(PickerKind::Effort);
                draw_effort_pill(p, pal, rect, &chip.label, level, self.hover == Some(hit), picked, false);
                self.hits.push((rect, hit));
            }
            PlannedKind::Pill(hit, picked) => {
                self.draw_toolbar_pill(p, pal, rect, &chip.label, *hit, *picked, false);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_toolbar_pill(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        r: Rect,
        label: &str,
        hit: ToolbarHit,
        picked: bool,
        state: bool,
    ) {
        let hot = self.hover == Some(hit);
        let fill = if hot {
            pal.hover
        } else if picked {
            pal.on
        } else if state {
            pal.field
        } else {
            pal.page
        };
        let ink = if picked { pal.accent } else { pal.text };
        p.rbox(r, if state { 5.0 } else { 12.0 }, fill);
        let tw = p.measure(Face::Semibold, PILL_FONT, label);
        if tw <= r.w - 10.0 {
            p.text_center(Face::Semibold, PILL_FONT, r, label, ink);
        } else {
            p.text(Face::Semibold, PILL_FONT, r.x + 6.0, r.cy(), label, ink, (r.w - 12.0).max(0.0));
        }
        self.hits.push((r, hit));
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_native_send_row(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        status: &Status,
        r: Rect,
        attach_w: f32,
        details_w: f32,
        panel_open: bool,
    ) {
        let row_y = r.y + if self.layout.stacked { SEND - 2.0 } else { 0.0 };
        let rsend = Rect::new(r.right() - SEND - 1.0, row_y, SEND, SEND);
        let pill_y = row_y + (SEND - CHIP_H) / 2.0;

        let running = matches!(
            status.run,
            crate::opencode_chat::types::RunState::Running | crate::opencode_chat::types::RunState::Stopping
        ) || status.panels.children.iter().any(|c| c.state.active());
        let stopping = status.run == crate::opencode_chat::types::RunState::Stopping;
        let has_text = !self.pictures.is_empty() || self.saved_draft().has_content();
        let link_ready = matches!(status.link, crate::opencode_chat::types::LinkState::Ready { .. });

        // The round button is always Send; while a turn runs Stop stands in its own slot beside
        // it whether the draft is empty or not, so Send never becomes Stop under the pointer.
        let can_send = link_ready && has_text && !status.session_sync_pending;
        self.draw_send(p, pal, rsend, can_send);
        if running {
            let stop_r = Rect::new(rsend.x - STOP_SLOT - 3.0, pill_y, CHIP_H, CHIP_H);
            self.draw_small_stop(p, pal, stop_r, !stopping);
        }

        let mut right_x = rsend.x - STOP_SLOT - 4.0;
        if details_w > 0.0 && right_x - details_w >= r.x {
            right_x -= details_w;
            let details_r = Rect::new(right_x, pill_y, details_w, CHIP_H);
            let hot = self.hover == Some(ToolbarHit::Details);
            let fill = if hot {
                pal.hover
            } else if panel_open {
                pal.on
            } else {
                pal.bar
            };
            let ink = if panel_open { pal.accent } else { pal.text };
            p.rbox(details_r, 12.0, fill);
            p.text_center(Face::Semibold, PILL_FONT, details_r, "Details", ink);
            self.hits.push((details_r, ToolbarHit::Details));
            right_x -= 4.0;
        }
        if attach_w > 0.0 && right_x - attach_w >= r.x {
            right_x -= attach_w;
            self.draw_panel_pill(p, pal, Rect::new(right_x, pill_y, attach_w, CHIP_H), "Attach…", ToolbarHit::Attach);
        }
    }
}
