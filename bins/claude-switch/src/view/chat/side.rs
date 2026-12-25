//! Details rows are a read-only projection of the current pane's transcript.
mod extra;
mod paint;
pub(in crate::view) mod workflows;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use claude_switch_core::transcript::{Item, ItemId, ItemKind, ToolCard, ToolState};

use super::super::Pane;
use super::super::links::{self, Files, NamedFile};
use super::super::model::Model;
use super::super::scroll::{Press, Scrollbar, Visibility};
use super::Side;

pub(in crate::view) use extra::worker_job;
pub(in crate::view) use paint::Frame;
pub(in crate::view) use workflows::agent_header;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    tab: u64,
    generation: u64,
    revision: u64,
    side: Side,
    index: usize,
    part: Part,
    /// A workflow run's row (its launching result): the target names the run, not an index.
    flow: Option<ItemId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Context,
    Servers,
    Expand,
    Open,
    Edit(usize),
    Full,
    Follow,
    Stop,
    End,
    Cancel,
    /// The tool call a background item began with, in the conversation.
    Call,
    /// A section's head in Chat's panel: fold or unfold it.
    Fold,
    /// A worker job's row: its output in Details.
    Workers,
    /// An agent of a workflow run, by a hash of its id: its transcript.
    WfAgent(u64),
    /// A failed or stopped workflow run: Claude Code's `/workflows`, where `p` resumes it.
    Resume,
}

impl Hit {
    fn new(model: &Model, tab: u64, side: Side, index: usize, part: Part) -> Self {
        // An agent's row is stable while the roster is; an MCP task's (past the agents) moves with
        // every new order of the tasks, which `revision` follows (review of 2026-12-01, F51).
        let agent_row = side == Side::Agents && part == Part::Open && index < model.agents.len();
        let revision = if agent_row { model.agent_roster } else { model.revision };
        Self { tab, generation: model.generation, revision, side, index, part, flow: None }
    }

    /// A workflow run's target: the run and what part of it. Nothing about the list's order is in
    /// it, so it survives runs starting and ending (F51).
    fn flow(model: &Model, tab: u64, side: Side, at: ItemId, part: Part) -> Self {
        Self { tab, generation: model.generation, revision: 0, side, index: 0, part, flow: Some(at) }
    }

    fn current(self, model: &Model) -> bool {
        match self.flow {
            Some(at) => {
                self == Self::flow(model, self.tab, self.side, at, self.part)
                    && model.workflows.iter().any(|run| run.at == at)
            }
            None => self == Self::new(model, self.tab, self.side, self.index, self.part),
        }
    }

    /// The page the target belongs to: in Chat's panel every section has its own.
    pub(in crate::view::chat) fn side(&self) -> Side {
        self.side
    }

    pub(in crate::view::chat) fn tab(&self) -> u64 {
        self.tab
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Context,
    Servers,
    Task(usize, String),
    File(FileKey),
    Shell(ItemId),
    Mcp(String),
    /// A workflow run, by its run id.
    Workflow(String),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum FileKey {
    Local(PathBuf),
    Unavailable(String),
}

struct Change {
    id: ItemId,
    label: String,
    /// From a turn a rewind replaced: not in the conversation, so there is no row to go to.
    rewound: bool,
}

struct ChangedFile {
    key: FileKey,
    path: String,
    file: Option<NamedFile>,
    edits: Vec<Change>,
    /// Every edit is from a turn a rewind replaced.
    rewound: bool,
    /// Lines added and removed by its edits, as the calls counted them.
    added: usize,
    removed: usize,
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Expand(Key),
    Preview(NamedFile),
    DefaultApp(NamedFile),
    Jump(ItemId),
    AgentTranscript(String),
    Output(super::super::outputs::Destination),
    ShellFollow(ItemId),
    ShellFull(ItemId),
    ShellStop(ItemId),
    ConfirmStop(ItemId, String),
    CancelStop,
    McpResult(String),
    /// The workers bridge's job, by its id, shown in Details.
    WorkerJob(String),
    /// Fold or unfold a section of Chat's panel.
    Fold(Side),
    /// A command of Claude Code that opens a panel in the terminal.
    Command(&'static str),
}

#[derive(Default)]
pub(in crate::view) struct Details {
    pub(super) claude: bool,
    pub(super) servers: Option<std::sync::Arc<[(String, String)]>>,
    generation: Option<u64>,
    files_revision: Option<u64>,
    confirm_shell: Option<(ItemId, String)>,
    files: Vec<ChangedFile>,
    expanded: BTreeSet<Key>,
    /// Claude Code's own panels can be opened from here: Chat over a terminal.
    pub(in crate::view) panels: bool,
    /// The sections of Chat's panel that are folded.
    folded: BTreeSet<Side>,
    pub(in crate::view) offset: f32,
    max: f32,
    scrollbar: Option<Scrollbar>,
    grab: Option<f32>,
    pub(in crate::view) visibility: Visibility,
    reveal: Option<Key>,
    message: Option<&'static str>,
    frozen: BTreeMap<ItemId, Option<Vec<String>>>,
    agent_cards: Option<paint::AgentCards>,
    pub(in crate::view) visible_agent_timer: bool,
    pub(in crate::view) visible_shells: Vec<ItemId>,
    /// The workflow runs shown expanded: the worker reads their agents.
    pub(in crate::view) visible_workflows: Vec<String>,
}

impl Details {
    /// A run's row open, as a press on its arrow does (for the pictures).
    #[cfg(test)]
    pub(in crate::view) fn expand_workflow(&mut self, model: &Model, run_id: &str) {
        self.generation = Some(model.generation);
        self.expanded.insert(Key::Workflow(run_id.into()));
    }

    pub fn reset_scroll(&mut self) {
        self.hide_scrollbar();
        self.offset = 0.0;
        self.reveal = None;
        self.message = None;
        self.visible_agent_timer = false;
        self.visible_shells.clear();
        self.visible_workflows.clear();
    }

    pub fn wheel(&mut self, dy: f32) {
        self.offset = (self.offset - dy).clamp(0.0, self.max);
    }

    /// Whether an open row matches, without building a key (this runs for every card on every frame).
    fn is_open(&self, matches: impl Fn(&Key) -> bool) -> bool {
        self.expanded.iter().any(matches)
    }

    fn workflow_open(&self, run_id: &str) -> bool {
        self.is_open(|k| matches!(k, Key::Workflow(id) if id == run_id))
    }

    pub(in crate::view) fn hide_scrollbar(&mut self) {
        self.scrollbar = None;
        self.grab = None;
        self.visibility = Visibility::default();
    }

    pub(in crate::view) fn scroll_press(&mut self, x: f32, y: f32) -> bool {
        let Some(bar) = self.scrollbar.filter(|bar| bar.track.contains(x, y)) else { return false };
        match bar.press(y, self.offset) {
            Press::Thumb(fraction) => self.grab = Some(fraction),
            Press::Page(offset) => self.offset = offset,
        }
        true
    }

    pub(super) fn drag_to(&mut self, y: f32) -> Option<bool> {
        let offset = self.scrollbar?.drag(y, self.grab?);
        Some(std::mem::replace(&mut self.offset, offset) != offset)
    }

    pub(super) fn end_drag(&mut self, point: Option<(f32, f32)>) -> bool {
        if let Some((_, y)) = point {
            self.drag_to(y);
        }
        self.grab.take().is_some()
    }

    fn refresh(&mut self, model: &Model, cwd: &Path, side: Side) {
        if self.generation != Some(model.generation) {
            // A new transcript (a followed session) starts with fresh lists; the sections the
            // user folded stay folded, and the panel is still where it was.
            let folded = std::mem::take(&mut self.folded);
            *self = Self { generation: Some(model.generation), folded, panels: self.panels, ..Self::default() };
        }
        if side == Side::Files && self.files_revision != Some(model.revision) {
            self.files = changed_files(model, cwd);
            self.files_revision = Some(model.revision);
        }
    }

    /// Everything Chat's panel lists, whichever section is asked for.
    /// How many changed files the Files list holds, when it was read for this transcript.
    pub(in crate::view) fn file_count(&self, model: &Model) -> Option<usize> {
        (self.generation == Some(model.generation) && self.files_revision == Some(model.revision))
            .then_some(self.files.len())
    }

    pub(in crate::view) fn refresh_all(&mut self, model: &Model, cwd: &Path) {
        self.refresh(model, cwd, Side::Files);
    }

    /// Whether the panel, which the user neither opened nor closed, opens: it has a section to
    /// show. The lists the model keeps answer at once; the transcript is scanned for changed files
    /// only while nothing else would open it and none was found yet (a file once changed stays
    /// changed for the session).
    pub(in crate::view) fn wants_panel(&mut self, model: &Model, cwd: &Path) -> bool {
        if self.generation != Some(model.generation) {
            *self = Self { generation: Some(model.generation), ..Self::default() };
        }
        let listed = !model.tasks.is_empty()
            || !model.agents.is_empty()
            || !model.shells.is_empty()
            || !model.mcp_tasks.is_empty()
            || !model.workflows.is_empty()
            || !model.output_list.is_empty();
        if listed || !self.files.is_empty() {
            return true;
        }
        self.refresh_all(model, cwd);
        !self.files.is_empty()
    }

    /// The first tab that has something to list, for a panel the user has not chosen a tab in.
    pub(in crate::view) fn first_side(&self, model: &Model) -> Option<Side> {
        [
            (Side::Tasks, model.tasks.len()),
            (Side::Agents, model.agents.len() + model.mcp_tasks.len() + model.workflows.len()),
            (Side::Shells, model.shells.len()),
            (Side::Files, self.files.len()),
            (Side::Outputs, model.output_list.len()),
        ]
        .into_iter()
        .find_map(|(side, count)| (count > 0).then_some(side))
    }

    /// Chat's panel has a section to show: tasks, something in the background, a changed file
    /// or an output. Call after [`Details::refresh_all`].
    #[cfg(test)]
    pub(in crate::view) fn has_sections(&self, model: &Model) -> bool {
        !model.tasks.is_empty()
            || !model.agents.is_empty()
            || !model.shells.is_empty()
            || !model.mcp_tasks.is_empty()
            || !model.workflows.is_empty()
            || !self.files.is_empty()
            || !model.output_list.is_empty()
    }

    /// The tooltip of an agent's row: its state and where that was read, or why nothing tells.
    pub(in crate::view) fn tip(model: &Model, hit: Hit) -> Option<String> {
        if hit.side != Side::Agents || !hit.current(model) {
            return None;
        }
        if let Some(at) = hit.flow {
            return match hit.part {
                Part::WfAgent(hash) => Self::workflow_tip(model, at, hash),
                Part::Resume => Some(workflows::RESUME_TIP.into()),
                Part::Expand => {
                    let run = model.workflows.iter().find(|run| run.at == at)?;
                    Some(workflows::run_state(model, run).why(run).into())
                }
                _ => None,
            };
        }
        if !(hit.part == Part::Open || hit.part == Part::Expand && hit.index >= model.agents.len()) {
            return None;
        }
        let status = if let Some(agent) = model.agents.get(hit.index) {
            model.agent_status(agent)
        } else {
            let task = model.mcp_tasks.get(hit.index - model.agents.len())?;
            crate::view::agent_card::mcp_status(task, model.mcp_running(task))
        };
        Some(format!("{}. {}", status.word, status.why))
    }

    fn action(&self, model: &Model, tab: u64, side: Side, hit: Hit) -> Option<Action> {
        if hit.tab != tab || hit.side != side || !hit.current(model) || self.generation != Some(model.generation) {
            return None;
        }
        let i = hit.index;
        if let Some(at) = hit.flow {
            return self.workflow_action(model, at, hit.part);
        }
        match (side, hit.part) {
            (_, Part::Context) => Some(Action::Expand(Key::Context)),
            (_, Part::Servers) => Some(Action::Expand(Key::Servers)),
            (_, Part::Fold) => Some(Action::Fold(side)),
            (Side::Tasks, Part::Expand) => Some(Action::Expand(task_key(i, &model.tasks.get(i)?.content))),
            (Side::Tasks, Part::Open) => model.tasks.get(i).and(plan_update(model)).map(Action::Jump),
            // MCP indices follow agent indices regardless of the cards' display order.
            (Side::Agents, part) if i >= model.agents.len() => {
                self.mcp_action(model.mcp_tasks.get(i - model.agents.len())?, part)
            }
            (Side::Agents, Part::Open) => {
                let agent = model.agents.get(i)?;
                (model.agent.as_deref() != Some(agent.id.as_str())).then(|| Action::AgentTranscript(agent.id.clone()))
            }
            (Side::Files, part) if self.files_revision == Some(model.revision) => {
                let file = self.files.get(i)?;
                match part {
                    Part::Expand => Some(Action::Expand(Key::File(file.key.clone()))),
                    Part::Open => open_action(file.file.as_ref()?),
                    Part::Edit(j) if self.expanded.contains(&Key::File(file.key.clone())) => {
                        Some(Action::Jump(file.edits.get(j).filter(|edit| !edit.rewound)?.id))
                    }
                    _ => None,
                }
            }
            (Side::Shells | Side::Outputs, _) => self.extra_action(model, side, i, hit.part),
            _ => None,
        }
    }

    fn toggle(&mut self, key: Key) {
        self.reveal = if self.expanded.remove(&key) {
            None
        } else {
            self.expanded.insert(key.clone());
            Some(key)
        };
    }
}

pub(in crate::view) enum Activated {
    None,
    Focus,
    Stop(ItemId),
    /// Show this bridge job in Details.
    Workers(String),
    /// Run this command of Claude Code.
    Command(&'static str),
}

/// Shared for the Chat rail and the Session view's Details pages.
pub(in crate::view) fn activate(pane: &mut Pane, tab: u64, side: Side, hit: Hit) -> Activated {
    let chat = &mut pane.chat;
    if pane.ui.overlay_open() || (chat.enabled && (chat.side_hidden || chat.layout.side.w <= 0.0)) {
        return Activated::None;
    }
    chat.details.activate(&mut pane.ui, &mut pane.model, tab, side, hit)
}

impl Details {
    pub(in crate::view) fn activate(
        &mut self,
        ui: &mut crate::view::ui::Ui,
        model: &mut Model,
        tab: u64,
        side: Side,
        hit: Hit,
    ) -> Activated {
        let Some(action) = self.action(model, tab, side, hit) else { return Activated::None };
        self.message = None;
        match action {
            Action::Fold(side) => {
                if !self.folded.remove(&side) {
                    self.folded.insert(side);
                }
            }
            Action::Expand(key) => self.toggle(key),
            Action::Preview(file) => {
                // The viewer says so when the file is gone: the disk is not asked here.
                ui.open_markdown(file, model);
                return Activated::Focus;
            }
            Action::DefaultApp(file) => {
                model.open_file(&file, false);
            }
            Action::Jump(id) => {
                if !ui.jump_to_tool(model, id) {
                    self.message = Some("This edit is no longer in the loaded conversation.");
                }
            }
            Action::AgentTranscript(id) => ui.open_agent(&id, model),
            Action::Output(output) => {
                ui.open_output(output, model);
                return Activated::Focus;
            }
            Action::ShellFollow(id) => {
                if self.frozen.remove(&id).is_none() {
                    self.frozen.insert(id, model.shell_tails.get(&id).cloned().flatten());
                }
            }
            Action::ShellFull(id) => {
                if extra::open_full(ui, model, id) {
                    return Activated::Focus;
                }
            }
            Action::ConfirmStop(id, shell) => self.confirm_shell = Some((id, shell)),
            Action::CancelStop => self.confirm_shell = None,
            Action::ShellStop(id) => {
                self.confirm_shell = None;
                return Activated::Stop(id);
            }
            Action::McpResult(id) => {
                if extra::open_result(ui, model, &id) {
                    return Activated::Focus;
                }
            }
            Action::WorkerJob(job) => return Activated::Workers(job),
            Action::Command(line) => return Activated::Command(line),
        }
        Activated::None
    }
}
/// The newest plan or native task update in the loaded conversation: where the task list was
/// last set.
fn plan_update(model: &Model) -> Option<ItemId> {
    model.items.iter().rev().find_map(|(&id, item)| {
        matches!(&item.kind, ItemKind::Tool { name, .. } if matches!(name.as_str(), "TodoWrite" | "mcp__ccd_turn__update_plan" | "TaskCreate" | "TaskUpdate"))
            .then_some(id)
    })
}

fn open_action(file: &NamedFile) -> Option<Action> {
    if file.markdown() {
        Some(Action::Preview(file.clone()))
    } else if file.supports_default_app() {
        Some(Action::DefaultApp(file.clone()))
    } else {
        None
    }
}

fn task_key(index: usize, content: &str) -> Key {
    Key::Task(index, content.to_owned())
}

/// The files the session wrote or edited, newest first. Writes of turns a rewind replaced stay
/// (their changes may still be on disk: "Restore conversation" keeps the code, and the transcript
/// does not say whether the code was restored), marked "from a rewound turn".
fn changed_files(model: &Model, cwd: &Path) -> Vec<ChangedFile> {
    let mut writes: Vec<(ItemId, &Item, Option<&Files>, bool)> =
        model.items.iter().map(|(&id, item)| (id, item, model.files.get(&id), false)).collect();
    writes.extend(model.replaced.iter().map(|(id, item, files)| (*id, item, Some(files), true)));
    writes.sort_by_key(|(id, ..)| std::cmp::Reverse(*id));
    let mut indices = BTreeMap::new();
    let mut files: Vec<ChangedFile> = Vec::new();
    for (id, item, named, rewound) in writes {
        let ItemKind::Tool { name, file_path: Some(path), state: ToolState::Ok, card, .. } = &item.kind else {
            continue;
        };
        if !matches!(name.as_str(), "Write" | "Edit") {
            continue;
        }
        let key = links::transcript_path(path, cwd).map_or_else(|| FileKey::Unavailable(path.clone()), FileKey::Local);
        let index = *indices.entry(key.clone()).or_insert_with(|| {
            files.push(ChangedFile {
                key,
                path: path.clone(),
                file: None,
                edits: vec![],
                rewound: true,
                added: 0,
                removed: 0,
            });
            files.len() - 1
        });
        let entry = &mut files[index];
        if entry.file.is_none() {
            entry.file = named.and_then(|paths| paths.get(path)).cloned();
        }
        let mut label = name.to_string();
        if let Some(time) = item.timestamp.as_deref().and_then(crate::local_clock::time_of_day) {
            label.push_str(&format!(" · {time}"));
        }
        if let Some(ToolCard::Edit { added, removed, .. }) = card {
            label.push_str(&format!("  +{added} −{removed}"));
            entry.added += added;
            entry.removed += removed;
        }
        if rewound {
            label.push_str(&format!(" · {REWOUND}"));
        }
        entry.rewound &= rewound;
        entry.edits.push(Change { id, label, rewound });
    }
    files
}

/// The mark of a write from a turn a rewind replaced.
const REWOUND: &str = "from a rewound turn";

#[cfg(test)]
pub(in crate::view) mod tests;
#[cfg(test)]
pub(in crate::view) mod workflow_tests;
