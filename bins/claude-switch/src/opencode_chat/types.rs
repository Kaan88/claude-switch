//! What the parts of the OpenCode chat say to each other. Change this file only together with
//! every part that uses it.

use std::path::PathBuf;
use std::time::Instant;

use claude_switch_core::transcript::{Item, ItemId};
use serde_json::Value;

/// A model as OpenCode names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelRef {
    pub provider: String,
    pub id: String,
    pub variant: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelInfo {
    pub provider: String,
    pub id: String,
    pub name: String,
    pub variants: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentInfo {
    pub id: String,
    pub name: String,
}

/// What a tab starts its chat with, and what its saved row keeps.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attach {
    pub folder: PathBuf,
    /// None until the first message makes the session.
    pub session: Option<String>,
    pub project: Option<String>,
    /// Messages the server was never seen to take. Shown as [`SendState::Uncertain`] after a
    /// restart of Switch, never sent by themselves.
    pub unsent: Vec<Unsent>,
}

/// A message with the id it keeps for life.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unsent {
    pub id: String,
    pub text: String,
}

// ---- the window and a chat ----------------------------------------------------------------

/// The connection, as the pane shows it.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum LinkState {
    #[default]
    Connecting,
    /// No server runs. The pane offers to start one; nothing starts by itself.
    /// `why` explains a failed start or a malformed `service.json`, when known.
    NoServer {
        why: Option<String>,
    },
    Starting,
    Ready {
        version: String,
    },
    /// The connection was lost and is being tried again.
    Lost,
    /// A version or an answer this chat does not know: reading may work, sending is off.
    Unsupported {
        version: String,
        why: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum RunState {
    #[default]
    Idle,
    Running,
    /// Stop was pressed and not yet confirmed.
    Stopping,
    /// The server went away in the middle of a turn and the turn did not go on. The pane says so.
    Broken,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendState {
    Sending,
    /// The server has it and gives it to the model when the current step ends.
    Queued,
    /// The answer to the send was lost, and the id is in neither the messages nor the inbox (or
    /// that could not be asked yet). The user sends it again or takes it back.
    Uncertain,
    Failed(String),
}

/// A message of the user's that is not in the conversation yet; shown under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outgoing {
    pub id: String,
    pub text: String,
    pub state: SendState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Once,
    Always,
    Reject,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionAsk {
    pub id: String,
    /// The session that asks: this chat's, or a subagent's.
    pub session: String,
    pub subagent: Option<String>,
    pub action: String,
    /// What it wants to touch, whole: never shortened without saying so.
    pub resources: Vec<String>,
    /// What "Always" would allow from now on in this project. Empty: there is no Always.
    pub save: Vec<String>,
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub value: String,
    pub label: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldKind {
    Text,
    /// One of `options`, or with `custom` the user's own text.
    One {
        options: Vec<Choice>,
        custom: bool,
    },
    Many {
        options: Vec<Choice>,
        custom: bool,
    },
    YesNo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub key: String,
    pub title: String,
    pub description: String,
    pub required: bool,
    pub kind: FieldKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormAsk {
    pub id: String,
    pub session: String,
    pub subagent: Option<String>,
    pub title: String,
    /// None: a form this chat cannot show (other field types, conditions, sign-ins, secrets). The
    /// pane says so and offers the terminal.
    pub fields: Option<Vec<Field>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    Permission(PermissionAsk),
    Form(FormAsk),
}

impl Ask {
    pub fn id(&self) -> &str {
        match self {
            Ask::Permission(p) => &p.id,
            Ask::Form(f) => &f.id,
        }
    }
}

/// Everything the pane shows beside the conversation. Sent whole when any of it changes.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Status {
    pub link: LinkState,
    pub run: RunState,
    pub session: Option<String>,
    pub project: Option<String>,
    pub title: Option<String>,
    pub agent: Option<String>,
    pub model: Option<ModelRef>,
    pub agents: Vec<AgentInfo>,
    pub models: Vec<ModelInfo>,
    pub outgoing: Vec<Outgoing>,
    /// Oldest first; the pane shows the first and how many wait.
    pub asks: Vec<Ask>,
    /// Older messages can be loaded ([`Command::Earlier`]).
    pub has_earlier: bool,
    /// The conversation was read at least once (it may be empty).
    pub loaded: bool,
    /// One line for the user: what went wrong, or why something is off.
    pub notice: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Update {
    /// Changes to the conversation. With `reset`, everything shown before goes first. Ids stay the
    /// same for the same message part as long as there is no reset.
    Items {
        reset: bool,
        upsert: Vec<(ItemId, Item)>,
        remove: Vec<ItemId>,
    },
    Status(Box<Status>),
    /// The text of a message taken back or refused: it goes into the message box.
    PutBack(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Send(String),
    /// The user's own click on an uncertain or failed message: the same id and text once more.
    Resend(String),
    /// Takes a message back: an unsent one is dropped, a queued one cancelled on the server. Its
    /// text returns with [`Update::PutBack`].
    TakeBack(String),
    Stop,
    Earlier,
    Agent(String),
    Model(ModelRef),
    Permission {
        id: String,
        decision: Decision,
        /// Optional reason sent with `Decision::Reject` so OpenCode knows what to do instead.
        message: Option<String>,
    },
    /// `answer`: field key to a string, a list of strings or a boolean.
    FormReply {
        id: String,
        answer: serde_json::Map<String, Value>,
    },
    FormCancel {
        id: String,
    },
    /// The user asked for the server to be started.
    StartServer,
}

/// The window's end of a chat. Nothing here blocks; dropping it detaches the tab and leaves the
/// session running in OpenCode.
pub trait Port: Send {
    fn send(&self, command: Command);
    /// The updates since the last call, oldest first. The window is woken when there are some.
    fn drain(&self) -> Vec<Update>;
}

// ---- a chat's state and the connection ------------------------------------------------------

/// Requests of the server's API; `link` knows their paths. Sessions are named in each, as a
/// subagent's permission is answered on the subagent's session.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    CreateSession {
        id: String,
        folder: PathBuf,
        agent: Option<String>,
        model: Option<ModelRef>,
    },
    Session {
        session: String,
    },
    /// Newest first; `cursor` from the page before.
    Messages {
        session: String,
        cursor: Option<String>,
    },
    Message {
        session: String,
        id: String,
    },
    Inbox {
        session: String,
    },
    Active,
    /// `delivery` is left out (OpenCode's default, "steer").
    Prompt {
        session: String,
        id: String,
        text: String,
    },
    CancelInbox {
        session: String,
        id: String,
    },
    Interrupt {
        session: String,
    },
    Agents {
        folder: PathBuf,
    },
    Models {
        folder: PathBuf,
    },
    SetAgent {
        session: String,
        agent: String,
    },
    SetModel {
        session: String,
        model: ModelRef,
    },
    Permissions {
        session: String,
    },
    PermissionReply {
        session: String,
        id: String,
        decision: Decision,
        message: Option<String>,
    },
    Forms {
        session: String,
    },
    FormReply {
        session: String,
        id: String,
        answer: serde_json::Map<String, Value>,
    },
    FormCancel {
        session: String,
        id: String,
    },
    Children {
        parent: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestError {
    /// It never left this computer: it can be made again.
    NotSent,
    /// It may have reached the server; the answer did not come.
    Lost,
    /// The server said no: the HTTP status, OpenCode's `_tag` and its message (bounded).
    Refused { status: u16, tag: String, message: String },
    /// An answer that is too large or not what was expected.
    Unreadable(String),
}

/// What a chat's state hears.
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    /// The event stream is open and buffers from here on; snapshots asked for now miss nothing.
    /// `generation` rises with every connection.
    Connected {
        generation: u64,
        version: String,
    },
    Link(LinkState),
    /// One event of the stream, whole. The state picks what concerns it.
    Event {
        generation: u64,
        event: Value,
    },
    /// The answer to [`Effect::Call`] with this ticket: the JSON body (`Null` for an empty one).
    Reply {
        ticket: u64,
        result: Result<Value, RequestError>,
    },
    Command(Command),
    /// The time asked for with [`Effect::WakeAt`] came.
    Tick,
}

/// What a chat's state wants done, in this order.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Call { ticket: u64, request: Request },
    Update(Update),
    WakeAt(Instant),
    StartServer,
}

/// One chat's state. `now` is passed in, so tests need no clock.
pub trait Machine: Send {
    fn handle(&mut self, now: Instant, input: Input) -> Vec<Effect>;
}
