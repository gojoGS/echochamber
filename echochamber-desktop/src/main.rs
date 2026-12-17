use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;

use echo_sdk::client::EchochamberClient;
use opencode_sdk::{
    AgentInfo, CommandInfo, ContentKind, FileSystemEntry, FileSystemKind, MessageContent,
    MessageKind, ModelInfo, ModelRef, OpencodeClient, Project, PromptAgentAttachment,
    PromptFileAttachment, PromptMention, PromptSkillAttachment, ProviderInfo, ReferenceInfo,
    Session, SessionCommandInput, SessionContextUsage, SessionMessage, SessionPromptInput,
    SkillInfo,
};
use rune::tok::{self, Theme};
use rune::{
    Align, AppSpec, Color, ColorScheme, Cx, Cycle, El, Family, GrowthSpec, Icon, Image, ImageCache,
    Key, KeyEvent, Keybind, Live, LoopSpec, Mods, PointerPress, PopupItem, PopupMenu,
    PopupMenuRequest, ScrollSpec, Side, Span, SurfaceFit, TextEdit, TextStyle, Transition, Tx,
    Waker, auto_grow, col, el, icon, row, text, text_input,
};
use rune_kit::syntax::{Highlighter, Syntax, SyntaxTheme, lang_for_path};
use serde_json::Value;

const HOST: &str = "127.0.0.1";
const PORT: u16 = 4096;
const WORKERS: usize = 3;
/// How often the sidebar re-reads the server, in seconds.
const REFRESH_SECS: f64 = 2.0;
const DEFAULT_FONT_ID: &str = "__default__";
const DEFAULT_THEME_ID: &str = "__builtin__";
const MIN_TEXT_SIZE: f32 = 8.0;
const MAX_TEXT_SIZE: f32 = 32.0;
const BUILTIN_THEMES_JSON: &str = include_str!("builtin_themes.json");
const RUNNING_DOT_BLINK: Cycle = Cycle {
    period: 1.4,
    phase: 0.0,
    stops: &[
        (0.0, 1.0),
        (0.25, 0.65),
        (0.5, 0.22),
        (0.75, 0.65),
        (1.0, 1.0),
    ],
    still: 1.0,
    fps: 12.0,
};

const FOCUS_OUTLINE_BLINK: Cycle = Cycle {
    period: 1.6,
    phase: 0.0,
    stops: &[(0.0, 1.0), (0.5, 0.3), (1.0, 1.0)],
    still: 1.0,
    fps: 24.0,
};

static ICON_GEAR: Icon = Icon {
    name: "echochamber-gear",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6Z"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 0 1 0 2.83 2 2 0 0 1-2.83 0l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-2 2 2 2 0 0 1-2-2v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 0 1-2.83 0 2 2 0 0 1 0-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1-2-2 2 2 0 0 1 2-2h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 0 1 0-2.83 2 2 0 0 1 2.83 0l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 2-2 2 2 0 0 1 2 2v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 0 1 2.83 0 2 2 0 0 1 0 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 2 2 2 2 0 0 1-2 2h-.09a1.65 1.65 0 0 0-1.51 1Z"/></g>"#,
};

static ICON_PERSON: Icon = Icon {
    name: "echochamber-person",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 21v-2a4 4 0 0 0-4-4H8a4 4 0 0 0-4 4v2"/><circle cx="12" cy="7" r="4"/></g>"#,
};

static ICON_BOT: Icon = Icon {
    name: "echochamber-bot",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="4" y="8" width="16" height="12" rx="2"/><path d="M12 8V4H8"/><path d="M2 14h2"/><path d="M20 14h2"/><path d="M9 13v2"/><path d="M15 13v2"/></g>"#,
};

static ICON_THINKING: Icon = Icon {
    name: "echochamber-thinking",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M15 14c.2-1 .7-1.7 1.5-2.5 1-.9 1.5-2.2 1.5-3.5A6 6 0 0 0 6 8c0 1 .2 2.2 1.5 3.5.7.7 1.3 1.5 1.5 2.5"/><path d="M9 18h6"/><path d="M10 22h4"/></g>"#,
};

static ICON_TOOL: Icon = Icon {
    name: "echochamber-tool",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-2.83-2.83l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z"/></g>"#,
};

static ICON_READ: Icon = Icon {
    name: "echochamber-read",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M2 12s3-7 10-7 10 7 10 7-3 7-10 7-10-7-10-7Z"/><circle cx="12" cy="12" r="3"/></g>"#,
};

static ICON_WRITE: Icon = Icon {
    name: "echochamber-write",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M17 3a2.85 2.83 0 1 1 4 4L7.5 20.5 2 22l1.5-5.5Z"/><path d="m15 5 4 4"/></g>"#,
};

static ICON_CHEVRON_LEFT: Icon = Icon {
    name: "echochamber-chevron-left",
    view: 24.0,
    body: r#"<path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" d="m15 18-6-6 6-6"/>"#,
};

static ICON_CHEVRON_RIGHT: Icon = Icon {
    name: "echochamber-chevron-right",
    view: 24.0,
    body: r#"<path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" d="m9 18 6-6-6-6"/>"#,
};

static ICON_ARROW_RIGHT: Icon = Icon {
    name: "echochamber-arrow-right",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M5 12h14"/><path d="m13 6 6 6-6 6"/></g>"#,
};

static ICON_CLOSE: Icon = Icon {
    name: "echochamber-close",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></g>"#,
};

static ICON_STAR: Icon = Icon {
    name: "echochamber-star",
    view: 24.0,
    body: r#"<path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" d="m12 2.75 2.85 5.78 6.38.93-4.62 4.5 1.09 6.35L12 17.32l-5.7 2.99 1.09-6.35-4.62-4.5 6.38-.93Z"/>"#,
};

static ICON_STAR_FILLED: Icon = Icon {
    name: "echochamber-star-filled",
    view: 24.0,
    body: r#"<path fill="currentColor" stroke="currentColor" stroke-width="1.5" stroke-linejoin="round" d="m12 2.75 2.85 5.78 6.38.93-4.62 4.5 1.09 6.35L12 17.32l-5.7 2.99 1.09-6.35-4.62-4.5 6.38-.93Z"/>"#,
};

static ICON_PICTURE: Icon = Icon {
    name: "echochamber-picture",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="18" height="18" x="3" y="3" rx="2" ry="2"/><circle cx="9" cy="9" r="2"/><path d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21"/></g>"#,
};

static ICON_INFO: Icon = Icon {
    name: "echochamber-info",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="M12 16v-4"/><path d="M12 8h.01"/></g>"#,
};

static ICON_SKILL: Icon = Icon {
    name: "echochamber-skill",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M4 19.5A2.5 2.5 0 0 1 6.5 17H20"/><path d="M6.5 2H20v20H6.5A2.5 2.5 0 0 1 4 19.5v-15A2.5 2.5 0 0 1 6.5 2z"/></g>"#,
};

static ICON_SHELL: Icon = Icon {
    name: "echochamber-shell",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m4 17 6-6-6-6"/><path d="M12 19h8"/></g>"#,
};

static ICON_COMPACTION: Icon = Icon {
    name: "echochamber-compaction",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m12 2 9 5-9 5-9-5 9-5Z"/><path d="m3 12 9 5 9-5"/><path d="m3 17 9 5 9-5"/></g>"#,
};

static ICON_CHECK: Icon = Icon {
    name: "echochamber-check",
    view: 24.0,
    body: r#"<path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" d="M20 6 9 17l-5-5"/>"#,
};

static ICON_WARNING: Icon = Icon {
    name: "echochamber-warning",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M10.3 3.6 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.6a2 2 0 0 0-3.4 0Z"/><path d="M12 9v4"/><path d="M12 17h.01"/></g>"#,
};

static ICON_CPU: Icon = Icon {
    name: "echochamber-cpu",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="4" y="4" width="16" height="16" rx="2"/><rect x="9" y="9" width="6" height="6"/><path d="M9 2v2"/><path d="M15 2v2"/><path d="M9 20v2"/><path d="M15 20v2"/><path d="M20 9h2"/><path d="M20 14h2"/><path d="M2 9h2"/><path d="M2 14h2"/></g>"#,
};

static ICON_FOLDER: Icon = Icon {
    name: "echochamber-folder",
    view: 24.0,
    body: r#"<path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/>"#,
};

const IMAGE_THUMB_W: f32 = 112.0;
const IMAGE_THUMB_H: f32 = 80.0;
const MEDIA_TILE_W: f32 = 148.0;
const MEDIA_TILE_H: f32 = 108.0;
const IMAGE_SCALE: f32 = 2.0;
const IMAGE_FULL_BOX: [f32; 2] = [1400.0, 1000.0];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AgentStepKind {
    Thinking,
    ToolCall,
    Read,
    Write,
    Skill,
    Shell,
    Compaction,
}

impl AgentStepKind {
    fn icon(self) -> &'static Icon {
        match self {
            Self::Thinking => &ICON_THINKING,
            Self::ToolCall => &ICON_TOOL,
            Self::Read => &ICON_READ,
            Self::Write => &ICON_WRITE,
            Self::Skill => &ICON_SKILL,
            Self::Shell => &ICON_SHELL,
            Self::Compaction => &ICON_COMPACTION,
        }
    }

    fn color(self, dark: bool) -> Color {
        let lightness = if dark { 0.79 } else { 0.54 };
        match self {
            Self::Thinking => rune::oklch(lightness, 0.09, 300.0),
            Self::ToolCall => rune::oklch(lightness, 0.09, 240.0),
            Self::Read => rune::oklch(lightness, 0.09, 160.0),
            Self::Write => rune::oklch(lightness, 0.11, 45.0),
            Self::Skill => rune::oklch(lightness, 0.10, 285.0),
            Self::Shell => rune::oklch(lightness, 0.09, 205.0),
            Self::Compaction => rune::oklch(lightness, 0.10, 75.0),
        }
    }
}

fn error_color(dark: bool) -> Color {
    rune::oklch(if dark { 0.72 } else { 0.55 }, 0.17, 25.0)
}

fn warning_color(dark: bool) -> Color {
    rune::oklch(if dark { 0.80 } else { 0.62 }, 0.13, 75.0)
}

fn tool_step_kind(name: &str) -> AgentStepKind {
    match name {
        "read" => AgentStepKind::Read,
        "write" | "edit" | "patch" | "apply_patch" => AgentStepKind::Write,
        _ => AgentStepKind::ToolCall,
    }
}

fn part_step_kind(part: &MessageContent) -> AgentStepKind {
    match part.kind {
        ContentKind::Reasoning => AgentStepKind::Thinking,
        ContentKind::Tool => {
            let name = part.extra.get("name").and_then(Value::as_str).unwrap_or("tool");
            tool_step_kind(name)
        }
        _ => AgentStepKind::ToolCall,
    }
}

fn group_step_kind(parts: &[&MessageContent]) -> AgentStepKind {
    let mut kind = None;
    for part in parts {
        let next = part_step_kind(part);
        match kind {
            None => kind = Some(next),
            Some(current) if current != next => return AgentStepKind::ToolCall,
            Some(_) => {}
        }
    }
    kind.unwrap_or(AgentStepKind::ToolCall)
}

#[derive(Clone, Debug, PartialEq)]
enum Request {
    Running,
    Projects,
    ProjectSessions {
        project_id: String,
        directory: String,
    },
    Session(String),
    Messages(String),
    ContextUsage(String),
    ViewSession {
        session: String,
        idle: f64,
    },
    Prompt {
        session: String,
        input: SessionPromptInput,
    },
    Command {
        session: String,
        input: SessionCommandInput,
    },
    AutocompleteCatalog {
        directory: Option<String>,
    },
    AutocompleteFiles {
        directory: Option<String>,
        query: String,
    },
    SessionOptions {
        directory: Option<String>,
    },
    SwitchAgent {
        session: String,
        agent: String,
    },
    SwitchModel {
        session: String,
        model: ModelRef,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AutocompleteMode {
    Mention,
    Command,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AutocompleteTrigger {
    mode: AutocompleteMode,
    start: usize,
    end: usize,
    query: String,
}

#[derive(Default)]
struct AutocompleteState {
    trigger: Option<AutocompleteTrigger>,
    dismissed: Option<(String, usize)>,
    selected: usize,
    last_text: String,
    last_focus: usize,
    last_directory: Option<String>,
    catalog_key: Option<String>,
    catalog_attempted_key: Option<String>,
    commands: Vec<CommandInfo>,
    agents: Vec<AgentInfo>,
    skills: Vec<SkillInfo>,
    references: Vec<ReferenceInfo>,
    files_key: Option<(String, String)>,
    files_attempted_key: Option<(String, String)>,
    files_pending: bool,
    files_failed: bool,
    files: Vec<FileSystemEntry>,
}

impl AutocompleteState {
    fn close_popup(&mut self) {
        self.trigger = None;
        self.selected = 0;
        self.files_key = None;
        self.files_attempted_key = None;
        self.files_pending = false;
        self.files_failed = false;
        self.files.clear();
        self.catalog_attempted_key = None;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ComposerMentionKind {
    File { uri: String, name: String },
    Agent { name: String },
    Skill { id: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MentionKey {
    File(String),
    Agent(String),
    Skill(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ComposerMention {
    kind: ComposerMentionKind,
    token: String,
    start: usize,
    end: usize,
}

impl ComposerMention {
    fn key(&self) -> MentionKey {
        match &self.kind {
            ComposerMentionKind::File { uri, .. } => MentionKey::File(uri.clone()),
            ComposerMentionKind::Agent { name } => MentionKey::Agent(name.clone()),
            ComposerMentionKind::Skill { id } => MentionKey::Skill(id.clone()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AutocompleteCandidateKind {
    Command,
    Skill,
    Agent,
    Reference,
    File { directory: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AutocompleteCandidate {
    kind: AutocompleteCandidateKind,
    display: String,
    detail: String,
    token: String,
    name: String,
    uri: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct ProjectSession {
    session: Session,
    latest_user: Option<f64>,
}

#[derive(Clone, Copy, Debug)]
struct PartRef {
    message: usize,
    part: usize,
}

#[derive(Clone, Debug)]
enum ConversationRowKind {
    User {
        message: usize,
    },
    AssistantText {
        message: usize,
        part: usize,
    },
    AssistantOther {
        message: usize,
        part: usize,
    },
    Group {
        parts: Vec<PartRef>,
        label: String,
    },
    Images {
        keys: Vec<String>,
    },
    Synthetic {
        message: usize,
    },
    System {
        message: usize,
    },
    Skill {
        message: usize,
    },
    Shell {
        message: usize,
    },
    AgentSwitched {
        message: usize,
    },
    ModelSwitched {
        message: usize,
    },
    LocationSwitched {
        message: usize,
    },
    Compaction {
        message: usize,
    },
    Idle {
        message: usize,
    },
    Other {
        message: usize,
    },
}

#[derive(Clone, Debug)]
struct ConversationRow {
    key: String,
    kind: ConversationRowKind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MarkdownMode {
    #[default]
    Highlight,
    Render,
}

impl MarkdownMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Highlight => "highlight",
            Self::Render => "render",
        }
    }

    fn from_value(value: Option<&Value>) -> Self {
        match value.and_then(Value::as_str).map(str::trim) {
            Some(value) if value.eq_ignore_ascii_case("render") => Self::Render,
            _ => Self::Highlight,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShortcutAction {
    SendMessage,
    FocusConversation,
    FocusComposer,
    ScrollHalfDown,
    ScrollHalfUp,
    ScrollBottom,
    ScrollTop,
    NextMessage,
    PreviousMessage,
    FirstMessage,
    LastMessage,
    ExpandMessage,
    CollapseMessage,
    CopyMessage,
    InspectMessage,
    QuoteMessage,
}

impl ShortcutAction {
    const ALL: [Self; 16] = [
        Self::SendMessage,
        Self::FocusConversation,
        Self::FocusComposer,
        Self::ScrollHalfDown,
        Self::ScrollHalfUp,
        Self::ScrollBottom,
        Self::ScrollTop,
        Self::NextMessage,
        Self::PreviousMessage,
        Self::FirstMessage,
        Self::LastMessage,
        Self::ExpandMessage,
        Self::CollapseMessage,
        Self::CopyMessage,
        Self::InspectMessage,
        Self::QuoteMessage,
    ];
    const COUNT: usize = Self::ALL.len();

    fn index(self) -> usize {
        match self {
            Self::SendMessage => 0,
            Self::FocusConversation => 1,
            Self::FocusComposer => 2,
            Self::ScrollHalfDown => 3,
            Self::ScrollHalfUp => 4,
            Self::ScrollBottom => 5,
            Self::ScrollTop => 6,
            Self::NextMessage => 7,
            Self::PreviousMessage => 8,
            Self::FirstMessage => 9,
            Self::LastMessage => 10,
            Self::ExpandMessage => 11,
            Self::CollapseMessage => 12,
            Self::CopyMessage => 13,
            Self::InspectMessage => 14,
            Self::QuoteMessage => 15,
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::SendMessage => "send_message",
            Self::FocusConversation => "focus_conversation",
            Self::FocusComposer => "focus_composer",
            Self::ScrollHalfDown => "scroll_half_down",
            Self::ScrollHalfUp => "scroll_half_up",
            Self::ScrollBottom => "scroll_bottom",
            Self::ScrollTop => "scroll_top",
            Self::NextMessage => "next_message",
            Self::PreviousMessage => "previous_message",
            Self::FirstMessage => "first_message",
            Self::LastMessage => "last_message",
            Self::ExpandMessage => "expand_message",
            Self::CollapseMessage => "collapse_message",
            Self::CopyMessage => "copy_message",
            Self::InspectMessage => "inspect_message",
            Self::QuoteMessage => "quote_message",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::SendMessage => "Send message",
            Self::FocusConversation => "Focus conversation",
            Self::FocusComposer => "Focus composer",
            Self::ScrollHalfDown => "Scroll down half screen",
            Self::ScrollHalfUp => "Scroll up half screen",
            Self::ScrollBottom => "Scroll to bottom",
            Self::ScrollTop => "Scroll to top",
            Self::NextMessage => "Next message",
            Self::PreviousMessage => "Previous message",
            Self::FirstMessage => "First message",
            Self::LastMessage => "Last message",
            Self::ExpandMessage => "Open message",
            Self::CollapseMessage => "Close message",
            Self::CopyMessage => "Copy focused message",
            Self::InspectMessage => "Open message in text editor",
            Self::QuoteMessage => "Quote in composer",
        }
    }

    fn default_spec(self) -> &'static str {
        match self {
            Self::SendMessage => "ctrl+enter",
            Self::FocusConversation => "alt+c",
            Self::FocusComposer => "alt+e",
            Self::ScrollHalfDown => "ctrl+d",
            Self::ScrollHalfUp => "ctrl+u",
            Self::ScrollBottom => "ctrl+b",
            Self::ScrollTop => "ctrl+t",
            Self::NextMessage => "alt+down",
            Self::PreviousMessage => "alt+up",
            Self::FirstMessage => "alt+f",
            Self::LastMessage => "alt+l",
            Self::ExpandMessage => "alt+right",
            Self::CollapseMessage => "alt+left",
            Self::CopyMessage => "ctrl+c",
            Self::InspectMessage => "ctrl+i",
            Self::QuoteMessage => "alt+q",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Shortcuts {
    specs: [String; ShortcutAction::COUNT],
}

impl Default for Shortcuts {
    fn default() -> Self {
        Self {
            specs: std::array::from_fn(|index| {
                ShortcutAction::ALL[index].default_spec().to_owned()
            }),
        }
    }
}

impl Shortcuts {
    fn spec(&self, action: ShortcutAction) -> &str {
        &self.specs[action.index()]
    }

    fn set(&mut self, action: ShortcutAction, spec: String) {
        self.specs[action.index()] = spec;
    }

    fn from_value(value: Option<&Value>) -> Self {
        let mut shortcuts = Self::default();
        let Some(map) = value.and_then(Value::as_object) else {
            return shortcuts;
        };
        for action in ShortcutAction::ALL {
            if let Some(spec) = map.get(action.id()).and_then(Value::as_str) {
                shortcuts.set(action, spec.trim().to_owned());
            }
        }
        shortcuts
    }

    fn to_value(&self) -> Value {
        let mut map = serde_json::Map::new();
        for action in ShortcutAction::ALL {
            map.insert(
                action.id().to_owned(),
                Value::String(self.spec(action).to_owned()),
            );
        }
        Value::Object(map)
    }
}

fn compile_shortcuts(shortcuts: &Shortcuts) -> [Option<Keybind>; ShortcutAction::COUNT] {
    std::array::from_fn(|index| {
        let action = ShortcutAction::ALL[index];
        shortcuts
            .spec(action)
            .parse::<Keybind>()
            .ok()
            .filter(|binding| !binding.chords().is_empty())
    })
}

#[derive(Clone, Debug, PartialEq)]
struct AppSettings {
    ui_size: f32,
    conversation_size: f32,
    composer_size: f32,
    dark: bool,
    markdown: MarkdownMode,
    theme_id: Option<String>,
    theme_file: Option<PathBuf>,
    ui_font: Option<String>,
    composer_font: Option<String>,
    conversation_font: Option<String>,
    mono_font: Option<String>,
    shortcuts: Shortcuts,
    pinned_projects: Vec<String>,
    favorite_models: Vec<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            ui_size: 13.0,
            conversation_size: 13.0,
            composer_size: 13.0,
            dark: true,
            markdown: MarkdownMode::Highlight,
            theme_id: None,
            theme_file: None,
            ui_font: None,
            composer_font: None,
            conversation_font: None,
            mono_font: None,
            shortcuts: Shortcuts::default(),
            pinned_projects: Vec::new(),
            favorite_models: Vec::new(),
        }
    }
}

fn clamp_text_size(value: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(MIN_TEXT_SIZE, MAX_TEXT_SIZE)
    } else {
        fallback
    }
}

#[cfg(test)]
thread_local! {
    /// Test-only config root override so headless tests never read or write the real user config.
    static TEST_CONFIG_HOME: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

fn config_home() -> PathBuf {
    #[cfg(test)]
    if let Some(home) = TEST_CONFIG_HOME.with(|slot| slot.borrow().clone()) {
        return home;
    }
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn app_config_dir() -> PathBuf {
    config_home().join("echochamber")
}

fn settings_path() -> PathBuf {
    app_config_dir().join("settings.json")
}

fn theme_dirs() -> Vec<PathBuf> {
    vec![
        app_config_dir().join("themes"),
        config_home().join("opencode").join("themes"),
    ]
}

fn settings_from_value(v: &Value) -> AppSettings {
    let defaults = AppSettings::default();
    let size = |key: &str, fallback: f32| {
        v.get(key)
            .and_then(Value::as_f64)
            .map(|value| clamp_text_size(value as f32, fallback))
            .unwrap_or(fallback)
    };
    let font = |key: &str| {
        v.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    };
    AppSettings {
        ui_size: size("ui_size", defaults.ui_size),
        conversation_size: size("conversation_size", defaults.conversation_size),
        composer_size: size("composer_size", defaults.composer_size),
        dark: v.get("dark").and_then(Value::as_bool).unwrap_or(defaults.dark),
        markdown: MarkdownMode::from_value(v.get("markdown")),
        theme_id: v
            .get("theme_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned),
        theme_file: v
            .get("theme_file")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from),
        ui_font: font("ui_font"),
        composer_font: font("composer_font"),
        conversation_font: font("conversation_font"),
        mono_font: font("mono_font"),
        shortcuts: Shortcuts::from_value(v.get("shortcuts")),
        pinned_projects: v
            .get("pinned_projects")
            .and_then(Value::as_array)
            .map(|items| {
                let mut seen = HashSet::new();
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .filter(|id| seen.insert((*id).to_owned()))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        favorite_models: v
            .get("favorite_models")
            .and_then(Value::as_array)
            .map(|items| {
                let mut seen = HashSet::new();
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .filter(|id| seen.insert((*id).to_owned()))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn settings_to_value(s: &AppSettings) -> Value {
    serde_json::json!({
        "ui_size": s.ui_size,
        "conversation_size": s.conversation_size,
        "composer_size": s.composer_size,
        "dark": s.dark,
        "markdown": s.markdown.as_str(),
        "theme_id": s.theme_id,
        "theme_file": s.theme_file.as_ref().map(|path| path.to_string_lossy().into_owned()),
        "ui_font": s.ui_font,
        "composer_font": s.composer_font,
        "conversation_font": s.conversation_font,
        "mono_font": s.mono_font,
        "shortcuts": s.shortcuts.to_value(),
        "pinned_projects": s.pinned_projects,
        "favorite_models": s.favorite_models,
    })
}

fn load_settings() -> AppSettings {
    let Ok(text) = fs::read_to_string(settings_path()) else {
        return AppSettings::default();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return AppSettings::default();
    };
    settings_from_value(&value)
}

fn save_settings(settings: &AppSettings) -> Result<(), String> {
    let path = settings_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("Could not create settings directory: {error}"))?;
    }
    let text = serde_json::to_string_pretty(&settings_to_value(settings))
        .map_err(|error| format!("Could not serialize settings: {error}"))?;
    fs::write(&path, text).map_err(|error| format!("Could not save settings: {error}"))
}

#[derive(Clone, Debug)]
struct ThemeFile {
    path: PathBuf,
    label: String,
}

fn discover_theme_files() -> Vec<ThemeFile> {
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    let mut labels: HashMap<String, usize> = HashMap::new();
    for dir in theme_dirs() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.is_file()
                    && path
                        .extension()
                        .and_then(|extension| extension.to_str())
                        .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
            })
            .collect();
        paths.sort();
        for path in paths {
            if !seen.insert(path.clone()) {
                continue;
            }
            let base = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("theme");
            let count = labels.entry(base.to_owned()).or_insert(0);
            *count += 1;
            let label = if *count == 1 {
                base.to_owned()
            } else {
                format!("{base} ({})", dir.file_name().and_then(|name| name.to_str()).unwrap_or("theme"))
            };
            files.push(ThemeFile { path, label });
        }
    }
    files.sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase()));
    files
}

#[derive(Clone, Copy, Debug)]
struct AppTheme {
    dark: bool,
    t: Theme,
    accent: Color,
    syntax: SyntaxTheme,
    markdown_emph: Option<Color>,
    markdown_strong: Option<Color>,
    markdown_list: Option<Color>,
    markdown_list_enum: Option<Color>,
}

impl AppTheme {
    fn builtin(dark: bool) -> Self {
        Self {
            dark,
            t: tok::theme(dark),
            accent: tok::accent(0, dark),
            syntax: SyntaxTheme::neutral(dark),
            markdown_emph: None,
            markdown_strong: None,
            markdown_list: None,
            markdown_list_enum: None,
        }
    }
}

fn ansi_color(index: u32) -> Color {
    const BASIC: [u32; 16] = [
        0x000000, 0x800000, 0x008000, 0x808000, 0x000080, 0x800080, 0x008080, 0xc0c0c0,
        0x808080, 0xff0000, 0x00ff00, 0xffff00, 0x0000ff, 0xff00ff, 0x00ffff, 0xffffff,
    ];
    if index < 16 {
        return Color::srgb(BASIC[index as usize]);
    }
    if index < 232 {
        let value = index - 16;
        let channel = |digits: u32| -> u8 {
            if digits == 0 {
                0
            } else {
                (digits * 40 + 55) as u8
            }
        };
        return Color::srgb_u8(
            channel(value / 36),
            channel((value / 6) % 6),
            channel(value % 6),
        );
    }
    if index < 256 {
        let grey = ((index - 232) * 10 + 8) as u8;
        return Color::srgb_u8(grey, grey, grey);
    }
    Color::BLACK
}

fn resolve_v1_value(
    value: &Value,
    dark: bool,
    defs: Option<&serde_json::Map<String, Value>>,
    theme: &serde_json::Map<String, Value>,
    depth: usize,
) -> Option<Color> {
    if depth > 16 {
        return None;
    }
    match value {
        Value::Object(map) => {
            let mode = if dark { "dark" } else { "light" };
            let inner = map.get(mode)?;
            resolve_v1_value(inner, dark, defs, theme, depth + 1)
        }
        Value::String(name) => {
            let name = name.trim();
            if name.eq_ignore_ascii_case("transparent") || name.eq_ignore_ascii_case("none") {
                return Some(Color::TRANSPARENT);
            }
            if name.starts_with('#') {
                return rune::hex(name);
            }
            if let Some(value) = defs.and_then(|defs| defs.get(name)) {
                return resolve_v1_value(value, dark, defs, theme, depth + 1);
            }
            if let Some(value) = theme.get(name) {
                return resolve_v1_value(value, dark, defs, theme, depth + 1);
            }
            None
        }
        Value::Number(number) => number.as_u64().map(|index| ansi_color(index as u32)),
        _ => None,
    }
}

fn parse_v1_theme(v: &Value, dark: bool) -> Result<HashMap<String, Color>, String> {
    let theme = v
        .get("theme")
        .and_then(Value::as_object)
        .ok_or_else(|| "theme JSON has no \"theme\" object".to_owned())?;
    let defs = v.get("defs").and_then(Value::as_object);
    let mut colors = HashMap::new();
    for key in theme.keys() {
        if let Some(value) = theme.get(key)
            && let Some(color) = resolve_v1_value(value, dark, defs, theme, 0)
        {
            colors.insert(key.clone(), color);
        }
    }
    Ok(colors)
}

fn parse_flat_theme(v: &Value, dark: bool) -> Result<HashMap<String, Color>, String> {
    let mode = if dark { "dark" } else { "light" };
    let tokens = v
        .get(mode)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("theme JSON has no \"{mode}\" section"))?;
    let palette = v.get("palette").and_then(Value::as_object);
    let resolve = |value: &str| -> Option<Color> {
        let value = value.trim();
        if value.starts_with('#') {
            rune::hex(value)
        } else {
            palette
                .and_then(|palette| palette.get(value))
                .and_then(Value::as_str)
                .and_then(rune::hex)
        }
    };
    let mut colors = HashMap::new();
    for (key, value) in tokens {
        if let Some(value) = value.as_str()
            && let Some(color) = resolve(value)
        {
            colors.insert(key.clone(), color);
        }
    }
    Ok(colors)
}

fn theme_from_colors(dark: bool, colors: &HashMap<String, Color>) -> AppTheme {
    let base = AppTheme::builtin(dark);
    let get = |names: &[&str]| -> Option<Color> {
        names.iter().find_map(|name| colors.get(*name).copied())
    };
    let bg = get(&[
        "background",
        "background-base",
        "v2-background-bg-base",
        "color-v2-background-bg-base",
    ])
    .unwrap_or(base.t.bg);
    let card = get(&[
        "backgroundPanel",
        "backgroundElement",
        "background-raised-base",
        "v2-background-bg-layer-02",
        "v2-background-bg-layer-01",
        "color-v2-background-bg-layer-02",
        "color-v2-background-bg-layer-01",
    ])
    .unwrap_or(base.t.card);
    let text = get(&[
        "text",
        "text-base",
        "v2-text-text-base",
        "color-v2-text-text-base",
    ])
    .unwrap_or(base.t.text);
    let text_secondary = get(&[
        "textMuted",
        "text-weak",
        "v2-text-text-muted",
        "color-v2-text-text-muted",
    ])
    .unwrap_or(base.t.text_secondary);
    let border = get(&[
        "border",
        "border-base",
        "v2-border-border-base",
        "color-v2-border-border-base",
    ])
    .unwrap_or(base.t.card_border);
    let border_subtle = get(&[
        "borderSubtle",
        "border-weak-base",
        "v2-border-border-muted",
        "color-v2-border-border-muted",
    ])
    .unwrap_or(border);
    let accent = get(&[
        "primary",
        "accent",
        "v2-background-bg-accent",
        "v2-text-text-accent",
        "color-v2-text-text-accent",
        "color-v2-icon-icon-accent",
    ])
    .unwrap_or(base.accent);
    let hover = get(&[
        "v2-overlay-simple-overlay-hover",
        "color-v2-overlay-simple-overlay-hover",
        "overlay-hover",
    ])
    .unwrap_or_else(|| {
        if dark {
            Color::WHITE.alpha(0.05)
        } else {
            Color::BLACK.alpha(0.06)
        }
    });
    let press = get(&[
        "v2-overlay-simple-overlay-pressed",
        "color-v2-overlay-simple-overlay-pressed",
        "overlay-pressed",
    ])
    .unwrap_or_else(|| {
        if dark {
            Color::WHITE.alpha(0.09)
        } else {
            Color::BLACK.alpha(0.1)
        }
    });
    let t = Theme {
        bg,
        card,
        card_border: border,
        text,
        text_secondary,
        separator: border_subtle,
        control_track: get(&["v2-background-bg-layer-03", "color-v2-background-bg-layer-03"])
            .unwrap_or(border_subtle),
        control_off: get(&["v2-background-bg-layer-03", "color-v2-background-bg-layer-03"])
            .unwrap_or(border_subtle),
        indicator: get(&["backgroundElement", "v2-background-bg-layer-01"])
            .unwrap_or(card),
        knob: get(&["knob"]).unwrap_or(text),
        hover,
        press,
        shadow: Color::BLACK.alpha(if dark { 0.42 } else { 0.16 }),
        shadow_soft: Color::BLACK.alpha(if dark { 0.28 } else { 0.07 }),
        edge: Color::BLACK.alpha(if dark { 0.3 } else { 0.2 }),
        knob_shadow: Color::BLACK.alpha(0.3),
    };
    let mut syntax = SyntaxTheme::neutral(dark);
    for (kind, names) in [
        (Syntax::Keyword, &["syntaxKeyword"][..]),
        (Syntax::String, &["syntaxString"][..]),
        (Syntax::Number, &["syntaxNumber"][..]),
        (Syntax::Comment, &["syntaxComment"][..]),
        (Syntax::Type, &["syntaxType"][..]),
        (Syntax::Function, &["syntaxFunction"][..]),
        (Syntax::Variable, &["syntaxVariable"][..]),
        (Syntax::Punctuation, &["syntaxPunctuation"][..]),
        (Syntax::Operator, &["syntaxOperator"][..]),
        (Syntax::Heading, &["markdownHeading"][..]),
        (Syntax::Link, &["markdownLinkText", "markdownLink"][..]),
    ] {
        if let Some(color) = get(names) {
            syntax = syntax.with(kind, color);
        }
    }
    AppTheme {
        dark,
        t,
        accent,
        syntax,
        markdown_emph: get(&["markdownEmph", "emphasis"]),
        markdown_strong: get(&["markdownStrong", "strong"]),
        markdown_list: get(&["markdownListItem", "listItem"]),
        markdown_list_enum: get(&["markdownListEnumeration", "listEnumeration"]),
    }
}

fn load_theme_file(path: &Path, dark: bool) -> Result<AppTheme, String> {
    let text = fs::read_to_string(path)
        .map_err(|error| format!("Could not read theme {}: {error}", path.display()))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| format!("Invalid JSON in {}: {error}", path.display()))?;
    let colors = if value.get("theme").and_then(Value::as_object).is_some() {
        parse_v1_theme(&value, dark)?
    } else if value.get("dark").and_then(Value::as_object).is_some()
        || value.get("light").and_then(Value::as_object).is_some()
    {
        parse_flat_theme(&value, dark)?
    } else {
        return Err(format!(
            "Unsupported theme format in {} (expected OpenCode theme JSON or Rune theme JSON)",
            path.display()
        ));
    };
    Ok(theme_from_colors(dark, &colors))
}

struct BuiltinTheme {
    id: String,
    name: String,
    source: String,
    dark: AppTheme,
    light: AppTheme,
}

fn builtin_themes() -> &'static [BuiltinTheme] {
    static THEMES: OnceLock<Vec<BuiltinTheme>> = OnceLock::new();
    THEMES.get_or_init(|| {
        let value: Value = serde_json::from_str(BUILTIN_THEMES_JSON)
            .expect("builtin_themes.json must be valid JSON");
        let Some(entries) = value.get("themes").and_then(Value::as_array) else {
            return Vec::new();
        };
        entries
            .iter()
            .filter_map(|entry| {
                let id = entry.get("id")?.as_str()?.to_owned();
                let name = entry.get("name")?.as_str()?.to_owned();
                let source = entry.get("source")?.as_str()?.to_owned();
                let dark_colors = parse_flat_theme(entry, true).ok()?;
                let light_colors = parse_flat_theme(entry, false).ok()?;
                let dark = theme_from_colors(true, &dark_colors);
                let light = theme_from_colors(false, &light_colors);
                Some(BuiltinTheme {
                    id,
                    name,
                    source,
                    dark,
                    light,
                })
            })
            .collect()
    })
}

fn builtin_theme(id: &str, dark: bool) -> Result<AppTheme, String> {
    let theme = builtin_themes()
        .iter()
        .find(|theme| theme.id == id)
        .ok_or_else(|| format!("Unknown built-in theme \"{id}\""))?;
    Ok(if dark { theme.dark } else { theme.light })
}

fn builtin_theme_label(id: &str) -> Option<String> {
    builtin_themes()
        .iter()
        .find(|theme| theme.id == id)
        .map(|theme| format!("{} · {}", theme.source, theme.name))
}

fn load_app_theme(settings: &AppSettings) -> (AppTheme, Option<String>) {
    if let Some(path) = settings.theme_file.as_ref() {
        return match load_theme_file(path, settings.dark) {
            Ok(theme) => (theme, None),
            Err(error) => (AppTheme::builtin(settings.dark), Some(error)),
        };
    }
    if let Some(id) = settings.theme_id.as_deref() {
        return match builtin_theme(id, settings.dark) {
            Ok(theme) => (theme, None),
            Err(error) => (AppTheme::builtin(settings.dark), Some(error)),
        };
    }
    (AppTheme::builtin(settings.dark), None)
}

fn named_family(name: Option<&str>) -> Family {
    let Some(name) = name.map(str::trim).filter(|name| !name.is_empty()) else {
        return Family::Sans;
    };
    static NAMED: std::sync::OnceLock<Mutex<HashMap<String, &'static str>>> =
        std::sync::OnceLock::new();
    let mut cache = NAMED
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let leaked = *cache
        .entry(name.to_owned())
        .or_insert_with(|| Box::leak(name.to_owned().into_boxed_str()));
    Family::Named(leaked)
}

#[derive(Clone, Copy, Debug)]
struct Styles {
    ui_body: TextStyle,
    ui_label: TextStyle,
    ui_section: TextStyle,
    ui_title: TextStyle,
    conversation: TextStyle,
    conversation_mono: TextStyle,
    composer: TextStyle,
}

impl Styles {
    fn from_settings(settings: &AppSettings) -> Self {
        let ui = clamp_text_size(settings.ui_size, 13.0);
        let conversation = clamp_text_size(settings.conversation_size, 13.0);
        let composer = clamp_text_size(settings.composer_size, 13.0);
        let ui_style = |scale: f32, weight: f32| {
            let size = ui * scale;
            TextStyle::new(size, weight).lh(size * 1.25)
        };
        Self {
            ui_body: ui_style(1.0, 400.0),
            ui_label: ui_style(12.0 / 13.0, 500.0),
            ui_section: ui_style(11.5 / 13.0, 600.0),
            ui_title: ui_style(1.0, 600.0),
            conversation: TextStyle::new(conversation, 400.0)
                .family(named_family(settings.conversation_font.as_deref()))
                .lh(conversation * (18.0 / 13.0)),
            conversation_mono: TextStyle::new(conversation, 400.0)
                .family(Family::Mono)
                .lh(conversation * (17.0 / 13.0)),
            composer: TextStyle::new(composer, 400.0)
                .family(named_family(settings.composer_font.as_deref()))
                .lh(composer * (18.0 / 13.0)),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Look {
    theme: AppTheme,
    styles: Styles,
}

fn quote_family(name: &str) -> String {
    let escapes = name.bytes().filter(|byte| matches!(byte, b'\\' | b'"')).count();
    let mut out = String::with_capacity(name.len() + escapes + 2);
    out.push('"');
    for ch in name.chars() {
        if matches!(ch, '\\' | '"') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

fn css_font(name: Option<&str>, default: &str) -> String {
    match name.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) if name == default => default.to_owned(),
        Some(name) => format!("{}, {default}", quote_family(name)),
        None => default.to_owned(),
    }
}

fn apply_font_families(settings: &AppSettings, tx: &mut Tx) {
    let ui = css_font(settings.ui_font.as_deref(), "Inter");
    let mono = css_font(settings.mono_font.as_deref(), "ui-monospace");
    tx.set_font_families(ui, mono);
}

struct Cmd {
    id: u64,
    request: Request,
}

enum Payload {
    Running(Vec<Session>),
    Projects {
        projects: Vec<Project>,
        latest_finished: HashMap<String, f64>,
    },
    ProjectSessions {
        project_id: String,
        sessions: Vec<ProjectSession>,
    },
    Session(Box<Session>),
    Messages {
        session_id: String,
        messages: Vec<SessionMessage>,
    },
    ContextUsage {
        session_id: String,
        usage: SessionContextUsage,
    },
    SessionViewed {
        session_id: String,
        idle: f64,
    },
    Prompted,
    AutocompleteCatalog {
        directory: Option<String>,
        commands: Vec<CommandInfo>,
        agents: Vec<AgentInfo>,
        skills: Vec<SkillInfo>,
        references: Vec<ReferenceInfo>,
    },
    AutocompleteFiles {
        directory: Option<String>,
        query: String,
        entries: Vec<FileSystemEntry>,
    },
    SessionOptions {
        directory: Option<String>,
        agents: Vec<AgentInfo>,
        models: Vec<ModelInfo>,
        default_model: Option<ModelInfo>,
        providers: Vec<ProviderInfo>,
    },
    AgentSwitched {
        session_id: String,
        agent: String,
    },
    ModelSwitched {
        session_id: String,
        model: ModelRef,
    },
}

struct Res {
    cmd: Cmd,
    result: Result<Payload, String>,
}

/// The I/O half of the app: moved to the worker pool at startup.
struct Services {
    client: EchochamberClient,
    cmd_rx: mpsc::Receiver<Cmd>,
    res_tx: mpsc::Sender<Res>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ComposerOptionPicker {
    Agent,
    Model,
    Thinking,
}

#[derive(Default)]
struct SessionOptionsState {
    key: Option<String>,
    attempted_key: Option<String>,
    failed: bool,
    agents: Vec<AgentInfo>,
    models: Vec<ModelInfo>,
    default_model: Option<ModelInfo>,
    providers: Vec<ProviderInfo>,
    popup: Option<ComposerOptionPicker>,
    model_search: TextEdit,
}

impl SessionOptionsState {
    fn close_popup(&mut self) {
        self.popup = None;
        self.model_search = TextEdit::default();
    }
}

#[derive(Default)]
struct Pickers {
    ui: rune_kit::ComboboxState,
    composer: rune_kit::ComboboxState,
    conversation: rune_kit::ComboboxState,
    mono: rune_kit::ComboboxState,
    theme: rune_kit::ComboboxState,
}

struct ReadImage {
    name: String,
    thumb: Image,
    full: Option<Image>,
    bytes: Arc<[u8]>,
}

struct ImageOverlay {
    keys: Vec<String>,
    index: usize,
}

struct State {
    services: Option<Services>,
    cmd_tx: mpsc::Sender<Cmd>,
    res_rx: mpsc::Receiver<Res>,
    next_id: u64,
    last_refresh: f64,
    pending: HashMap<u64, Request>,
    running: Vec<Session>,
    projects: Vec<Project>,
    project_latest_finished: HashMap<String, f64>,
    expanded_projects: HashSet<String>,
    project_sessions: HashMap<String, Vec<ProjectSession>>,
    open_session: Option<String>,
    session: Option<Session>,
    messages: Vec<SessionMessage>,
    context_usage: Option<SessionContextUsage>,
    read_images: HashMap<String, ReadImage>,
    image_cache: Option<ImageCache>,
    image_overlay: Option<ImageOverlay>,
    media_grid_open: bool,
    open_blocks: HashSet<String>,
    focused_target: Option<String>,
    inspect_target: Option<String>,
    inspect_edit: TextEdit,
    scroll_live: Live<[f32; 2]>,
    compiled_shortcuts: [Option<Keybind>; ShortcutAction::COUNT],
    shortcut_edits: [TextEdit; ShortcutAction::COUNT],
    shortcut_errors: [Option<String>; ShortcutAction::COUNT],
    composer: TextEdit,
    autocomplete: AutocompleteState,
    session_options: SessionOptionsState,
    composer_mentions: Vec<ComposerMention>,
    error: Option<String>,
    settings: AppSettings,
    styles: Styles,
    app_theme: AppTheme,
    theme_files: Vec<ThemeFile>,
    settings_error: Option<String>,
    show_settings: bool,
    popup_menu: Option<PopupMenuRequest>,
    font_options: Vec<rune_kit::ComboboxOption>,
    mono_font_options: Vec<rune_kit::ComboboxOption>,
    font_options_loaded: bool,
    pickers: Pickers,
    runtime_style_applied: bool,
}

impl State {
    fn new(client: EchochamberClient) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (res_tx, res_rx) = mpsc::channel();
        let settings = load_settings();
        let (app_theme, settings_error) = load_app_theme(&settings);
        let styles = Styles::from_settings(&settings);
        let compiled_shortcuts = compile_shortcuts(&settings.shortcuts);
        let shortcut_edits = std::array::from_fn(|index| {
            TextEdit::new(
                settings
                    .shortcuts
                    .spec(ShortcutAction::ALL[index])
                    .to_owned(),
            )
        });
        let ui_font = css_font(settings.ui_font.as_deref(), "Inter");
        let mono_font = css_font(settings.mono_font.as_deref(), "ui-monospace");
        rune::text::choose_families(&ui_font, &mono_font);
        Self {
            services: Some(Services {
                client,
                cmd_rx,
                res_tx,
            }),
            cmd_tx,
            res_rx,
            next_id: 0,
            last_refresh: 0.0,
            pending: HashMap::new(),
            running: Vec::new(),
            projects: Vec::new(),
            project_latest_finished: HashMap::new(),
            expanded_projects: HashSet::new(),
            project_sessions: HashMap::new(),
            open_session: None,
            session: None,
            messages: Vec::new(),
            context_usage: None,
            read_images: HashMap::new(),
            image_cache: None,
            image_overlay: None,
            media_grid_open: false,
            open_blocks: HashSet::new(),
            focused_target: None,
            inspect_target: None,
            inspect_edit: TextEdit::default(),
            scroll_live: Live::new([0.0, 0.0]),
            compiled_shortcuts,
            shortcut_edits,
            shortcut_errors: std::array::from_fn(|_| None),
            composer: TextEdit::default(),
            autocomplete: AutocompleteState::default(),
            session_options: SessionOptionsState::default(),
            composer_mentions: Vec::new(),
            error: None,
            settings,
            styles,
            app_theme,
            theme_files: discover_theme_files(),
            settings_error,
            show_settings: false,
            popup_menu: None,
            font_options: Vec::new(),
            mono_font_options: Vec::new(),
            font_options_loaded: false,
            pickers: Pickers::default(),
            runtime_style_applied: false,
        }
    }

    fn look(&self) -> Look {
        Look {
            theme: self.app_theme,
            styles: self.styles,
        }
    }

    fn sync_read_images(&mut self) {
        let Some(cache) = self.image_cache.as_ref() else {
            return;
        };
        let mut present = HashSet::new();
        for message in &self.messages {
            match message.kind {
                MessageKind::Assistant => {
                    for (part_index, part) in message.content.iter().enumerate() {
                        for item in tool_image_items(part) {
                            let key = read_image_key(&message.id, part_index, item.item_index);
                            present.insert(key.clone());
                            if self.read_images.contains_key(&key) {
                                continue;
                            }
                            let Some(bytes) = decode_data_uri(item.uri) else {
                                continue;
                            };
                            let bytes: Arc<[u8]> = bytes.into();
                            let thumb =
                                cache.load_scaled(bytes.clone(), IMAGE_THUMB_W, IMAGE_SCALE);
                            self.read_images.insert(
                                key,
                                ReadImage {
                                    name: item.name.to_owned(),
                                    thumb,
                                    full: None,
                                    bytes,
                                },
                            );
                        }
                    }
                }
                MessageKind::User => {
                    let Some(files) = message.extra.get("files").and_then(Value::as_array) else {
                        continue;
                    };
                    for (file_index, file) in files.iter().enumerate() {
                        if !user_file_is_image(file) {
                            continue;
                        }
                        let key = user_file_image_key(&message.id, file_index);
                        present.insert(key.clone());
                        if self.read_images.contains_key(&key) {
                            continue;
                        }
                        let Some(bytes) = decode_user_file_image(file) else {
                            continue;
                        };
                        let bytes: Arc<[u8]> = bytes.into();
                        let thumb =
                            cache.load_scaled(bytes.clone(), IMAGE_THUMB_W, IMAGE_SCALE);
                        self.read_images.insert(
                            key,
                            ReadImage {
                                name: user_file_image_name(file).to_owned(),
                                thumb,
                                full: None,
                                bytes,
                            },
                        );
                    }
                }
                _ => {}
            }
        }
        self.read_images.retain(|key, _| present.contains(key));
        let missing_overlay = self.image_overlay.as_ref().is_some_and(|overlay| {
            overlay
                .keys
                .iter()
                .any(|key| !self.read_images.contains_key(key))
        });
        if missing_overlay {
            self.image_overlay = None;
        }
    }

    fn ensure_full_image(&mut self, key: &str) {
        let Some(cache) = self.image_cache.as_ref() else {
            return;
        };
        let Some(asset) = self.read_images.get_mut(key) else {
            return;
        };
        if asset.full.is_none() {
            asset.full = Some(cache.load_resized(
                asset.bytes.clone(),
                [IMAGE_FULL_BOX[0], IMAGE_FULL_BOX[1]],
                IMAGE_SCALE,
                SurfaceFit::Fit,
            ));
        }
    }

    fn ensure_font_options(&mut self) {
        if self.font_options_loaded {
            return;
        }
        let mut all = vec![rune_kit::ComboboxOption::new(
            DEFAULT_FONT_ID,
            "Default (Inter)",
        )];
        let mut mono = vec![rune_kit::ComboboxOption::new(
            DEFAULT_FONT_ID,
            "Default (System Mono)",
        )];
        for family in rune::text::installed_families() {
            let weights = family.weights().len();
            let kind = if family.monospace() {
                "Monospace"
            } else {
                "Proportional"
            };
            let detail = format!("{kind} · {weights} weights");
            let option = rune_kit::ComboboxOption::new(family.name(), family.name()).detail(detail);
            all.push(option.clone());
            if family.monospace() {
                mono.push(option);
            }
        }
        let add_current = |options: &mut Vec<rune_kit::ComboboxOption>, current: Option<&str>| {
            if let Some(name) = current {
                if !options.iter().any(|option| option.id == name) {
                    options.push(
                        rune_kit::ComboboxOption::new(name, name).detail("Not installed · fallback"),
                    );
                }
            }
        };
        add_current(&mut all, self.settings.ui_font.as_deref());
        add_current(&mut all, self.settings.composer_font.as_deref());
        add_current(&mut all, self.settings.conversation_font.as_deref());
        add_current(&mut mono, self.settings.mono_font.as_deref());
        self.font_options = all;
        self.mono_font_options = mono;
        self.font_options_loaded = true;
    }

    /// Queues `request` unless the same one is already in flight.
    fn request(&mut self, request: Request) {
        if self.pending.values().any(|pending| *pending == request) {
            return;
        }
        self.enqueue(request);
    }

    fn request_project_sessions(&mut self, project_id: &str) {
        let Some(directory) = self
            .projects
            .iter()
            .find(|project| project.id == project_id)
            .map(|project| project.canonical.clone())
        else {
            return;
        };
        self.request(Request::ProjectSessions {
            project_id: project_id.to_owned(),
            directory,
        });
    }

    fn enqueue(&mut self, request: Request) {
        let id = self.next_id;
        self.next_id += 1;
        self.pending.insert(id, request.clone());
        if self.cmd_tx.send(Cmd { id, request }).is_err() {
            self.pending.remove(&id);
            self.error = Some("worker pool stopped".to_owned());
        }
    }
}


fn composer_directory(s: &State) -> Option<String> {
    s.session
        .as_ref()
        .map(|session| session.location.directory.clone())
}

fn directory_key(directory: &Option<String>) -> String {
    directory.clone().unwrap_or_default()
}

fn detect_autocomplete_trigger(text: &str, cursor: usize) -> Option<AutocompleteTrigger> {
    let cursor = cursor.min(text.len());
    if !text.is_char_boundary(cursor) {
        return None;
    }
    let prefix = &text[..cursor];
    if let Some(rest) = prefix.strip_prefix('/')
        && !rest.chars().any(char::is_whitespace)
        && !rest.contains('/')
    {
        return Some(AutocompleteTrigger {
            mode: AutocompleteMode::Command,
            start: 0,
            end: cursor,
            query: rest.to_owned(),
        });
    }
    let at = prefix.rfind('@')?;
    let before = prefix[..at].chars().next_back();
    if before.is_some_and(|ch| !ch.is_whitespace()) {
        return None;
    }
    let query = &prefix[at + 1..];
    if query.chars().any(char::is_whitespace) {
        return None;
    }
    Some(AutocompleteTrigger {
        mode: AutocompleteMode::Mention,
        start: at,
        end: cursor,
        query: query.to_owned(),
    })
}

fn sync_autocomplete(s: &mut State) -> bool {
    let text = s.composer.text.clone();
    let cursor = s.composer.focus.min(text.len());
    if !text.is_char_boundary(cursor) {
        return false;
    }
    let (range_start, range_end) = s.composer.range();
    let selection = range_start != range_end;
    let text_changed = s.autocomplete.last_text != text;
    let directory = composer_directory(s);
    let key = directory_key(&directory);
    let directory_changed = s.autocomplete.last_directory.as_deref() != Some(key.as_str());
    if !text_changed && s.autocomplete.last_focus == cursor && !directory_changed {
        return false;
    }
    let changed = true;
    if text_changed {
        let old_text = std::mem::replace(&mut s.autocomplete.last_text, text.clone());
        reconcile_mentions(&mut s.composer_mentions, &old_text, &text);
    }
    s.autocomplete.last_focus = cursor;
    s.autocomplete.last_directory = Some(key.clone());
    let snapshot = (text.clone(), cursor);
    if s.autocomplete.dismissed.as_ref() != Some(&snapshot) {
        s.autocomplete.dismissed = None;
    }
    let mut trigger = if selection || s.autocomplete.dismissed.is_some() {
        None
    } else {
        detect_autocomplete_trigger(&text, cursor)
    };

    let Some(trigger_value) = trigger.take() else {
        if s.autocomplete.trigger.is_some()
            || s.autocomplete.files_key.is_some()
            || !s.autocomplete.files.is_empty()
            || s.autocomplete.files_pending
            || s.autocomplete.files_failed
        {
            s.autocomplete.close_popup();
        }
        return changed;
    };

    if s.autocomplete.trigger.as_ref() != Some(&trigger_value) {
        s.autocomplete.trigger = Some(trigger_value.clone());
        s.autocomplete.selected = 0;
        s.session_options.close_popup();
    }

    if s.autocomplete.catalog_key.as_deref() != Some(key.as_str()) {
        let had_catalog = s.autocomplete.catalog_key.is_some()
            || !s.autocomplete.commands.is_empty()
            || !s.autocomplete.agents.is_empty()
            || !s.autocomplete.skills.is_empty()
            || !s.autocomplete.references.is_empty();
        if had_catalog {
            s.autocomplete.catalog_key = None;
            s.autocomplete.commands.clear();
            s.autocomplete.agents.clear();
            s.autocomplete.skills.clear();
            s.autocomplete.references.clear();
        }
        if s.autocomplete.catalog_attempted_key.as_deref() != Some(key.as_str()) {
            s.autocomplete.catalog_attempted_key = Some(key.clone());
            s.request(Request::AutocompleteCatalog {
                directory: directory.clone(),
            });
        }
    }

    if trigger_value.mode == AutocompleteMode::Mention && !trigger_value.query.is_empty() {
        let files_key = (key, trigger_value.query.clone());
        if s.autocomplete.files_key.as_ref() != Some(&files_key) {
            s.autocomplete.files_key = Some(files_key.clone());
            s.autocomplete.files.clear();
            s.autocomplete.files_pending = true;
            s.autocomplete.files_failed = false;
        }
        if s.autocomplete.files_attempted_key.as_ref() != Some(&files_key) {
            s.autocomplete.files_attempted_key = Some(files_key);
            s.request(Request::AutocompleteFiles {
                directory,
                query: trigger_value.query,
            });
        }
    } else if s.autocomplete.files_key.is_some()
        || !s.autocomplete.files.is_empty()
        || s.autocomplete.files_pending
        || s.autocomplete.files_failed
    {
        s.autocomplete.files_key = None;
        s.autocomplete.files_attempted_key = None;
        s.autocomplete.files_pending = false;
        s.autocomplete.files_failed = false;
        s.autocomplete.files.clear();
    }
    changed
}

fn session_options_ready(s: &State) -> bool {
    let directory = composer_directory(s);
    let key = directory_key(&directory);
    s.session_options.key.as_deref() == Some(key.as_str())
}

fn sync_session_options(s: &mut State) -> bool {
    let Some(session_id) = s.open_session.as_deref() else {
        return false;
    };
    let Some(session) = s
        .session
        .as_ref()
        .filter(|session| session.id == session_id)
    else {
        return false;
    };
    let directory = Some(session.location.directory.clone());
    let key = directory_key(&directory);
    let mut changed = false;
    if s.session_options.key.is_some() && s.session_options.key.as_deref() != Some(key.as_str()) {
        let options = &mut s.session_options;
        options.key = None;
        options.agents.clear();
        options.models.clear();
        options.default_model = None;
        options.providers.clear();
        options.popup = None;
        changed = true;
    }
    if s.session_options.attempted_key.as_deref() == Some(key.as_str()) {
        return changed;
    }
    s.session_options.attempted_key = Some(key);
    s.session_options.failed = false;
    s.request(Request::SessionOptions { directory });
    changed
}

fn provider_label(s: &State, provider_id: &str) -> String {
    s.session_options
        .providers
        .iter()
        .find(|provider| provider.id == provider_id)
        .map(|provider| {
            if provider.name.trim().is_empty() {
                provider.id.clone()
            } else {
                provider.name.clone()
            }
        })
        .unwrap_or_else(|| provider_id.to_owned())
}

fn current_model_ref(s: &State) -> Option<ModelRef> {
    if let Some(model) = s.session.as_ref().and_then(|session| session.model.clone()) {
        return Some(model);
    }
    s.session_options
        .default_model
        .as_ref()
        .map(|model| ModelRef {
            id: model.id.clone(),
            provider_id: model.provider_id.clone(),
            variant: None,
        })
}

fn current_model_info(s: &State) -> Option<&ModelInfo> {
    let current = current_model_ref(s)?;
    s.session_options
        .models
        .iter()
        .find(|model| model.id == current.id && model.provider_id == current.provider_id)
        .or_else(|| {
            s.session_options
                .default_model
                .as_ref()
                .filter(|model| {
                    model.id == current.id && model.provider_id == current.provider_id
                })
        })
}

fn thinking_variant_id(variant: Option<&str>) -> Option<&str> {
    variant.filter(|variant| !variant.is_empty() && *variant != "default")
}

fn thinking_variant_label(variant: Option<&str>) -> String {
    match thinking_variant_id(variant) {
        None => "Default".to_owned(),
        Some("none") => "None".to_owned(),
        Some("minimal") => "Minimal".to_owned(),
        Some("low") => "Low".to_owned(),
        Some("medium") => "Medium".to_owned(),
        Some("high") => "High".to_owned(),
        Some("xhigh") => "Extra High".to_owned(),
        Some("max") => "Max".to_owned(),
        Some(other) => other.to_owned(),
    }
}

fn agent_display_label(s: &State) -> String {
    let Some(id) = s.session.as_ref().and_then(|session| session.agent.as_deref()) else {
        return "Default".to_owned();
    };
    s.session_options
        .agents
        .iter()
        .find(|agent| agent.id == id)
        .map(|agent| {
            if agent.name.trim().is_empty() {
                agent.id.clone()
            } else {
                agent.name.clone()
            }
        })
        .unwrap_or_else(|| id.to_owned())
}

fn model_display_label(s: &State) -> String {
    current_model_info(s)
        .map(|model| {
            if model.name.trim().is_empty() {
                model.id.clone()
            } else {
                model.name.clone()
            }
        })
        .or_else(|| current_model_ref(s).map(|model| model.id))
        .unwrap_or_else(|| "Default".to_owned())
}

fn thinking_display_label(s: &State) -> String {
    let variant = s
        .session
        .as_ref()
        .and_then(|session| session.model.as_ref())
        .and_then(|model| model.variant.as_deref());
    thinking_variant_label(variant)
}

fn model_favorite_key(provider_id: &str, id: &str) -> String {
    format!("{provider_id}/{id}")
}

fn model_is_favorite(s: &State, provider_id: &str, id: &str) -> bool {
    let key = model_favorite_key(provider_id, id);
    s.settings.favorite_models.iter().any(|item| item == &key)
}

fn toggle_favorite_model(s: &mut State, provider_id: String, id: String) {
    let key = model_favorite_key(&provider_id, &id);
    if let Some(index) = s
        .settings
        .favorite_models
        .iter()
        .position(|item| item == &key)
    {
        s.settings.favorite_models.remove(index);
    } else {
        s.settings.favorite_models.push(key);
    }
    if let Err(error) = save_settings(&s.settings) {
        s.settings_error = Some(error);
    }
}

fn model_matches_query(s: &State, model: &ModelInfo, query: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let provider = provider_label(s, &model.provider_id);
    fuzzy_score(query, &model.name)
        .into_iter()
        .chain(fuzzy_score(query, &model.id))
        .chain(fuzzy_score(query, &model.provider_id))
        .chain(fuzzy_score(query, &provider))
        .max()
}

fn model_choice_rows(s: &State) -> Vec<&ModelInfo> {
    let query = s.session_options.model_search.text.trim();
    let mut rows: Vec<(usize, &ModelInfo, bool, i32)> = Vec::new();
    for (index, model) in s.session_options.models.iter().enumerate() {
        if !model.enabled
            || model
                .kind
                .as_deref()
                .is_some_and(|kind| kind != "chat")
        {
            continue;
        }
        let Some(score) = model_matches_query(s, model, query) else {
            continue;
        };
        let favorite = model_is_favorite(s, &model.provider_id, &model.id);
        rows.push((index, model, favorite, score));
    }
    rows.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then_with(|| {
                if query.is_empty() {
                    Ordering::Equal
                } else {
                    b.3.cmp(&a.3)
                }
            })
            .then_with(|| a.0.cmp(&b.0))
    });
    rows.into_iter().map(|(_, model, _, _)| model).collect()
}

fn toggle_composer_option_popup(s: &mut State, picker: ComposerOptionPicker) {
    if s.session_options.popup == Some(picker) {
        s.session_options.close_popup();
        return;
    }
    s.autocomplete.close_popup();
    if s.session_options.failed {
        s.session_options.failed = false;
        s.session_options.attempted_key = None;
    }
    if picker == ComposerOptionPicker::Model {
        s.session_options.model_search = TextEdit::default();
    }
    s.session_options.popup = Some(picker);
}

fn choose_session_agent(s: &mut State, agent: String) {
    s.session_options.close_popup();
    let Some(session_id) = s.open_session.clone() else {
        return;
    };
    if s.session.as_ref().and_then(|session| session.agent.as_deref()) == Some(agent.as_str()) {
        return;
    }
    s.enqueue(Request::SwitchAgent {
        session: session_id,
        agent,
    });
}

fn choose_session_model(s: &mut State, provider_id: String, id: String) {
    s.session_options.close_popup();
    let Some(session_id) = s.open_session.clone() else {
        return;
    };
    let current = current_model_ref(s);
    if current
        .as_ref()
        .is_some_and(|model| model.provider_id == provider_id && model.id == id)
    {
        return;
    }
    let previous_variant = current
        .as_ref()
        .and_then(|model| thinking_variant_id(model.variant.as_deref()))
        .map(str::to_owned);
    let variant = previous_variant.filter(|variant| {
        s.session_options
            .models
            .iter()
            .find(|model| model.provider_id == provider_id && model.id == id)
            .is_some_and(|model| model.variants.iter().any(|item| item.id == *variant))
    });
    let model = ModelRef {
        id,
        provider_id,
        variant,
    };
    s.enqueue(Request::SwitchModel {
        session: session_id,
        model,
    });
}

fn choose_thinking_variant(s: &mut State, variant: Option<String>) {
    s.session_options.close_popup();
    let Some(session_id) = s.open_session.clone() else {
        return;
    };
    let Some(current) = current_model_ref(s) else {
        return;
    };
    let variant = variant.filter(|variant| thinking_variant_id(Some(variant)).is_some());
    if thinking_variant_id(current.variant.as_deref()) == variant.as_deref() {
        return;
    }
    let model = ModelRef {
        id: current.id,
        provider_id: current.provider_id,
        variant,
    };
    s.enqueue(Request::SwitchModel {
        session: session_id,
        model,
    });
}

fn common_prefix_len(left: &str, right: &str) -> usize {
    let mut index = 0;
    let limit = left.len().min(right.len());
    while index < limit && left.as_bytes()[index] == right.as_bytes()[index] {
        index += 1;
    }
    while index > 0 && (!left.is_char_boundary(index) || !right.is_char_boundary(index)) {
        index -= 1;
    }
    index
}

fn reconcile_mentions(mentions: &mut Vec<ComposerMention>, old: &str, new: &str) {
    if old == new {
        return;
    }
    let prefix = common_prefix_len(old, new);
    let mut suffix = 0;
    while suffix < old.len() - prefix
        && suffix < new.len() - prefix
        && old.as_bytes()[old.len() - 1 - suffix] == new.as_bytes()[new.len() - 1 - suffix]
    {
        suffix += 1;
    }
    while suffix > 0
        && (!old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix))
    {
        suffix -= 1;
    }
    let old_edit_end = old.len() - suffix;
    let delta = new.len() as isize - old.len() as isize;
    mentions.retain_mut(|mention| {
        if mention.start >= old_edit_end {
            mention.start = (mention.start as isize + delta) as usize;
            mention.end = (mention.end as isize + delta) as usize;
            true
        } else if mention.end <= prefix {
            true
        } else {
            false
        }
    });
    mentions.retain(|mention| {
        mention.start <= mention.end
            && new.get(mention.start..mention.end) == Some(mention.token.as_str())
    });
}

fn fuzzy_score(query: &str, target: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let needle: Vec<char> = query.to_lowercase().chars().collect();
    let haystack: Vec<char> = target.to_lowercase().chars().collect();
    if needle.is_empty() {
        return Some(0);
    }
    if needle.len() <= haystack.len() {
        'substring: for start in 0..=haystack.len() - needle.len() {
            for (offset, ch) in needle.iter().enumerate() {
                if haystack[start + offset] != *ch {
                    continue 'substring;
                }
            }
            let mut score = 2000 - (start as i32).min(400) * 5 + needle.len() as i32 * 20;
            if start == 0 {
                score += 600;
            }
            if needle.len() == haystack.len() {
                score += 400;
            }
            return Some(score);
        }
    }
    let mut ti = 0;
    let mut last = None;
    let mut score = 0;
    for needle_char in &needle {
        let mut found = None;
        while ti < haystack.len() {
            if haystack[ti] == *needle_char {
                found = Some(ti);
                ti += 1;
                break;
            }
            ti += 1;
        }
        let index = found?;
        if index == 0 {
            score += 30;
        }
        if last.is_some_and(|previous| index == previous + 1) {
            score += 25;
        }
        score += 10;
        last = Some(index);
    }
    Some(score)
}

fn absolute_entry_path(directory: Option<&str>, path: &str) -> String {
    let path = path.strip_prefix("./").unwrap_or(path);
    if path.starts_with('/') {
        return path.to_owned();
    }
    match directory.filter(|directory| !directory.is_empty()) {
        Some(directory) => {
            let directory = directory.trim_end_matches('/');
            format!("{directory}/{}", path.trim_start_matches('/'))
        }
        None => path.to_owned(),
    }
}

fn file_url(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    let mut url = String::from("file://");
    if !normalized.starts_with('/') {
        url.push('/');
    }
    for byte in normalized.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~') {
            url.push(byte as char);
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

fn autocomplete_candidates(s: &State) -> Vec<AutocompleteCandidate> {
    let Some(trigger) = s.autocomplete.trigger.as_ref() else {
        return Vec::new();
    };
    let directory = composer_directory(s);
    let key = directory_key(&directory);
    let catalog_ready = s.autocomplete.catalog_key.as_deref() == Some(key.as_str());
    let query = trigger.query.as_str();
    match trigger.mode {
        AutocompleteMode::Command => {
            if !catalog_ready {
                return Vec::new();
            }
            let mut scored: Vec<(i32, CommandInfo)> = s
                .autocomplete
                .commands
                .iter()
                .filter_map(|command| {
                    if query.is_empty() {
                        return Some((0, command.clone()));
                    }
                    let name_score = fuzzy_score(query, &command.name).map(|score| score * 4);
                    let detail_score = command
                        .description
                        .as_deref()
                        .and_then(|description| fuzzy_score(query, description));
                    let score = name_score.into_iter().chain(detail_score).max()?;
                    Some((score, command.clone()))
                })
                .collect();
            if query.is_empty() {
                scored.sort_by(|a, b| {
                    a.1.name
                        .to_lowercase()
                        .cmp(&b.1.name.to_lowercase())
                        .then_with(|| a.1.name.cmp(&b.1.name))
                });
            } else {
                scored.sort_by(|a, b| {
                    b.0.cmp(&a.0)
                        .then_with(|| {
                            a.1.name
                                .to_lowercase()
                                .cmp(&b.1.name.to_lowercase())
                        })
                        .then_with(|| a.1.name.cmp(&b.1.name))
                });
            }
            scored.truncate(10);
            scored
                .into_iter()
                .map(|(_, command)| AutocompleteCandidate {
                    kind: AutocompleteCandidateKind::Command,
                    display: format!("/{}", command.name),
                    detail: command.description.unwrap_or_default(),
                    token: format!("/{}", command.name),
                    name: command.name,
                    uri: None,
                })
                .collect()
        }
        AutocompleteMode::Mention => {
            let mut skill_rows: Vec<(i32, AutocompleteCandidate)> = Vec::new();
            let mut agent_rows: Vec<(i32, AutocompleteCandidate)> = Vec::new();
            let mut reference_rows: Vec<(i32, AutocompleteCandidate)> = Vec::new();
            if catalog_ready {
                for skill in &s.autocomplete.skills {
                    let Some(score) = fuzzy_score(query, &skill.id) else {
                        continue;
                    };
                    skill_rows.push((
                        score,
                        AutocompleteCandidate {
                            kind: AutocompleteCandidateKind::Skill,
                            display: format!("@{}", skill.id),
                            detail: skill.description.clone().unwrap_or_default(),
                            token: format!("@{}", skill.id),
                            name: skill.id.clone(),
                            uri: None,
                        },
                    ));
                }
                for agent in &s.autocomplete.agents {
                    if agent.hidden || agent.mode.as_deref() == Some("primary") {
                        continue;
                    }
                    let Some(score) = fuzzy_score(query, &agent.id) else {
                        continue;
                    };
                    agent_rows.push((
                        score,
                        AutocompleteCandidate {
                            kind: AutocompleteCandidateKind::Agent,
                            display: format!("@{}", agent.id),
                            detail: agent.description.clone().unwrap_or_default(),
                            token: format!("@{}", agent.id),
                            name: agent.id.clone(),
                            uri: None,
                        },
                    ));
                }
                for reference in &s.autocomplete.references {
                    if reference.hidden {
                        continue;
                    }
                    let Some(score) = fuzzy_score(query, &reference.name) else {
                        continue;
                    };
                    reference_rows.push((
                        score,
                        AutocompleteCandidate {
                            kind: AutocompleteCandidateKind::Reference,
                            display: format!("@{}", reference.name),
                            detail: reference.description.clone().unwrap_or_default(),
                            token: format!("@{}", reference.name),
                            name: reference.name.clone(),
                            uri: Some(file_url(&reference.path)),
                        },
                    ));
                }
            }
            if !query.is_empty() {
                let by_score = |a: &(i32, AutocompleteCandidate), b: &(i32, AutocompleteCandidate)| {
                    b.0.cmp(&a.0)
                        .then_with(|| a.1.display.to_lowercase().cmp(&b.1.display.to_lowercase()))
                };
                skill_rows.sort_by(by_score);
                agent_rows.sort_by(by_score);
                reference_rows.sort_by(by_score);
            }
            let mut candidates: Vec<AutocompleteCandidate> = skill_rows
                .into_iter()
                .chain(agent_rows)
                .chain(reference_rows)
                .map(|(_, candidate)| candidate)
                .collect();
            if !query.is_empty() {
                let files_key = (key, query.to_owned());
                if s.autocomplete.files_key.as_ref() == Some(&files_key) {
                    for entry in &s.autocomplete.files {
                        let absolute = absolute_entry_path(directory.as_deref(), &entry.path);
                        let is_directory = entry.kind == FileSystemKind::Directory;
                        candidates.push(AutocompleteCandidate {
                            kind: AutocompleteCandidateKind::File {
                                directory: is_directory,
                            },
                            display: entry.path.clone(),
                            detail: if is_directory {
                                "directory".to_owned()
                            } else {
                                String::new()
                            },
                            token: format!("@{}", entry.path),
                            name: entry.path.clone(),
                            uri: Some(file_url(&absolute)),
                        });
                    }
                }
            }
            candidates.truncate(10);
            candidates
        }
    }
}

fn select_autocomplete_index(s: &mut State, index: usize) {
    let candidates = autocomplete_candidates(s);
    let Some(candidate) = candidates.get(index).cloned() else {
        return;
    };
    let Some(trigger) = s.autocomplete.trigger.clone() else {
        return;
    };
    let text = s.composer.text.clone();
    let start = trigger.start.min(text.len());
    let end = trigger.end.min(text.len()).max(start);
    if !text.is_char_boundary(start) || !text.is_char_boundary(end) {
        return;
    }
    let trailing_space = !matches!(text[end..].chars().next(), Some(' '));
    let inserted = if trailing_space {
        format!("{} ", candidate.token)
    } else {
        candidate.token.clone()
    };
    let mut new_text = String::with_capacity(text.len() - (end - start) + inserted.len());
    new_text.push_str(&text[..start]);
    new_text.push_str(&inserted);
    new_text.push_str(&text[end..]);
    let caret = start + inserted.len();
    let mut mentions = std::mem::take(&mut s.composer_mentions);
    reconcile_mentions(&mut mentions, &text, &new_text);
    let mention_kind = match &candidate.kind {
        AutocompleteCandidateKind::Command => None,
        AutocompleteCandidateKind::File { .. } => Some(ComposerMentionKind::File {
            uri: candidate.uri.clone().unwrap_or_default(),
            name: candidate.name.clone(),
        }),
        AutocompleteCandidateKind::Agent => Some(ComposerMentionKind::Agent {
            name: candidate.name.clone(),
        }),
        AutocompleteCandidateKind::Skill => Some(ComposerMentionKind::Skill {
            id: candidate.name.clone(),
        }),
        AutocompleteCandidateKind::Reference => Some(ComposerMentionKind::File {
            uri: candidate.uri.clone().unwrap_or_default(),
            name: candidate.name.clone(),
        }),
    };
    if let Some(kind) = mention_kind {
        let mention = ComposerMention {
            kind,
            token: candidate.token.clone(),
            start,
            end: start + candidate.token.len(),
        };
        let key = mention.key();
        if let Some(existing) = mentions.iter_mut().find(|item| item.key() == key) {
            *existing = mention;
        } else {
            mentions.push(mention);
        }
    }
    s.composer_mentions = mentions;
    s.composer.text = new_text;
    s.composer.set_caret(caret);
    s.autocomplete.last_text = s.composer.text.clone();
    s.autocomplete.last_focus = caret;
    s.autocomplete.close_popup();
    s.autocomplete.dismissed = Some((s.composer.text.clone(), caret));
}

fn is_ctrl_letter(event: &KeyEvent, target: char) -> bool {
    (event.mods.ctrl || event.mods.cmd)
        && !event.mods.alt
        && matches!(&event.key, Key::Command(ch) if ch.eq_ignore_ascii_case(&target))
}

fn handle_autocomplete_key(s: &mut State, event: &KeyEvent) -> bool {
    if s.autocomplete.trigger.is_none() {
        return false;
    }
    let count = autocomplete_candidates(s).len();
    let plain = event.mods.is_empty();
    let previous = (plain && event.key == Key::Up) || is_ctrl_letter(event, 'p');
    let next = (plain && event.key == Key::Down) || is_ctrl_letter(event, 'n');
    if previous || next {
        if count > 0 {
            let current = s.autocomplete.selected.min(count - 1);
            s.autocomplete.selected = if previous {
                if current == 0 { count - 1 } else { current - 1 }
            } else if current + 1 >= count {
                0
            } else {
                current + 1
            };
        }
        return true;
    }
    if event.key == Key::Escape && plain {
        let text = s.composer.text.clone();
        let cursor = s.composer.focus.min(text.len());
        s.autocomplete.dismissed = Some((text, cursor));
        s.autocomplete.close_popup();
        return true;
    }
    if plain && (event.key == Key::Enter || event.key == Key::Tab) {
        if count == 0 {
            s.autocomplete.close_popup();
            return false;
        }
        let index = s.autocomplete.selected.min(count - 1);
        select_autocomplete_index(s, index);
        return true;
    }
    false
}

fn close_autocomplete(s: &mut State) {
    s.autocomplete.close_popup();
}

#[derive(Default)]
struct PromptAttachments {
    files: Vec<PromptFileAttachment>,
    agents: Vec<PromptAgentAttachment>,
    skills: Vec<PromptSkillAttachment>,
}

fn composer_attachments(
    mentions: &[ComposerMention],
    raw: &str,
    trim_start: usize,
    trim_end: usize,
) -> PromptAttachments {
    let mut attachments = PromptAttachments::default();
    for mention in mentions {
        if mention.start < trim_start || mention.end > trim_end {
            continue;
        }
        if raw.get(mention.start..mention.end) != Some(mention.token.as_str()) {
            continue;
        }
        let metadata = PromptMention {
            start: mention.start - trim_start,
            end: mention.end - trim_start,
            text: mention.token.clone(),
        };
        match &mention.kind {
            ComposerMentionKind::File { uri, name } => {
                attachments.files.push(PromptFileAttachment {
                    uri: uri.clone(),
                    name: Some(name.clone()),
                    mention: Some(metadata),
                });
            }
            ComposerMentionKind::Agent { name } => {
                attachments.agents.push(PromptAgentAttachment {
                    name: name.clone(),
                    mention: Some(metadata),
                });
            }
            ComposerMentionKind::Skill { id } => {
                attachments.skills.push(PromptSkillAttachment {
                    id: id.clone(),
                    mention: Some(metadata),
                });
            }
        }
    }
    attachments
}

fn parse_slash_head(text: &str) -> Option<(String, String)> {
    let rest = text.strip_prefix('/')?;
    if rest.is_empty() {
        return None;
    }
    match rest.find(char::is_whitespace) {
        Some(index) => {
            let name = &rest[..index];
            if name.is_empty() {
                return None;
            }
            Some((
                name.to_owned(),
                rest[index..].trim_start().to_owned(),
            ))
        }
        None => Some((rest.to_owned(), String::new())),
    }
}

fn dispatch(client: &EchochamberClient, request: &Request) -> Result<Payload, String> {
    match request {
        Request::Running => client
            .list_running()
            .map(Payload::Running)
            .map_err(|error| error.to_string()),
        Request::Projects => {
            let projects = client.list_projects().map_err(|error| error.to_string())?;
            let sessions = client.list_sessions().map_err(|error| error.to_string())?;
            let mut directories: HashSet<&str> = HashSet::new();
            let mut project_ids: HashSet<&str> = HashSet::new();
            for session in &sessions {
                directories.insert(session.location.directory.as_str());
                project_ids.insert(session.project_id.as_str());
            }
            let mut seen = HashSet::new();
            let projects: Vec<Project> = projects
                .into_iter()
                .filter(|project| {
                    directories.contains(project.canonical.as_str())
                        || project_ids.contains(project.id.as_str())
                })
                .filter(|project| seen.insert(project.canonical.clone()))
                .collect();
            let mut latest_by_id: HashMap<&str, f64> = HashMap::new();
            let mut latest_by_dir: HashMap<&str, f64> = HashMap::new();
            for session in &sessions {
                let Some(idle) = session.time.idle else {
                    continue;
                };
                for slot in [
                    latest_by_id.entry(session.project_id.as_str()).or_insert(idle),
                    latest_by_dir
                        .entry(session.location.directory.as_str())
                        .or_insert(idle),
                ] {
                    if idle > *slot {
                        *slot = idle;
                    }
                }
            }
            let mut latest_finished = HashMap::new();
            for project in &projects {
                let mut latest = latest_by_id.get(project.id.as_str()).copied();
                for directory in std::iter::once(project.canonical.as_str())
                    .chain(project.sandboxes.iter().map(String::as_str))
                {
                    if let Some(idle) = latest_by_dir.get(directory).copied() {
                        latest = Some(latest.map_or(idle, |current| current.max(idle)));
                    }
                }
                if let Some(idle) = latest {
                    latest_finished.insert(project.id.clone(), idle);
                }
            }
            Ok(Payload::Projects {
                projects,
                latest_finished,
            })
        }
        Request::ProjectSessions {
            project_id,
            directory,
        } => {
            let sessions = client
                .list_directory_sessions(directory)
                .map_err(|error| error.to_string())?;
            let mut items = Vec::with_capacity(sessions.len());
            for session in sessions {
                let latest_user = client
                    .latest_user_message_time(&session.id)
                    .ok()
                    .flatten();
                items.push(ProjectSession {
                    session,
                    latest_user,
                });
            }
            items.sort_by(|a, b| {
                b.latest_user
                    .unwrap_or(f64::NEG_INFINITY)
                    .total_cmp(&a.latest_user.unwrap_or(f64::NEG_INFINITY))
                    .then_with(|| b.session.time.updated.total_cmp(&a.session.time.updated))
            });
            Ok(Payload::ProjectSessions {
                project_id: project_id.clone(),
                sessions: items,
            })
        }
        Request::Session(session_id) => client
            .get_session(session_id)
            .map(|session| Payload::Session(Box::new(session)))
            .map_err(|error| error.to_string()),
        Request::Messages(session_id) => client
            .get_messages(session_id)
            .map(|messages| Payload::Messages {
                session_id: session_id.clone(),
                messages,
            })
            .map_err(|error| error.to_string()),
        Request::ContextUsage(session_id) => client
            .get_context_usage(session_id)
            .map(|usage| Payload::ContextUsage {
                session_id: session_id.clone(),
                usage,
            })
            .map_err(|error| error.to_string()),
        Request::ViewSession { session, idle } => client
            .mark_session_viewed(session, *idle)
            .map(|()| Payload::SessionViewed {
                session_id: session.clone(),
                idle: *idle,
            })
            .map_err(|error| error.to_string()),
        Request::Prompt { session, input } => client
            .send_prompt(session, input)
            .map(|()| Payload::Prompted)
            .map_err(|error| error.to_string()),
        Request::Command { session, input } => client
            .run_command(session, input)
            .map(|()| Payload::Prompted)
            .map_err(|error| error.to_string()),
        Request::AutocompleteCatalog { directory } => {
            let location = directory.as_deref();
            let commands = client
                .list_commands(location)
                .map_err(|error| error.to_string())?;
            let agents = client
                .list_agents(location)
                .map_err(|error| error.to_string())?;
            let skills = client
                .list_skills(location)
                .map_err(|error| error.to_string())?;
            let references = client
                .list_references(location)
                .map_err(|error| error.to_string())?;
            Ok(Payload::AutocompleteCatalog {
                directory: directory.clone(),
                commands,
                agents,
                skills,
                references,
            })
        }
        Request::AutocompleteFiles { directory, query } => client
            .find_files(directory.as_deref(), query)
            .map(|entries| Payload::AutocompleteFiles {
                directory: directory.clone(),
                query: query.clone(),
                entries,
            })
            .map_err(|error| error.to_string()),
        Request::SessionOptions { directory } => {
            let location = directory.as_deref();
            let agents = client
                .list_agents(location)
                .map_err(|error| error.to_string())?;
            let models = client
                .list_models(location)
                .map_err(|error| error.to_string())?;
            let default_model = client
                .default_model(location)
                .map_err(|error| error.to_string())?;
            let providers = client
                .list_providers(location)
                .map_err(|error| error.to_string())?;
            Ok(Payload::SessionOptions {
                directory: directory.clone(),
                agents,
                models,
                default_model,
                providers,
            })
        }
        Request::SwitchAgent { session, agent } => client
            .switch_agent(session, agent)
            .map(|()| Payload::AgentSwitched {
                session_id: session.clone(),
                agent: agent.clone(),
            })
            .map_err(|error| error.to_string()),
        Request::SwitchModel { session, model } => client
            .switch_model(session, model)
            .map(|()| Payload::ModelSwitched {
                session_id: session.clone(),
                model: model.clone(),
            })
            .map_err(|error| error.to_string()),
    }
}

fn worker(
    cmd_rx: Arc<Mutex<mpsc::Receiver<Cmd>>>,
    res_tx: mpsc::Sender<Res>,
    client: EchochamberClient,
    waker: Waker,
) {
    loop {
        let cmd = {
            let rx = cmd_rx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            rx.recv()
        };
        let Ok(cmd) = cmd else {
            break;
        };
        let result = dispatch(&client, &cmd.request);
        if res_tx.send(Res { cmd, result }).is_err() {
            break;
        }
        waker();
    }
}

fn setup(s: &mut State, waker: Waker) {
    let Some(services) = s.services.take() else {
        return;
    };
    let cmd_rx = Arc::new(Mutex::new(services.cmd_rx));
    for _ in 0..WORKERS {
        let cmd_rx = Arc::clone(&cmd_rx);
        let res_tx = services.res_tx.clone();
        let client = services.client.clone();
        let waker = waker.clone();
        thread::spawn(move || worker(cmd_rx, res_tx, client, waker));
    }
    s.image_cache = Some(ImageCache::new(waker));
    s.request(Request::Running);
    s.request(Request::Projects);
}

/// Assigns only when the value would render differently, so `poll` can report a change.
fn set_if_changed<T: PartialEq>(slot: &mut T, value: T, changed: &mut bool) {
    if *slot != value {
        *slot = value;
        *changed = true;
    }
}

fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    if !s.runtime_style_applied {
        s.runtime_style_applied = true;
        apply_font_families(&s.settings, tx);
        tx.set_color_scheme(if s.settings.dark {
            ColorScheme::Dark
        } else {
            ColorScheme::Light
        });
    }
    while let Ok(Res { cmd, result }) = s.res_rx.try_recv() {
        s.pending.remove(&cmd.id);
        let ok = result.is_ok();
        match result {
            Ok(Payload::Running(running)) => set_if_changed(&mut s.running, running, &mut changed),
            Ok(Payload::Projects {
                projects,
                latest_finished,
            }) => {
                set_if_changed(&mut s.projects, projects, &mut changed);
                set_if_changed(
                    &mut s.project_latest_finished,
                    latest_finished,
                    &mut changed,
                );
                let valid: HashSet<String> =
                    s.projects.iter().map(|project| project.id.clone()).collect();
                let expanded = s.expanded_projects.len();
                s.expanded_projects
                    .retain(|project_id| valid.contains(project_id));
                if s.expanded_projects.len() != expanded {
                    changed = true;
                }
                let sessions = s.project_sessions.len();
                s.project_sessions
                    .retain(|project_id, _| valid.contains(project_id));
                if s.project_sessions.len() != sessions {
                    changed = true;
                }
            }
            Ok(Payload::ProjectSessions {
                project_id,
                sessions,
            }) => {
                if s.expanded_projects.contains(&project_id) {
                    let entry = s.project_sessions.entry(project_id).or_default();
                    if *entry != sessions {
                        *entry = sessions;
                        changed = true;
                    }
                }
            }
            Ok(Payload::Session(session)) => {
                if s.open_session.as_deref() == Some(session.id.as_str()) {
                    let session_id = session.id.clone();
                    let unread_idle = session_is_unread(&session)
                        .then_some(session.time.idle)
                        .flatten();
                    set_if_changed(&mut s.session, Some(*session), &mut changed);
                    if let Some(idle) = unread_idle {
                        s.request(Request::ViewSession {
                            session: session_id,
                            idle,
                        });
                    }
                }
            }
            Ok(Payload::Messages {
                session_id,
                messages,
            }) => {
                if s.open_session.as_deref() == Some(session_id.as_str())
                    && s.messages != messages
                {
                    s.messages = messages;
                    s.sync_read_images();
                    ensure_focused_target_valid(s);
                    changed = true;
                }
            }
            Ok(Payload::ContextUsage { session_id, usage }) => {
                if s.open_session.as_deref() == Some(session_id.as_str()) {
                    set_if_changed(&mut s.context_usage, Some(usage), &mut changed);
                }
            }
            Ok(Payload::SessionViewed { session_id, idle }) => {
                if set_session_viewed(s, &session_id, idle) {
                    changed = true;
                }
            }
            Ok(Payload::Prompted) => {
                if let Request::Prompt { session, .. } | Request::Command { session, .. } =
                    &cmd.request
                {
                    s.enqueue(Request::Messages(session.clone()));
                    s.enqueue(Request::ContextUsage(session.clone()));
                }
                for project_id in s.expanded_projects.iter().cloned().collect::<Vec<_>>() {
                    s.request_project_sessions(&project_id);
                }
            }
            Ok(Payload::AutocompleteCatalog {
                directory,
                commands,
                agents,
                skills,
                references,
            }) => {
                if directory == composer_directory(s) {
                    let key = directory_key(&directory);
                    let catalog = &mut s.autocomplete;
                    if catalog.catalog_key.as_deref() != Some(key.as_str())
                        || catalog.commands != commands
                        || catalog.agents != agents
                        || catalog.skills != skills
                        || catalog.references != references
                    {
                        catalog.catalog_key = Some(key);
                        catalog.commands = commands;
                        catalog.agents = agents;
                        catalog.skills = skills;
                        catalog.references = references;
                        changed = true;
                    }
                }
            }
            Ok(Payload::AutocompleteFiles {
                directory,
                query,
                entries,
            }) => {
                let key = (directory_key(&directory), query);
                if s.autocomplete.files_key.as_ref() == Some(&key) {
                    let changed_files = s.autocomplete.files != entries
                        || s.autocomplete.files_pending
                        || s.autocomplete.files_failed;
                    s.autocomplete.files = entries;
                    s.autocomplete.files_pending = false;
                    s.autocomplete.files_failed = false;
                    if changed_files {
                        changed = true;
                    }
                }
            }
            Ok(Payload::SessionOptions {
                directory,
                agents,
                models,
                default_model,
                providers,
            }) => {
                if directory == composer_directory(s) {
                    let key = directory_key(&directory);
                    let options = &mut s.session_options;
                    let changed_options = options.key.as_deref() != Some(key.as_str())
                        || options.agents != agents
                        || options.models != models
                        || options.default_model != default_model
                        || options.providers != providers
                        || options.failed;
                    options.key = Some(key);
                    options.failed = false;
                    options.agents = agents;
                    options.models = models;
                    options.default_model = default_model;
                    options.providers = providers;
                    if changed_options {
                        changed = true;
                    }
                }
            }
            Ok(Payload::AgentSwitched { session_id, agent }) => {
                if s.open_session.as_deref() == Some(session_id.as_str())
                    && let Some(session) = s.session.as_mut()
                    && session.id == session_id
                    && session.agent.as_deref() != Some(agent.as_str())
                {
                    session.agent = Some(agent);
                    changed = true;
                }
            }
            Ok(Payload::ModelSwitched { session_id, model }) => {
                if s.open_session.as_deref() == Some(session_id.as_str())
                    && let Some(session) = s.session.as_mut()
                    && session.id == session_id
                    && session.model.as_ref() != Some(&model)
                {
                    session.model = Some(model);
                    changed = true;
                }
            }
            Err(error) => match &cmd.request {
                Request::AutocompleteFiles { directory, query } => {
                    let key = (directory_key(directory), query.clone());
                    if s.autocomplete.files_key.as_ref() == Some(&key) {
                        s.autocomplete.files_pending = false;
                        s.autocomplete.files_failed = true;
                        changed = true;
                    }
                }
                Request::SessionOptions { directory } => {
                    if directory == &composer_directory(s) {
                        let options = &mut s.session_options;
                        if !options.failed {
                            options.failed = true;
                            changed = true;
                        }
                    }
                }
                Request::ContextUsage(_) | Request::ViewSession { .. } => {}
                _ => {
                    if s.error.as_deref() != Some(error.as_str()) {
                        s.error = Some(error);
                        changed = true;
                    }
                }
            },
        }
        if ok && s.error.is_some() {
            s.error = None;
            changed = true;
        }
    }

    // Rune draws no frames at rest, so arm the next refresh with the runtime; otherwise a
    // session started outside the client would never reach the sidebar.
    if now - s.last_refresh >= REFRESH_SECS {
        s.last_refresh = now;
        s.request(Request::Running);
        s.request(Request::Projects);
        for project_id in s.expanded_projects.iter().cloned().collect::<Vec<_>>() {
            s.request_project_sessions(&project_id);
        }
        if let Some(session_id) = s.open_session.clone() {
            s.request(Request::Session(session_id.clone()));
            s.request(Request::Messages(session_id.clone()));
            s.request(Request::ContextUsage(session_id));
        }
    }
    tx.wake_at(s.last_refresh + REFRESH_SECS);

    if sync_autocomplete(s) {
        changed = true;
    }
    if sync_session_options(s) {
        changed = true;
    }

    changed
}

fn reset_shortcut_edits(s: &mut State) {
    for index in 0..ShortcutAction::COUNT {
        let action = ShortcutAction::ALL[index];
        s.shortcut_edits[index] = TextEdit::new(s.settings.shortcuts.spec(action).to_owned());
        s.shortcut_errors[index] = None;
    }
    s.compiled_shortcuts = compile_shortcuts(&s.settings.shortcuts);
}

fn validate_shortcut_edit(s: &mut State, action: ShortcutAction) {
    let index = action.index();
    let spec = s.shortcut_edits[index].text.trim();
    s.shortcut_errors[index] = spec.parse::<Keybind>().err().map(|error| error.to_string());
}

fn save_shortcut_settings(s: &mut State) {
    match save_settings(&s.settings) {
        Ok(()) => {
            if s.settings_error.as_deref().is_some_and(|error| {
                error.starts_with("Could not save settings")
                    || error.starts_with("Could not create settings")
            }) {
                s.settings_error = None;
            }
        }
        Err(error) => s.settings_error = Some(error),
    }
}

fn commit_shortcut_edit_inner(s: &mut State, action: ShortcutAction) -> bool {
    let index = action.index();
    let spec = s.shortcut_edits[index].text.trim().to_owned();
    match spec.parse::<Keybind>() {
        Ok(binding) => {
            s.shortcut_errors[index] = None;
            if s.settings.shortcuts.spec(action) == spec {
                return false;
            }
            s.settings.shortcuts.set(action, spec);
            s.compiled_shortcuts[index] = (!binding.chords().is_empty()).then_some(binding);
            true
        }
        Err(error) => {
            s.shortcut_errors[index] = Some(error.to_string());
            false
        }
    }
}

fn commit_shortcut_edit(s: &mut State, action: ShortcutAction, _tx: &mut Tx) {
    if commit_shortcut_edit_inner(s, action) {
        save_shortcut_settings(s);
    }
}

fn commit_all_shortcut_edits(s: &mut State) {
    let mut changed = false;
    for action in ShortcutAction::ALL {
        changed |= commit_shortcut_edit_inner(s, action);
    }
    if changed {
        save_shortcut_settings(s);
    }
}

fn open_settings(s: &mut State) {
    s.show_settings = true;
    s.media_grid_open = false;
    s.autocomplete.close_popup();
    s.session_options.close_popup();
    clear_inspect(s);
    s.focused_target = None;
    reset_shortcut_edits(s);
    s.pickers.theme.close();
    s.ensure_font_options();
    s.theme_files = discover_theme_files();
}

fn apply_settings_changes(s: &mut State, tx: &mut Tx) {
    s.styles = Styles::from_settings(&s.settings);
    let (app_theme, theme_error) = load_app_theme(&s.settings);
    s.app_theme = app_theme;
    s.compiled_shortcuts = compile_shortcuts(&s.settings.shortcuts);
    let save_error = save_settings(&s.settings).err();
    s.settings_error = theme_error.or(save_error);
    apply_font_families(&s.settings, tx);
    tx.set_color_scheme(if s.settings.dark {
        ColorScheme::Dark
    } else {
        ColorScheme::Light
    });
}

#[derive(Clone, Copy)]
enum SizeField {
    Ui,
    Conversation,
    Composer,
}

fn adjust_text_size(s: &mut State, delta: f32, tx: &mut Tx, field: SizeField) {
    let slot = match field {
        SizeField::Ui => &mut s.settings.ui_size,
        SizeField::Conversation => &mut s.settings.conversation_size,
        SizeField::Composer => &mut s.settings.composer_size,
    };
    *slot = clamp_text_size(*slot + delta, 13.0).round();
    apply_settings_changes(s, tx);
}

fn reset_settings(s: &mut State, tx: &mut Tx) {
    s.settings = AppSettings::default();
    reset_shortcut_edits(s);
    apply_settings_changes(s, tx);
    s.pickers.ui.close();
    s.pickers.composer.close();
    s.pickers.conversation.close();
    s.pickers.mono.close();
    s.pickers.theme.close();
}

fn reload_themes(s: &mut State, tx: &mut Tx) {
    s.theme_files = discover_theme_files();
    apply_settings_changes(s, tx);
}

fn open_session(s: &mut State, session_id: String) {
    s.show_settings = false;
    s.autocomplete.close_popup();
    s.session_options.close_popup();
    s.autocomplete.dismissed = None;
    s.open_session = Some(session_id.clone());
    s.session = None;
    s.messages.clear();
    s.context_usage = None;
    s.read_images.clear();
    s.image_overlay = None;
    s.media_grid_open = false;
    clear_inspect(s);
    s.focused_target = None;
    s.request(Request::Session(session_id.clone()));
    s.request(Request::Messages(session_id.clone()));
    s.request(Request::ContextUsage(session_id));
}

fn toggle_project(s: &mut State, project_id: String) {
    if s.expanded_projects.remove(&project_id) {
        s.project_sessions.remove(&project_id);
    } else {
        s.expanded_projects.insert(project_id.clone());
        s.request_project_sessions(&project_id);
    }
}

fn send_prompt(s: &mut State) {
    let Some(session_id) = s.open_session.clone() else {
        return;
    };
    let raw = s.composer.text.clone();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    let trim_start = raw.len() - raw.trim_start().len();
    let trim_end = trim_start + trimmed.len();
    let attachments = composer_attachments(&s.composer_mentions, &raw, trim_start, trim_end);
    let command = parse_slash_head(trimmed).filter(|(name, _)| {
        let directory = composer_directory(s);
        let key = directory_key(&directory);
        s.autocomplete.catalog_key.as_deref() == Some(key.as_str())
            && s.autocomplete
                .commands
                .iter()
                .any(|command| command.name == *name)
    });
    let text = trimmed.to_owned();
    s.composer.clear();
    s.composer_mentions.clear();
    s.autocomplete.last_text = s.composer.text.clone();
    s.autocomplete.last_focus = s.composer.focus;
    s.autocomplete.close_popup();
    s.autocomplete.dismissed = None;
    if let Some((name, arguments)) = command {
        let input = SessionCommandInput {
            name,
            text: arguments,
            files: attachments.files,
            agents: attachments.agents,
            skills: attachments.skills,
        };
        s.enqueue(Request::Command {
            session: session_id,
            input,
        });
    } else {
        let input = SessionPromptInput {
            text,
            files: attachments.files,
            agents: attachments.agents,
            skills: attachments.skills,
        };
        s.enqueue(Request::Prompt {
            session: session_id,
            input,
        });
    }
}

fn heading(label: &str, l: Look) -> El {
    let t = l.theme.t;
    row()
        .min_h(28.0)
        .px(10.0)
        .center_y()
        .child(text(label).font(l.styles.ui_title).color(t.text))
}

fn item(key: String, label: String, l: Look) -> El {
    let t = l.theme.t;
    row()
        .key(key)
        .min_h(32.0)
        .px(10.0)
        .center_y()
        .radius(6.0)
        .child(
            text(label)
                .font(l.styles.ui_body)
                .color(t.text)
                .grow(1.0)
                .min_w(0.0)
                .max_lines(1),
        )
}

fn running_sessions(running: &[Session], l: Look) -> El {
    let mut root = col();
    root = root.child(heading("Running", l));
    if running.is_empty() {
        root = root.child(note("No running sessions", l));
    }

    for session in running {
        let label = session.title.clone().unwrap_or_else(|| session.id.clone());
        let id = session.id.clone();
        let new_item = item(format!("session-{}", session.id), label, l)
            .on_press(move |s: &mut State| open_session(s, id.clone()));

        root = root.child(new_item);
    }
    root
}

fn session_is_unread(session: &Session) -> bool {
    session.time.idle.is_some_and(|idle| {
        session.time.viewed.is_none_or(|viewed| viewed < idle)
    })
}

/// Marks `idle` as viewed on matching cached sessions after the server accepts the view.
fn set_session_viewed(s: &mut State, session_id: &str, idle: f64) -> bool {
    let mut changed = false;
    let update = |session: &mut Session, changed: &mut bool| {
        if session.id == session_id
            && session.time.idle.is_some_and(|current| current <= idle)
            && session.time.viewed.is_none_or(|viewed| viewed < idle)
        {
            session.time.viewed = Some(idle);
            *changed = true;
        }
    };
    if let Some(session) = s.session.as_mut() {
        update(session, &mut changed);
    }
    for session in &mut s.running {
        update(session, &mut changed);
    }
    for items in s.project_sessions.values_mut() {
        for item in items {
            update(&mut item.session, &mut changed);
        }
    }
    changed
}

fn session_dot(session: &Session, running: bool, l: Look) -> El {
    let size = 8.0;
    if running {
        el()
            .size(size, size)
            .radius(size * 0.5)
            .fill(l.theme.accent)
            .a11y_hidden()
            .looping(LoopSpec::cycle(RUNNING_DOT_BLINK).essential(true))
    } else if session_is_unread(session) {
        el()
            .size(size, size)
            .radius(size * 0.5)
            .fill(l.theme.accent)
    } else {
        el()
            .size(size, size)
            .radius(size * 0.5)
            .fill(Color::TRANSPARENT)
            .border(1.5, l.theme.t.text_secondary)
    }
}

fn project_label(project: &Project) -> String {
    project
        .name
        .clone()
        .or_else(|| {
            Path::new(&project.canonical)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| project.canonical.clone())
}

fn project_is_pinned(s: &State, project_id: &str) -> bool {
    s.settings
        .pinned_projects
        .iter()
        .any(|pinned| pinned == project_id)
}

fn ordered_projects(s: &State) -> Vec<&Project> {
    let pinned_order: HashMap<&str, usize> = s
        .settings
        .pinned_projects
        .iter()
        .enumerate()
        .map(|(index, id)| (id.as_str(), index))
        .collect();
    let mut projects: Vec<&Project> = s.projects.iter().collect();
    projects.sort_by(|a, b| {
        match (
            pinned_order.get(a.id.as_str()),
            pinned_order.get(b.id.as_str()),
        ) {
            (Some(a_index), Some(b_index)) => return a_index.cmp(b_index),
            (Some(_), None) => return Ordering::Less,
            (None, Some(_)) => return Ordering::Greater,
            (None, None) => {}
        }
        let a_latest = s
            .project_latest_finished
            .get(&a.id)
            .copied()
            .unwrap_or(f64::NEG_INFINITY);
        let b_latest = s
            .project_latest_finished
            .get(&b.id)
            .copied()
            .unwrap_or(f64::NEG_INFINITY);
        b_latest
            .total_cmp(&a_latest)
            .then_with(|| {
                project_label(a)
                    .to_lowercase()
                    .cmp(&project_label(b).to_lowercase())
            })
            .then_with(|| a.id.cmp(&b.id))
    });
    projects
}

fn toggle_project_pin(s: &mut State, project_id: String) {
    if let Some(index) = s
        .settings
        .pinned_projects
        .iter()
        .position(|pinned| pinned == &project_id)
    {
        s.settings.pinned_projects.remove(index);
    } else {
        s.settings.pinned_projects.push(project_id);
    }
    if let Err(error) = save_settings(&s.settings) {
        s.settings_error = Some(error);
    }
}

fn open_project_menu(s: &mut State, tx: &mut Tx, project_id: String, press: PointerPress) {
    let pinned = project_is_pinned(s, &project_id);
    let menu = PopupMenu::new().item(PopupItem::new(
        "toggle-pin",
        if pinned { "Unpin project" } else { "Pin project" },
    ));
    tx.popup_menu(menu, press, move |s: &mut State, picked, _tx| {
        if picked == Some("toggle-pin") {
            toggle_project_pin(s, project_id.clone());
        }
    });
}

fn on_popup_menu(s: &mut State, request: PopupMenuRequest, _tx: &mut Tx) {
    s.popup_menu = Some(request);
}

fn projects_list(s: &State, l: Look) -> El {
    let t = l.theme.t;
    let mut root = col();
    root = root.child(heading("Projects", l));
    if s.projects.is_empty() {
        root = root.child(note("No projects", l));
    }
    for project in ordered_projects(s) {
        let label = project_label(project);
        let id = project.id.clone();
        let pinned = project_is_pinned(s, &id);
        let open = s.expanded_projects.contains(&id);
        let toggle_id = id.clone();
        let menu_id = id.clone();
        let mut row_el = row()
            .key(format!("project-{}", project.id))
            .min_h(32.0)
            .px(10.0)
            .gap(6.0)
            .center_y()
            .radius(6.0)
            .child(
                text(if open { "▾" } else { "▸" })
                    .font(l.styles.ui_label)
                    .color(t.text_secondary),
            )
            .child(
                text(label)
                    .font(l.styles.ui_body)
                    .color(t.text)
                    .grow(1.0)
                    .min_w(0.0)
                    .max_lines(1),
            );
        if pinned {
            row_el = row_el.child(
                el()
                    .key(format!("project-pin-{}", project.id))
                    .size(6.0, 6.0)
                    .radius(3.0)
                    .fill(l.theme.accent)
                    .a11y_hidden(),
            );
        }
        root = root.child(
            row_el
                .on_press(move |s: &mut State| toggle_project(s, toggle_id.clone()))
                .on_secondary_press(move |s: &mut State, press: PointerPress, tx: &mut Tx| {
                    open_project_menu(s, tx, menu_id.clone(), press);
                }),
        );
        if !open {
            continue;
        }
        match s.project_sessions.get(&id) {
            None => root = root.child(note("Loading…", l)),
            Some(items) if items.is_empty() => root = root.child(note("No sessions", l)),
            Some(items) => {
                let mut nested = col().w_full().min_w(0.0).gap(2.0).padding(4.0);
                for ps in items {
                    let session_id = ps.session.id.clone();
                    let session_label = ps
                        .session
                        .title
                        .clone()
                        .unwrap_or_else(|| ps.session.id.clone());
                    let running = s
                        .running
                        .iter()
                        .any(|session| session.id == ps.session.id);
                    nested = nested.child(
                        row()
                            .key(format!("project-session-{}-{}", id, ps.session.id))
                            .min_h(30.0)
                            .px(8.0)
                            .gap(6.0)
                            .center_y()
                            .radius(6.0)
                            .child(session_dot(&ps.session, running, l))
                            .child(
                                text(session_label)
                                    .font(l.styles.ui_body)
                                    .color(t.text)
                                    .grow(1.0)
                                    .min_w(0.0)
                                    .max_lines(1),
                            )
                            .on_press(move |s: &mut State| open_session(s, session_id.clone())),
                    );
                }
                root = root.child(nested);
            }
        }
    }
    root
}

fn note(label: &str, l: Look) -> El {
    row().padding(10.0).child(
        text(label.to_owned())
            .font(l.styles.ui_label)
            .color(l.theme.t.text_secondary)
            .max_lines(2),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TableAlign {
    Left,
    Right,
    Center,
}

enum MessagePart {
    Text(String),
    Table(String),
}

fn list_marker_range(line: &str, line_start: usize) -> Option<(usize, usize)> {
    let bytes = line.as_bytes();
    let rest = &bytes[line_start..];
    if rest.is_empty() {
        return None;
    }
    let next_is_space = |after: usize| {
        bytes
            .get(line_start + after)
            .is_none_or(|byte| *byte == b' ' || *byte == b'\t')
    };
    if matches!(rest[0], b'-' | b'*' | b'+') && next_is_space(1) {
        return Some((line_start, line_start + 1));
    }
    let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
    if digits > 0
        && matches!(rest.get(digits), Some(b'.' | b')'))
        && next_is_space(digits + 1)
    {
        return Some((line_start, line_start + digits + 1));
    }
    None
}

fn skip_code_span(line: &str, start: usize, end: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let ticks = bytes[start..end].iter().take_while(|byte| **byte == b'`').count();
    let mut index = start + ticks;
    while index < end {
        if bytes[index] == b'`' {
            let run = bytes[index..end].iter().take_while(|byte| **byte == b'`').count();
            if run == ticks {
                return Some(index + run);
            }
            index += run;
        } else {
            index += line[index..].chars().next().map_or(1, char::len_utf8);
        }
    }
    Some(start + ticks)
}

fn find_emphasis_close(
    line: &str,
    start: usize,
    end: usize,
    marker: u8,
    open_len: usize,
) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut index = start;
    while index < end {
        let byte = bytes[index];
        if byte == b'\\' {
            index += 1;
            if index < end {
                index += line[index..].chars().next().map_or(1, char::len_utf8);
            }
            continue;
        }
        if byte == b'`' {
            let next = skip_code_span(line, index, end)?;
            index = next;
            continue;
        }
        if byte == marker {
            let run = bytes[index..end].iter().take_while(|b| **b == marker).count();
            let closing = if open_len == 1 {
                run == 1
            } else {
                run >= open_len
            };
            if closing {
                let preceded_by_space = index == start
                    || line[..index]
                        .chars()
                        .next_back()
                        .is_some_and(char::is_whitespace);
                let after_word = marker == b'_'
                    && line[index + run..end]
                        .chars()
                        .next()
                        .is_some_and(char::is_alphanumeric);
                if !preceded_by_space && !after_word {
                    return Some(index);
                }
            }
            index += run;
            continue;
        }
        index += line[index..].chars().next().map_or(1, char::len_utf8);
    }
    None
}

fn scan_inline_emphasis(
    line: &str,
    line_offset: usize,
    mut index: usize,
    end: usize,
    spans: &mut Vec<Span>,
    theme: &AppTheme,
) {
    let bytes = line.as_bytes();
    while index < end {
        let byte = bytes[index];
        if byte == b'\\' {
            index += 1;
            if index < end {
                index += line[index..].chars().next().map_or(1, char::len_utf8);
            }
            continue;
        }
        if byte == b'`' {
            index = skip_code_span(line, index, end).unwrap_or(end);
            continue;
        }
        if byte == b'*' || byte == b'_' {
            let run = bytes[index..end].iter().take_while(|b| **b == byte).count();
            let open_len = if run >= 3 { 3 } else { run };
            let after_open = index + open_len;
            let preceded_by_word = index > 0
                && line[..index].chars().next_back().is_some_and(char::is_alphanumeric);
            let starts_with_space = after_open >= end
                || line[after_open..end]
                    .chars()
                    .next()
                    .is_some_and(char::is_whitespace);
            if starts_with_space || (byte == b'_' && preceded_by_word) {
                index += run;
                continue;
            }
            if let Some(close) = find_emphasis_close(line, after_open, end, byte, open_len) {
                let mut span = Span::new(
                    line_offset + index,
                    line_offset + close + open_len,
                );
                match open_len {
                    1 => {
                        span.italic = true;
                        span.color = theme.markdown_emph;
                    }
                    2 => {
                        span.weight = Some(700.0);
                        span.color = theme.markdown_strong;
                    }
                    _ => {
                        span.weight = Some(700.0);
                        span.italic = true;
                        span.color = theme.markdown_strong.or(theme.markdown_emph);
                    }
                }
                spans.push(span);
                scan_inline_emphasis(line, line_offset, after_open, close, spans, theme);
                index = close + open_len;
                continue;
            }
            index += run;
            continue;
        }
        index += line[index..].chars().next().map_or(1, char::len_utf8);
    }
}

fn extra_markdown_spans(body: &str, theme: &AppTheme) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let mut offset = 0usize;
    for line in body.split('\n') {
        let line_offset = offset;
        offset += line.len() + 1;
        if let Some((marker, count)) = fence {
            let trimmed = line.trim_start();
            if trimmed.chars().take_while(|ch| *ch == marker).count() >= count {
                fence = None;
            }
            continue;
        }
        if let Some(start) = fence_start(line) {
            fence = Some(start);
            continue;
        }
        let indent = line
            .bytes()
            .take_while(|byte| *byte == b' ' || *byte == b'\t')
            .count();
        let mut scan_start = indent;
        if let Some((start, end)) = list_marker_range(line, indent) {
            let ordered = line.as_bytes()[start].is_ascii_digit();
            let mut span = Span::new(line_offset + start, line_offset + end);
            span.color = Some(if ordered {
                theme
                    .markdown_list_enum
                    .or(theme.markdown_list)
                    .unwrap_or(theme.accent)
            } else {
                theme.markdown_list.unwrap_or(theme.accent)
            });
            span.weight = Some(600.0);
            spans.push(span);
            scan_start = end;
        }
        scan_inline_emphasis(
            line,
            line_offset,
            scan_start,
            line.len(),
            &mut spans,
            theme,
        );
    }
    spans
}

fn highlighted_text(key: String, body: &str, mono: bool, l: Look, width: f32) -> El {
    let base = Highlighter::builtin().shared_spans(
        Some("markdown"),
        body,
        &l.theme.syntax,
        0,
    );
    let mut spans = base.to_vec();
    spans.extend(extra_markdown_spans(body, &l.theme));
    let spans: Rc<[Span]> = rune::text::flatten_spans(&spans).into();
    let font = if mono {
        l.styles.conversation_mono
    } else {
        l.styles.conversation
    };
    text(body.to_owned())
        .key(key)
        .font(font)
        .color(l.theme.t.text)
        .selectable(true)
        .wrap_anywhere()
        .spans_shared(spans)
        .w_full()
        .min_w(0.0)
        .max_w(width.max(80.0))
}

fn markdown_style(l: Look, width: f32) -> rune_kit::MarkdownStyle {
    let t = l.theme.t;
    let conv = l.styles.conversation;
    let mono = l.styles.conversation_mono;
    let mut kit = settings_kit(l);
    kit.ty.body = conv;
    kit.ty.mono = mono;
    let heading = |scale: f32, weight: f32| TextStyle {
        size: conv.size * scale,
        weight,
        line_height: conv.size * scale * 1.25,
        ..conv
    };
    let mut style = rune_kit::MarkdownStyle::from_kit(&kit)
        .text(t.text)
        .muted(t.text_secondary)
        .link(l.theme.accent)
        .body_font(conv)
        .heading_font(1, heading(1.5, 700.0))
        .heading_font(2, heading(1.3, 650.0))
        .heading_font(3, heading(1.15, 600.0))
        .heading_font(4, heading(1.0, 600.0))
        .code_block_font(mono)
        .code_block(t.bg, t.card_border)
        .inline_code_bg(t.bg)
        .inline_code_text(l.theme.syntax.color(Syntax::String))
        .quote(t.card_border, 2.0, 12.0, t.text_secondary)
        .rule(t.separator)
        .table(t.card_border, t.bg)
        .table_header_text(t.text_secondary)
        .table_min_column((conv.size * 2.0).clamp(24.0, 72.0))
        .list((conv.size * 2.4).max(24.0), 4.0)
        .paragraph_margin(0.0, (conv.size * 0.7).max(6.0))
        .text_width(width.max(80.0))
        .syntax_theme(l.theme.syntax);
    if let Some(color) = l.theme.markdown_strong {
        style = style.strong_color(color);
    }
    style
}

fn rendered_markdown(key: String, body: &str, l: Look, width: f32) -> El {
    let style = markdown_style(l, width);
    let view = rune_kit::Markdown::new(body)
        .key(key)
        .selectable(true)
        .wrap_anywhere(true)
        .render(&style);
    col()
        .w_full()
        .min_w(0.0)
        .max_w(width.max(80.0))
        .child(view)
}

fn markdown_body(key: String, body: &str, l: Look, width: f32, mode: MarkdownMode) -> El {
    match mode {
        MarkdownMode::Highlight => highlighted(key, body, l, width),
        MarkdownMode::Render => rendered_markdown(key, body, l, width),
    }
}

fn split_table_row(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut in_code = false;
    let mut chars = trimmed.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek() == Some(&'|') {
            chars.next();
            cell.push('|');
        } else if ch == '`' {
            in_code = !in_code;
            cell.push(ch);
        } else if ch == '|' && !in_code {
            cells.push(cell.trim().to_owned());
            cell.clear();
        } else {
            cell.push(ch);
        }
    }
    cells.push(cell.trim().to_owned());
    if trimmed.starts_with('|') && cells.first().is_some_and(String::is_empty) {
        cells.remove(0);
    }
    if trimmed.ends_with('|') && cells.last().is_some_and(String::is_empty) {
        cells.pop();
    }
    cells
}

fn table_alignments(line: &str) -> Option<Vec<TableAlign>> {
    let cells = split_table_row(line);
    if cells.is_empty() {
        return None;
    }
    let mut aligns = Vec::with_capacity(cells.len());
    for cell in cells {
        let cell = cell.trim();
        if cell.is_empty() {
            return None;
        }
        let left = cell.starts_with(':');
        let right = cell.ends_with(':');
        let dashes = cell.trim_start_matches(':').trim_end_matches(':');
        if dashes.is_empty() || !dashes.chars().all(|ch| ch == '-') {
            return None;
        }
        aligns.push(match (left, right) {
            (true, true) => TableAlign::Center,
            (false, true) => TableAlign::Right,
            _ => TableAlign::Left,
        });
    }
    Some(aligns)
}

fn table_max_chars(width: f32, font: TextStyle) -> usize {
    let sample_width = |text: &str| {
        let count = text.chars().count();
        (count > 0).then(|| rune::text::advance(text, font) / count as f32)
    };
    let char_width = [sample_width("MMMM"), sample_width("────")]
        .into_iter()
        .flatten()
        .filter(|value| value.is_finite() && *value > 1.0)
        .fold(8.0_f32, f32::max);
    let columns = ((width.max(80.0) / char_width).floor() as usize).saturating_sub(1);
    columns.max(8)
}

fn wrap_cell(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![String::new()];
    }
    let mut rest = text.trim();
    if rest.is_empty() {
        return vec![String::new()];
    }
    let mut lines = Vec::new();
    while rest.chars().count() > width {
        let mut count = 0usize;
        let mut cut = rest.len();
        let mut last_space = None;
        for (index, ch) in rest.char_indices() {
            if count == width {
                cut = index;
                break;
            }
            if ch == ' ' {
                last_space = Some(index);
            }
            count += 1;
        }
        let (line, next) = if let Some(space) = last_space.filter(|space| *space > 0) {
            (&rest[..space], rest[space..].trim_start())
        } else {
            (&rest[..cut], &rest[cut..])
        };
        lines.push(line.trim_end().to_owned());
        if next.is_empty() {
            return lines;
        }
        rest = next;
    }
    lines.push(rest.to_owned());
    lines
}

fn format_stacked_table(header: &[String], rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    if rows.is_empty() {
        for name in header {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(name);
        }
        return out;
    }
    for (row_index, row) in rows.iter().enumerate() {
        if row_index > 0 {
            out.push_str("\n\n");
        }
        for (column, name) in header.iter().enumerate() {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            let value = row.get(column).map(String::as_str).unwrap_or("");
            out.push_str(&format!("{name}: {value}"));
        }
    }
    out
}

fn format_table(
    header: &[String],
    aligns: &[TableAlign],
    rows: &[Vec<String>],
    max_chars: usize,
) -> String {
    let columns = aligns.len().max(header.len());
    if columns == 0 {
        return String::new();
    }
    let budget = max_chars.saturating_sub(3 * columns + 1);
    if budget < columns {
        return format_stacked_table(header, rows);
    }
    let mut natural: Vec<usize> = vec![1; columns];
    let mut measure = |row: &[String]| {
        for (index, cell) in row.iter().enumerate().take(columns) {
            natural[index] = natural[index].max(cell.chars().count());
        }
    };
    measure(header);
    for row in rows {
        measure(row);
    }
    let total: usize = natural.iter().sum();
    let mut widths = if total <= budget {
        natural.clone()
    } else {
        let mut low = 1usize;
        let mut high = *natural.iter().max().unwrap_or(&1);
        while low < high {
            let mid = (low + high).div_ceil(2);
            let used: usize = natural.iter().map(|width| (*width).min(mid)).sum();
            if used <= budget {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        natural
            .iter()
            .map(|width| (*width).min(low))
            .collect()
    };
    let used: usize = widths.iter().sum();
    let mut remaining = budget.saturating_sub(used);
    for (index, width) in widths.iter_mut().enumerate() {
        if remaining == 0 {
            break;
        }
        if *width < natural[index] {
            *width += 1;
            remaining -= 1;
        }
    }
    let border = |left: &str, mid: &str, right: &str| -> String {
        let mut line = String::from(left);
        for (index, width) in widths.iter().enumerate() {
            if index > 0 {
                line.push_str(mid);
            }
            line.push_str(&"─".repeat(width + 2));
        }
        line.push_str(right);
        line
    };
    let format_line = |cells: &[String]| -> String {
        let mut line = String::from("│");
        for index in 0..columns {
            let cell = cells.get(index).map(String::as_str).unwrap_or("");
            let fill = widths[index].saturating_sub(cell.chars().count());
            let (before, after) = match aligns.get(index).copied().unwrap_or(TableAlign::Left) {
                TableAlign::Left => (0, fill),
                TableAlign::Right => (fill, 0),
                TableAlign::Center => (fill / 2, fill - fill / 2),
            };
            line.push(' ');
            line.push_str(&" ".repeat(before));
            line.push_str(cell);
            line.push_str(&" ".repeat(after));
            line.push_str(" │");
        }
        line
    };
    let wrap_row = |cells: &[String]| -> Vec<Vec<String>> {
        let wrapped: Vec<Vec<String>> = (0..columns)
            .map(|index| {
                let cell = cells.get(index).map(String::as_str).unwrap_or("");
                wrap_cell(cell, widths[index])
            })
            .collect();
        let height = wrapped.iter().map(Vec::len).max().unwrap_or(1);
        (0..height)
            .map(|line| {
                (0..columns)
                    .map(|column| {
                        wrapped[column]
                            .get(line)
                            .cloned()
                            .unwrap_or_default()
                    })
                    .collect()
            })
            .collect()
    };
    let mut out = String::new();
    out.push_str(&border("┌", "┬", "┐"));
    for line in wrap_row(header) {
        out.push('\n');
        out.push_str(&format_line(&line));
    }
    if rows.is_empty() {
        out.push('\n');
        out.push_str(&border("└", "┴", "┘"));
    } else {
        out.push('\n');
        out.push_str(&border("├", "┼", "┤"));
        for row in rows {
            for line in wrap_row(row) {
                out.push('\n');
                out.push_str(&format_line(&line));
            }
        }
        out.push('\n');
        out.push_str(&border("└", "┴", "┘"));
    }
    out
}

fn parse_table(
    lines: &[&str],
    start: usize,
    width: f32,
    font: TextStyle,
) -> Option<(String, usize)> {
    if start + 1 >= lines.len() {
        return None;
    }
    let header: Vec<String> = split_table_row(lines[start]);
    if header.is_empty() || !lines[start].contains('|') {
        return None;
    }
    let aligns = table_alignments(lines[start + 1])?;
    if aligns.len() != header.len() {
        return None;
    }
    let mut rows = Vec::new();
    let mut index = start + 2;
    while index < lines.len() {
        let line = lines[index];
        if line.trim().is_empty() || !line.contains('|') {
            break;
        }
        rows.push(split_table_row(line));
        index += 1;
    }
    Some((
        format_table(&header, &aligns, &rows, table_max_chars(width, font)),
        index,
    ))
}

fn fence_start(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start();
    let marker = trimmed.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|ch| *ch == marker).count();
    (count >= 3).then_some((marker, count))
}

fn message_parts(body: &str, width: f32, font: TextStyle) -> Vec<MessagePart> {
    let lines: Vec<&str> = body.split('\n').collect();
    let mut parts = Vec::new();
    let mut text = String::new();
    let mut any_table = false;
    let mut fence: Option<(char, usize)> = None;
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        if let Some((marker, count)) = fence {
            let trimmed = line.trim_start();
            if trimmed.chars().take_while(|ch| *ch == marker).count() >= count {
                fence = None;
            }
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(line);
            index += 1;
            continue;
        }
        if let Some(start) = fence_start(line) {
            fence = Some(start);
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(line);
            index += 1;
            continue;
        }
        if let Some((table, next)) = parse_table(&lines, index, width, font) {
            any_table = true;
            if !text.trim().is_empty() {
                parts.push(MessagePart::Text(std::mem::take(&mut text)));
            } else {
                text.clear();
            }
            parts.push(MessagePart::Table(table));
            index = next;
            continue;
        }
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(line);
        index += 1;
    }
    if !text.is_empty() {
        parts.push(MessagePart::Text(text));
    }
    if any_table {
        parts
    } else {
        vec![MessagePart::Text(body.to_owned())]
    }
}

fn highlighted(key: String, body: &str, l: Look, width: f32) -> El {
    let parts = message_parts(body, width, l.styles.conversation_mono);
    if parts.len() == 1
        && let MessagePart::Text(text) = &parts[0]
    {
        return highlighted_text(key, text, false, l, width);
    }
    let mut root = col().w_full().min_w(0.0).gap(8.0);
    for (index, part) in parts.iter().enumerate() {
        let part_key = format!("{key}:{index}");
        root = root.child(match part {
            MessagePart::Text(text) => highlighted_text(part_key, text, false, l, width),
            MessagePart::Table(table) => highlighted_text(part_key, table, true, l, width),
        });
    }
    root
}

fn focus_ring_overlay(key: &str, radius: f32, l: Look) -> El {
    el().key(format!("focus-ring-{key}"))
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .radius(radius)
        .outline(3.0, 1.0, l.theme.accent)
        .looping(LoopSpec::cycle(FOCUS_OUTLINE_BLINK))
        .inert()
}

fn clear_inspect(s: &mut State) {
    s.inspect_target = None;
    s.inspect_edit = TextEdit::default();
}

fn inspect_field(edit: &TextEdit, l: Look) -> El {
    let t = l.theme.t;
    let field = text_input(edit, l.styles.conversation)
        .key("inspect-field")
        .label("Message text")
        .read_only(true)
        .return_inserts_newline(true)
        .color(t.text)
        .w_full()
        .min_w(0.0)
        .padding(8.0)
        .radius(6.0)
        .fill(t.bg)
        .border(1.0, t.card_border)
        .on_edit(|s: &mut State| &mut s.inspect_edit)
        .on_focus_change(|s: &mut State, focused, _tx| {
            if !focused {
                clear_inspect(s);
            }
        });
    auto_grow(field, 1, 24)
        .key("inspect-scroll")
        .w_full()
        .min_w(0.0)
}

fn bubble(
    key: String,
    author: &str,
    author_icon: &'static Icon,
    is_user: bool,
    body: &str,
    l: Look,
    width: f32,
    markdown: MarkdownMode,
    focused: bool,
    inspected: Option<&TextEdit>,
) -> El {
    let t = l.theme.t;
    let content_width = (width - 24.0).max(80.0);
    let author_color = if is_user {
        l.theme.accent
    } else {
        t.text_secondary
    };
    let focus = focused.then(|| focus_ring_overlay(&key, 8.0, l));
    let mut card = col().w_full().min_w(0.0).gap(4.0).padding(12.0).radius(8.0);
    card = if is_user {
        card.fill(l.theme.accent.alpha(if l.theme.dark { 0.16 } else { 0.10 }))
            .border(1.0, l.theme.accent.alpha(0.45))
    } else {
        card.fill(t.card)
    };
    let focus_target = key.clone();
    let body = match inspected {
        Some(edit) => inspect_field(edit, l),
        None => markdown_body(key, body, l, content_width, markdown),
    };
    card = card
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(icon(author_icon, 14.0).color(author_color))
                .child(text(author).font(l.styles.ui_label).color(author_color)),
        )
        .child(body);
    if let Some(overlay) = focus {
        card = card.child(overlay);
    }
    card.on_press_with(Mods::ALT, move |s: &mut State, tx: &mut Tx| {
        set_focused_message(s, tx, focus_target.clone());
    })
}

fn fence(lang: &str, body: &str) -> String {
    let mut ticks = 3usize;
    let mut run = 0usize;
    for ch in body.chars() {
        if ch == '`' {
            run += 1;
            ticks = ticks.max(run + 1);
        } else {
            run = 0;
        }
    }
    let marker = "`".repeat(ticks);
    format!("{marker}{lang}\n{body}\n{marker}\n")
}

fn json_fence(value: &serde_json::Value) -> String {
    let pretty = serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
    fence("json", &pretty)
}

fn tool_output(state: &serde_json::Value) -> Option<String> {
    let mut text = String::new();
    if let Some(items) = state.get("content").and_then(|content| content.as_array()) {
        for item in items {
            if let Some(chunk) = item.get("text").and_then(|text| text.as_str()) {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                text.push_str(chunk);
            }
        }
    }
    if text.is_empty()
        && let Some(output) = state.get("output").and_then(|output| output.as_str())
    {
        text.push_str(output);
    }
    (!text.is_empty()).then_some(text)
}

fn tool_status(state: &serde_json::Value) -> &str {
    state.get("status").and_then(|status| status.as_str()).unwrap_or("")
}

fn tool_input(state: &serde_json::Value) -> Option<&serde_json::Value> {
    state.get("input")
}

fn input_str<'a>(input: Option<&'a serde_json::Value>, key: &str) -> Option<&'a str> {
    input?.get(key)?.as_str()
}

fn push_section(out: &mut String, section: &str) {
    if section.is_empty() {
        return;
    }
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str(section);
}

fn tool_markdown(part: &MessageContent) -> String {
    let name = part
        .extra
        .get("name")
        .and_then(|name| name.as_str())
        .unwrap_or("tool");
    let Some(state) = part.extra.get("state") else {
        return String::new();
    };
    let status = tool_status(state);
    let input = tool_input(state);
    let meta = state.get("metadata");
    let mut out = String::new();

    match name {
        "shell" | "bash" => {
            let command = input_str(input, "command").or_else(|| input_str(input, "cmd"));
            if let Some(command) = command {
                push_section(&mut out, &format!("**Command**\n\n{}", fence("bash", command)));
            } else if let Some(input) = input {
                push_section(&mut out, &format!("**Input**\n\n{}", json_fence(input)));
            }
            if let Some(timeout) = input.and_then(|i| i.get("timeout")).and_then(|v| v.as_u64()) {
                push_section(&mut out, &format!("_Timeout: {timeout} ms_"));
            }
            if status == "running" {
                push_section(&mut out, "_Running…_");
            }
            if let Some(exit) = meta
                .and_then(|m| m.get("exit"))
                .and_then(|exit| exit.as_i64())
                && exit != 0
            {
                push_section(&mut out, &format!("**Exit code:** `{exit}`"));
            }
            if meta
                .and_then(|m| m.get("truncated"))
                .and_then(|truncated| truncated.as_bool())
                == Some(true)
            {
                push_section(&mut out, "**Output truncated**");
            }
            match tool_output(state) {
                Some(output) => push_section(&mut out, &fence("text", &output)),
                None if status == "completed" => push_section(&mut out, "_No output._"),
                None => {}
            }
        }
        "edit" | "write" | "patch" | "apply_patch" => {
            let path = input_str(input, "path")
                .or_else(|| input_str(input, "filePath"))
                .or_else(|| input_str(input, "file"));
            if let Some(path) = path {
                push_section(&mut out, &format!("**`{path}`**"));
            }
            let mut patched = false;
            if let Some(files) = meta
                .and_then(|m| m.get("files"))
                .and_then(|files| files.as_array())
            {
                for file in files {
                    if let Some(patch) = file.get("patch").and_then(|patch| patch.as_str()) {
                        push_section(&mut out, &fence("diff", patch));
                        patched = true;
                    }
                }
            }
            if !patched
                && let (Some(old), Some(new)) = (
                    input_str(input, "oldString").or_else(|| input_str(input, "old_string")),
                    input_str(input, "newString").or_else(|| input_str(input, "new_string")),
                )
            {
                let mut diff = String::new();
                for line in old.lines() {
                    diff.push('-');
                    diff.push_str(line);
                    diff.push('\n');
                }
                for line in new.lines() {
                    diff.push('+');
                    diff.push_str(line);
                    diff.push('\n');
                }
                push_section(&mut out, &fence("diff", diff.trim_end()));
                patched = true;
            }
            if name == "write"
                && let Some(content) = input_str(input, "content")
            {
                let lang = path.and_then(lang_for_path).unwrap_or("text");
                push_section(&mut out, &fence(lang, content));
            }
            if status == "running" {
                push_section(&mut out, "_Running…_");
            }
            if !patched
                && let Some(output) = tool_output(state)
            {
                push_section(&mut out, &fence("text", &output));
            }
        }
        "read" => {
            if let Some(path) = input_str(input, "path").or_else(|| input_str(input, "filePath")) {
                push_section(&mut out, &format!("**`{path}`**"));
            }
            if let Some(output) = tool_output(state) {
                push_section(&mut out, &fence("text", &output));
            }
        }
        "grep" | "glob" | "list" | "ls" => {
            let mut query = Vec::new();
            if let Some(input) = input.and_then(|input| input.as_object()) {
                for (key, value) in input {
                    let value = value
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| value.to_string());
                    query.push(format!("- **{key}:** `{value}`"));
                }
            }
            if !query.is_empty() {
                push_section(&mut out, &query.join("\n"));
            }
            if status == "running" {
                push_section(&mut out, "_Running…_");
            }
            if let Some(output) = tool_output(state) {
                push_section(&mut out, &fence("text", &output));
            }
        }
        _ => {
            if let Some(input) = input {
                push_section(&mut out, &format!("**Input**\n\n{}", json_fence(input)));
            }
            if status == "running" {
                push_section(&mut out, "_Running…_");
            }
            if let Some(output) = tool_output(state) {
                push_section(&mut out, &fence("text", &output));
            }
            if let Some(metadata) = meta.and_then(|meta| meta.as_object()) {
                let mut rest = serde_json::Map::new();
                for (key, value) in metadata {
                    if matches!(
                        key.as_str(),
                        "status" | "exit" | "truncated" | "files" | "matches" | "shellID"
                    ) {
                        continue;
                    }
                    rest.insert(key.clone(), value.clone());
                }
                if !rest.is_empty() {
                    push_section(
                        &mut out,
                        &format!("**Metadata**\n\n{}", json_fence(&serde_json::Value::Object(rest))),
                    );
                }
            }
        }
    }

    if let Some(error) = state.get("error").and_then(|error| error.as_str())
        && !error.is_empty()
    {
        push_section(&mut out, &format!("**Error**\n\n{}", fence("text", error)));
    }
    if out.is_empty() && !matches!(status, "" | "completed") {
        push_section(&mut out, &format!("_{status}_"));
    }
    if out.is_empty() {
        out = json_fence(state);
    }
    out
}

fn tool_label(part: &MessageContent) -> String {
    let name = part
        .extra
        .get("name")
        .and_then(|name| name.as_str())
        .unwrap_or("tool");
    let input = part.extra.get("state").and_then(tool_input);
    match name {
        "shell" | "bash" => {
            let command = input_str(input, "command")
                .or_else(|| input_str(input, "cmd"))
                .and_then(|command| command.lines().next())
                .map(str::trim)
                .unwrap_or("");
            if command.is_empty() {
                "shell".to_owned()
            } else {
                let summary: String = command.chars().take(64).collect();
                format!("shell · {summary}")
            }
        }
        "edit" | "write" | "read" | "patch" | "apply_patch" => {
            let path = input_str(input, "path")
                .or_else(|| input_str(input, "filePath"))
                .or_else(|| input_str(input, "file"))
                .unwrap_or("");
            let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
            if file.is_empty() {
                name.to_owned()
            } else {
                format!("{name} · {file}")
            }
        }
        _ => format!("tool: {name}"),
    }
}

struct ReadImageItem<'a> {
    item_index: usize,
    name: &'a str,
    uri: &'a str,
}

fn read_image_key(message_id: &str, part_index: usize, item_index: usize) -> String {
    format!("{message_id}:{part_index}:{item_index}")
}

fn user_file_image_key(message_id: &str, file_index: usize) -> String {
    format!("user:{message_id}:file:{file_index}")
}

fn user_file_is_image(file: &Value) -> bool {
    file.get("mime")
        .and_then(Value::as_str)
        .is_some_and(|mime| mime.starts_with("image/"))
        || file
            .get("source")
            .and_then(|source| source.get("uri"))
            .and_then(Value::as_str)
            .is_some_and(|uri| uri.starts_with("data:image/"))
}

fn user_file_image_name(file: &Value) -> &str {
    file.get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or("image")
}

fn decode_user_file_image(file: &Value) -> Option<Vec<u8>> {
    if let Some(uri) = file
        .get("source")
        .and_then(|source| source.get("uri"))
        .and_then(Value::as_str)
        .filter(|uri| uri.starts_with("data:image/"))
    {
        return decode_data_uri(uri);
    }
    let mime = file
        .get("mime")
        .and_then(Value::as_str)
        .filter(|mime| mime.starts_with("image/"))?;
    let data = file.get("data").and_then(Value::as_str)?;
    decode_data_uri(&format!("data:{mime};base64,{data}"))
}

fn tool_image_items(part: &MessageContent) -> Vec<ReadImageItem<'_>> {
    let mut out = Vec::new();
    if part.kind != ContentKind::Tool {
        return out;
    }
    let Some(state) = part.extra.get("state") else {
        return out;
    };
    let fallback_name = state
        .get("input")
        .and_then(|input| input.get("path").or_else(|| input.get("filePath")))
        .and_then(Value::as_str)
        .unwrap_or("image");
    let Some(items) = state.get("content").and_then(Value::as_array) else {
        return out;
    };
    for (item_index, item) in items.iter().enumerate() {
        let mime = item.get("mime").and_then(Value::as_str).unwrap_or("");
        let Some(uri) = item
            .get("uri")
            .or_else(|| item.get("url"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        if !mime.starts_with("image/") && !uri.starts_with("data:image/") {
            continue;
        }
        if !uri.starts_with("data:image/") {
            continue;
        }
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(fallback_name);
        out.push(ReadImageItem {
            item_index,
            name,
            uri,
        });
    }
    out
}

fn read_image_items(part: &MessageContent) -> Vec<ReadImageItem<'_>> {
    if part.kind != ContentKind::Tool
        || part.extra.get("name").and_then(Value::as_str) != Some("read")
    {
        return Vec::new();
    }
    tool_image_items(part)
}

fn session_media_keys(messages: &[SessionMessage]) -> Vec<String> {
    let mut keys = Vec::new();
    let mut seen = HashSet::new();
    for message in messages {
        match message.kind {
            MessageKind::Assistant => {
                for (part_index, part) in message.content.iter().enumerate() {
                    for item in tool_image_items(part) {
                        let key = read_image_key(&message.id, part_index, item.item_index);
                        if seen.insert(key.clone()) {
                            keys.push(key);
                        }
                    }
                }
            }
            MessageKind::User => {
                let Some(files) = message.extra.get("files").and_then(Value::as_array) else {
                    continue;
                };
                for (file_index, file) in files.iter().enumerate() {
                    if !user_file_is_image(file) {
                        continue;
                    }
                    let key = user_file_image_key(&message.id, file_index);
                    if seen.insert(key.clone()) {
                        keys.push(key);
                    }
                }
            }
            _ => {}
        }
    }
    keys
}

fn read_image_keys(message_id: &str, part_index: usize, part: &MessageContent) -> Vec<String> {
    read_image_items(part)
        .into_iter()
        .map(|item| read_image_key(message_id, part_index, item.item_index))
        .collect()
}

fn decode_data_uri(uri: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    let rest = uri.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    if !meta
        .split(';')
        .any(|part| part.eq_ignore_ascii_case("base64"))
    {
        return None;
    }
    let engine = base64::engine::general_purpose::STANDARD;
    engine.decode(payload.as_bytes()).ok().or_else(|| {
        let cleaned: Vec<u8> = payload
            .bytes()
            .filter(|byte| !byte.is_ascii_whitespace())
            .collect();
        engine.decode(&cleaned).ok()
    })
}

fn open_image_overlay(s: &mut State, keys: Vec<String>, index: usize) {
    if keys.is_empty() {
        return;
    }
    let index = index.min(keys.len() - 1);
    let key = keys[index].clone();
    clear_inspect(s);
    s.focused_target = None;
    s.autocomplete.close_popup();
    s.session_options.close_popup();
    s.image_overlay = Some(ImageOverlay { keys, index });
    s.ensure_full_image(&key);
}

fn step_image_overlay(s: &mut State, delta: isize) {
    let Some(overlay) = s.image_overlay.as_mut() else {
        return;
    };
    let len = overlay.keys.len();
    if len < 2 {
        return;
    }
    overlay.index = (overlay.index as isize + delta).rem_euclid(len as isize) as usize;
    let key = overlay.keys[overlay.index].clone();
    s.ensure_full_image(&key);
}

fn close_image_overlay(s: &mut State) {
    s.image_overlay = None;
}

fn open_media_grid(s: &mut State) {
    clear_inspect(s);
    s.focused_target = None;
    s.autocomplete.close_popup();
    s.session_options.close_popup();
    s.media_grid_open = true;
}

fn close_media_grid(s: &mut State) {
    s.media_grid_open = false;
}

fn toggle_drawer(s: &mut State, key: String) {
    clear_inspect(s);
    if !s.open_blocks.remove(&key) {
        s.open_blocks.insert(key);
    }
    ensure_focused_target_valid(s);
}

fn drawer_header(
    key: &str,
    label: String,
    open: bool,
    kind: AgentStepKind,
    l: Look,
    focused: bool,
) -> El {
    let t = l.theme.t;
    let toggle = key.to_owned();
    let color = kind.color(l.theme.dark);
    let focus = focused.then(|| focus_ring_overlay(key, 6.0, l));
    let mut header = row()
        .key(format!("drawer-{key}"))
        .w_full()
        .min_w(0.0)
        .padding(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(color.alpha(if l.theme.dark { 0.12 } else { 0.14 }))
        .border(1.0, color.alpha(0.30))
        .child(
            text(if open { "▾" } else { "▸" })
                .font(l.styles.ui_label)
                .color(t.text_secondary),
        )
        .child(icon(kind.icon(), 14.0).color(color))
        .child(
            text(label)
                .font(l.styles.ui_label)
                .color(color)
                .grow(1.0)
                .min_w(0.0)
                .max_lines(1),
        )
        .on_press(move |s: &mut State| toggle_drawer(s, toggle.clone()))
        .on_press_with(Mods::ALT, {
            let target = key.to_owned();
            move |s: &mut State, tx: &mut Tx| set_focused_message(s, tx, target.clone())
        });
    if let Some(overlay) = focus {
        header = header.child(overlay);
    }
    header
}

fn image_thumbnails(s: &State, l: Look, prefix: &str, keys: &[String], focused: bool) -> El {
    let t = l.theme.t;
    let visible: Vec<&String> = keys
        .iter()
        .filter(|key| s.read_images.contains_key(*key))
        .collect();
    let overlay_keys = Rc::new(
        visible
            .iter()
            .map(|key| (*key).clone())
            .collect::<Vec<String>>(),
    );
    let mut strip = row()
        .key(format!("thumbs-{prefix}"))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .px(8.0)
        .py(2.0)
        .flex_wrap()
        .center_y();
    for (index, key) in visible.into_iter().enumerate() {
        let Some(asset) = s.read_images.get(key) else {
            continue;
        };
        let open_keys = Rc::clone(&overlay_keys);
        let label = format!("View image {}", asset.name);
        let focus_target = prefix.to_owned();
        strip = strip.child(
            el()
                .key(format!("thumb-{prefix}-{index}"))
                .size(IMAGE_THUMB_W, IMAGE_THUMB_H)
                .radius(6.0)
                .fill(t.bg)
                .border(1.0, t.card_border)
                .pixels_fit(asset.thumb.pixels(), SurfaceFit::Fit)
                .label(label)
                .on_press(move |s: &mut State| {
                    open_image_overlay(s, open_keys.as_ref().clone(), index);
                })
                .on_press_with(Mods::ALT, move |s: &mut State, tx: &mut Tx| {
                    set_focused_message(s, tx, focus_target.clone());
                }),
        );
    }
    if !focused {
        return strip;
    }
    let mut wrap = col()
        .key(format!("thumbs-focus-{prefix}"))
        .w_full()
        .min_w(0.0)
        .child(strip);
    wrap = wrap.child(focus_ring_overlay(&format!("thumbs-{prefix}"), 6.0, l));
    wrap
}

fn overlay_icon_button(key: &str, label: &str, glyph: &'static Icon, l: Look) -> El {
    let t = l.theme.t;
    el()
        .key(key)
        .role("button")
        .label(label.to_owned())
        .size(44.0, 44.0)
        .center()
        .radius(22.0)
        .fill(t.card)
        .border(1.0, t.card_border)
        .hover(t.hover)
        .press(t.press)
        .focusable(true)
        .child(icon(glyph, 20.0).color(t.text))
}

fn image_overlay_view(
    s: &State,
    l: Look,
    window_width: f32,
    window_height: f32,
) -> Option<El> {
    let overlay = s.image_overlay.as_ref()?;
    let count = overlay.keys.len();
    if count == 0 {
        return None;
    }
    let index = overlay.index.min(count - 1);
    let key = overlay.keys.get(index)?;
    let asset = s.read_images.get(key)?;
    let t = l.theme.t;
    let picture = asset
        .full
        .as_ref()
        .filter(|image| image.is_ready())
        .unwrap_or(&asset.thumb);
    let size = picture
        .intrinsic_size()
        .or_else(|| {
            picture
                .size()
                .map(|[width, height]| [width as f32, height as f32])
        })
        .unwrap_or([16.0, 9.0]);
    let ratio = (size[0] / size[1].max(1.0)).clamp(0.01, 100.0);
    let avail_w = (window_width - 160.0).max(120.0);
    let avail_h = (window_height - 160.0).max(120.0);
    let (image_w, image_h) = if avail_w / avail_h > ratio {
        (avail_h * ratio, avail_h)
    } else {
        (avail_w, avail_w / ratio)
    };
    let image_x = ((window_width - image_w) * 0.5).max(0.0);
    let image_y = ((window_height - image_h) * 0.5).max(0.0);
    let mut root = el()
        .key("image-overlay")
        .role("dialog")
        .label(format!("Image {} of {}: {}", index + 1, count, asset.name))
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .focusable(true)
        .no_focus_ring()
        .instant_changes()
        .transition(Transition::none())
        .modal_tx(true, |s: &mut State, _| close_image_overlay(s))
        .on_key(|s: &mut State, event: &KeyEvent, _tx: &mut Tx| match event.key {
            Key::Left => {
                step_image_overlay(s, -1);
                true
            }
            Key::Right => {
                step_image_overlay(s, 1);
                true
            }
            _ => false,
        });
    root = root.child(
        el()
            .key("image-overlay-backdrop")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(Color::BLACK.alpha(if l.theme.dark { 0.82 } else { 0.72 }))
            .on_background_press(close_image_overlay)
            .transition(Transition::none()),
    );
    root = root.child(
        el()
            .key("image-overlay-picture")
            .absolute(image_x, image_y)
            .size(image_w, image_h)
            .radius(8.0)
            .fill(t.bg)
            .pixels_fit(picture.pixels(), SurfaceFit::Fit)
            .no_window_drag()
            .transition(Transition::none()),
    );
    if count > 1 {
        let nav_y = ((window_height - 44.0) * 0.5).max(8.0);
        root = root
            .child(
                overlay_icon_button(
                    "image-overlay-prev",
                    "Previous image",
                    &ICON_CHEVRON_LEFT,
                    l,
                )
                .absolute(16.0, nav_y)
                .on_press(|s: &mut State| step_image_overlay(s, -1)),
            )
            .child(
                overlay_icon_button(
                    "image-overlay-next",
                    "Next image",
                    &ICON_CHEVRON_RIGHT,
                    l,
                )
                .absolute((window_width - 60.0).max(16.0), nav_y)
                .on_press(|s: &mut State| step_image_overlay(s, 1)),
            )
            .child(
                row()
                    .key("image-overlay-counter")
                    .absolute(0.0, (window_height - 56.0).max(8.0))
                    .w_full()
                    .justify_center()
                    .child(
                        row()
                            .px(10.0)
                            .py(4.0)
                            .radius(14.0)
                            .fill(t.card)
                            .border(1.0, t.card_border)
                            .child(
                                text(format!("{} / {}", index + 1, count))
                                    .font(l.styles.ui_label)
                                    .color(t.text),
                            ),
                    ),
            );
    }
    root = root.child(
        overlay_icon_button("image-overlay-close", "Close image", &ICON_CLOSE, l)
            .absolute((window_width - 60.0).max(16.0), 16.0)
            .autofocus()
            .on_press(|s: &mut State| close_image_overlay(s)),
    );
    Some(root)
}

fn media_grid_view(
    s: &State,
    l: Look,
    window_width: f32,
    window_height: f32,
) -> Option<El> {
    if !s.media_grid_open {
        return None;
    }
    let t = l.theme.t;
    let keys: Vec<String> = session_media_keys(&s.messages)
        .into_iter()
        .filter(|key| s.read_images.contains_key(key))
        .collect();
    let panel_w = (window_width - 64.0).max(240.0).min(920.0);
    let panel_h = (window_height - 64.0).max(200.0).min(680.0);
    let panel_x = ((window_width - panel_w) * 0.5).max(0.0);
    let panel_y = ((window_height - panel_h) * 0.5).max(0.0);
    let close = el()
        .key("media-grid-close")
        .role("button")
        .label("Close media")
        .size(32.0, 32.0)
        .center()
        .radius(6.0)
        .fill(Color::TRANSPARENT)
        .hover(t.hover)
        .press(t.press)
        .focusable(true)
        .autofocus()
        .child(icon(&ICON_CLOSE, 16.0).color(t.text))
        .on_press(|s: &mut State| close_media_grid(s));
    let header = row()
        .key("media-grid-header")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(text("Media").font(l.styles.ui_title).color(t.text))
        .child(
            text(format!("{}", keys.len()))
                .font(l.styles.ui_label)
                .color(t.text_secondary),
        )
        .child(el().grow(1.0))
        .child(close);
    let mut scroll = col()
        .key("media-grid-scroll")
        .w_full()
        .min_w(0.0)
        .shrink()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default());
    if keys.is_empty() {
        scroll = scroll.child(note("No media in this session", l));
    } else {
        let overlay_keys = Rc::new(keys.clone());
        let mut grid = row()
            .key("media-grid-items")
            .w_full()
            .min_w(0.0)
            .gap(10.0)
            .flex_wrap();
        for (index, key) in keys.into_iter().enumerate() {
            let Some(asset) = s.read_images.get(&key) else {
                continue;
            };
            let open_keys = Rc::clone(&overlay_keys);
            let label = format!("View image {}", asset.name);
            grid = grid.child(
                el()
                    .key(format!("media-grid-item-{index}"))
                    .size(MEDIA_TILE_W, MEDIA_TILE_H)
                    .radius(8.0)
                    .fill(t.bg)
                    .border(1.0, t.card_border)
                    .pixels_fit(asset.thumb.pixels(), SurfaceFit::Fit)
                    .label(label)
                    .on_press(move |s: &mut State| {
                        close_media_grid(s);
                        open_image_overlay(s, open_keys.as_ref().clone(), index);
                    }),
            );
        }
        scroll = scroll.child(grid);
    }
    let panel = col()
        .key("media-grid")
        .absolute(panel_x, panel_y)
        .w(panel_w)
        .h(panel_h)
        .min_w(0.0)
        .min_h(0.0)
        .padding(16.0)
        .gap(12.0)
        .radius(12.0)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(8.0, 24.0, t.shadow)
        .shadow(0.0, 1.0, t.edge)
        .child(header)
        .child(scroll);
    let mut root = el()
        .key("media-grid-overlay")
        .role("dialog")
        .label("Session media")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .focusable(true)
        .no_focus_ring()
        .instant_changes()
        .transition(Transition::none())
        .modal_tx(true, |s: &mut State, _| close_media_grid(s));
    root = root.child(
        el()
            .key("media-grid-backdrop")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(Color::BLACK.alpha(if l.theme.dark { 0.82 } else { 0.72 }))
            .on_background_press(close_media_grid)
            .transition(Transition::none()),
    );
    root = root.child(panel);
    Some(root)
}

/// A collapsed step. Its markdown body is built only while open so large groups stay cheap.
fn drawer(
    key: String,
    label: String,
    open: bool,
    kind: AgentStepKind,
    l: Look,
    width: f32,
    markdown: MarkdownMode,
    extra: Option<El>,
    focused: bool,
    inspected: Option<&TextEdit>,
    body: impl FnOnce() -> String,
) -> El {
    let t = l.theme.t;
    let header = drawer_header(&key, label, open || inspected.is_some(), kind, l, focused);
    let mut block = col()
        .key(key.clone())
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(header);
    if let Some(extra) = extra {
        block = block.child(extra);
    }
    if let Some(edit) = inspected {
        block = block.child(
            col()
                .w_full()
                .min_w(0.0)
                .padding(12.0)
                .radius(6.0)
                .fill(t.card)
                .child(inspect_field(edit, l)),
        );
    } else if open {
        let body = body();
        if !body.trim().is_empty() {
            let body_width = (width - 24.0).max(80.0);
            block = block.child(
                col()
                    .w_full()
                    .min_w(0.0)
                    .padding(12.0)
                    .radius(6.0)
                    .fill(t.card)
                    .child(markdown_body(
                        format!("md-{key}"),
                        &body,
                        l,
                        body_width,
                        markdown,
                    )),
            );
        }
    }
    block
}

fn group_label(parts: &[&MessageContent]) -> String {
    let mut details = Vec::new();
    let mut thinking = 0usize;
    let mut tools: Vec<(String, usize)> = Vec::new();
    for part in parts {
        match part.kind {
            ContentKind::Reasoning => thinking += 1,
            ContentKind::Tool => {
                let name = part
                    .extra
                    .get("name")
                    .and_then(|name| name.as_str())
                    .unwrap_or("tool");
                if let Some((_, count)) = tools.iter_mut().find(|(tool, _)| tool == name) {
                    *count += 1;
                } else {
                    tools.push((name.to_owned(), 1));
                }
            }
            _ => {}
        }
    }
    tools.sort_by(|a, b| a.0.cmp(&b.0));
    if thinking > 0 {
        details.push(if thinking == 1 {
            "thinking".to_owned()
        } else {
            format!("thinking ×{thinking}")
        });
    }
    for (name, count) in tools {
        details.push(if count == 1 {
            name
        } else {
            format!("{name} ×{count}")
        });
    }
    let count = parts
        .iter()
        .filter(|part| matches!(part.kind, ContentKind::Reasoning | ContentKind::Tool))
        .count();
    if count > 1 {
        format!("{count} steps · {}", details.join(" · "))
    } else {
        details.join(" · ")
    }
}

fn flush_pending(
    rows: &mut Vec<ConversationRow>,
    messages: &[SessionMessage],
    pending: &mut Vec<PartRef>,
    key: &mut Option<String>,
) {
    if pending.is_empty() {
        return;
    }
    let contents: Vec<&MessageContent> = pending
        .iter()
        .filter_map(|part| {
            messages
                .get(part.message)
                .and_then(|message| message.content.get(part.part))
        })
        .collect();
    let label = group_label(&contents);
    let group_key = key.take().unwrap_or_default();
    rows.push(ConversationRow {
        key: group_key,
        kind: ConversationRowKind::Group {
            parts: std::mem::take(pending),
            label,
        },
    });
}

fn finish_turn_images(
    rows: &mut Vec<ConversationRow>,
    turn_start: usize,
    turn_id: &mut Option<String>,
    turn_images: &mut Vec<String>,
) {
    if turn_images.is_empty() {
        turn_id.take();
        return;
    }
    let id = turn_id
        .take()
        .unwrap_or_else(|| format!("turn-{}", rows.len()));
    let images = std::mem::take(turn_images);
    let start = turn_start.min(rows.len());
    let insert_at = rows[start..]
        .iter()
        .rposition(|row| matches!(row.kind, ConversationRowKind::AssistantText { .. }))
        .map_or(rows.len(), |offset| start + offset);
    rows.insert(
        insert_at,
        ConversationRow {
            key: format!("images-{id}"),
            kind: ConversationRowKind::Images { keys: images },
        },
    );
}

fn structured_error_text(error: &Value) -> Option<String> {
    if let Some(message) = error
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|message| !message.is_empty())
    {
        return Some(message.to_owned());
    }
    if let Some(kind) = error
        .get("type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|kind| !kind.is_empty())
    {
        return Some(kind.to_owned());
    }
    (!error.is_null()).then(|| error.to_string())
}

fn described_author(base: &str, message: &SessionMessage) -> String {
    match message
        .extra
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|description| !description.is_empty())
    {
        Some(description) => format!("{base} · {description}"),
        None => base.to_owned(),
    }
}

fn shell_command(message: &SessionMessage) -> &str {
    message
        .extra
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn shell_status(message: &SessionMessage) -> &str {
    message
        .extra
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn shell_exit_text(message: &SessionMessage) -> Option<String> {
    match message.extra.get("exit") {
        Some(Value::Number(number)) => Some(number.to_string()),
        Some(Value::String(exit)) => Some(exit.clone()),
        _ => None,
    }
}

fn shell_output(message: &SessionMessage) -> Option<&str> {
    message
        .extra
        .get("output")
        .and_then(|output| output.get("output"))
        .and_then(Value::as_str)
}

fn shell_truncated(message: &SessionMessage) -> bool {
    message
        .extra
        .get("output")
        .and_then(|output| output.get("truncated"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn shell_label(message: &SessionMessage) -> String {
    let command = shell_command(message)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let mut label = if command.is_empty() {
        "shell".to_owned()
    } else {
        let summary: String = command.chars().take(64).collect();
        format!("shell · {summary}")
    };
    match shell_status(message) {
        "running" => label.push_str(" · running"),
        "timeout" => label.push_str(" · timeout"),
        "killed" => label.push_str(" · killed"),
        "exited" => {
            if let Some(exit) = shell_exit_text(message)
                && exit != "0"
            {
                label.push_str(&format!(" · exit {exit}"));
            }
        }
        status if !status.is_empty() => label.push_str(&format!(" · {status}")),
        _ => {}
    }
    label
}

fn shell_markdown(message: &SessionMessage) -> String {
    let mut out = String::new();
    let command = shell_command(message);
    let status = shell_status(message);
    if !command.trim().is_empty() {
        push_section(&mut out, &format!("**Command**\n\n{}", fence("bash", command)));
    }
    if status == "running" {
        push_section(&mut out, "_Running…_");
    } else if let Some(exit) = shell_exit_text(message) {
        push_section(&mut out, &format!("**Exit code:** `{exit}`"));
    }
    if matches!(status, "timeout" | "killed") {
        push_section(&mut out, &format!("**Status:** `{status}`"));
    }
    if shell_truncated(message) {
        push_section(&mut out, "**Output truncated**");
    }
    if let Some(output) = shell_output(message).filter(|output| !output.is_empty()) {
        push_section(&mut out, &fence("text", output));
    } else if status == "exited" {
        push_section(&mut out, "_No output._");
    }
    if out.is_empty() {
        out = json_fence(&Value::Object(message.extra.clone()));
    }
    out
}

fn skill_label(message: &SessionMessage) -> String {
    let name = message
        .extra
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .or_else(|| {
            message
                .extra
                .get("skill")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
        })
        .unwrap_or("skill");
    format!("Skill · {name}")
}

fn model_ref_text(model: &Value) -> Option<String> {
    let id = model.get("id").and_then(Value::as_str).unwrap_or("").trim();
    let provider = model
        .get("providerID")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let base = match (provider.is_empty(), id.is_empty()) {
        (true, true) => return None,
        (true, false) => id.to_owned(),
        (false, true) => provider.to_owned(),
        (false, false) => format!("{provider}/{id}"),
    };
    let variant = model
        .get("variant")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|variant| !variant.is_empty() && *variant != "default");
    Some(match variant {
        Some(variant) => format!("{base} ({variant})"),
        None => base,
    })
}

fn agent_switched_label(message: &SessionMessage) -> String {
    let agent = message
        .extra
        .get("agent")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let mut label = format!("Agent switched to {agent}");
    if let Some(previous) = message
        .extra
        .get("previous")
        .and_then(Value::as_str)
        .filter(|previous| !previous.is_empty() && *previous != agent)
    {
        label.push_str(&format!(" · from {previous}"));
    }
    label
}

fn model_switched_label(message: &SessionMessage) -> String {
    let current = message
        .extra
        .get("model")
        .and_then(model_ref_text)
        .unwrap_or_else(|| "unknown".to_owned());
    let mut label = format!("Model switched to {current}");
    if let Some(previous) = message
        .extra
        .get("previous")
        .and_then(model_ref_text)
        .filter(|previous| *previous != current)
    {
        label.push_str(&format!(" · from {previous}"));
    }
    label
}

fn location_switched_label(message: &SessionMessage) -> String {
    let directory = message
        .extra
        .get("location")
        .and_then(|location| {
            location
                .get("directory")
                .and_then(Value::as_str)
                .or_else(|| location.as_str())
        })
        .unwrap_or("")
        .trim();
    let subpath = message
        .extra
        .get("subpath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|subpath| !subpath.is_empty());
    let target = match (directory.is_empty(), subpath) {
        (true, Some(subpath)) => subpath.to_owned(),
        (false, Some(subpath)) => {
            format!("{}/{}", directory.trim_end_matches('/'), subpath.trim_start_matches('/'))
        }
        (true, None) => String::new(),
        (false, None) => directory.to_owned(),
    };
    let mut label = if target.is_empty() {
        "Location switched".to_owned()
    } else {
        format!("Location switched to {target}")
    };
    if let Some(previous) = message
        .extra
        .get("previous")
        .and_then(|previous| previous.get("location"))
        .and_then(|location| {
            location
                .get("directory")
                .and_then(Value::as_str)
                .or_else(|| location.as_str())
        })
        .filter(|previous| !previous.is_empty() && *previous != target)
    {
        label.push_str(&format!(" · from {previous}"));
    }
    label
}

fn compaction_status(message: &SessionMessage) -> &str {
    message
        .extra
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn compaction_label(message: &SessionMessage) -> String {
    let mut label = "Compaction".to_owned();
    let status = compaction_status(message);
    if !status.is_empty() {
        label.push_str(&format!(" · {status}"));
    }
    if let Some(reason) = message
        .extra
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
    {
        label.push_str(&format!(" · {reason}"));
    }
    label
}

fn compaction_body(message: &SessionMessage) -> String {
    let mut out = String::new();
    if let Some(summary) = message
        .extra
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim_end)
        .filter(|summary| !summary.trim().is_empty())
    {
        out.push_str(summary);
    }
    if let Some(error) = message.extra.get("error").and_then(structured_error_text) {
        push_section(&mut out, &format!("**Error**\n\n{}", fence("text", &error)));
    }
    if out.is_empty() && compaction_status(message) == "running" {
        out.push_str("_Compacting…_");
    }
    out
}

fn idle_outcome(message: &SessionMessage) -> &str {
    message
        .extra
        .get("outcome")
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn idle_label(message: &SessionMessage) -> String {
    let outcome = idle_outcome(message);
    let mut label = match outcome {
        "succeeded" => "Turn succeeded".to_owned(),
        "failed" => "Turn failed".to_owned(),
        "interrupted" => "Turn interrupted".to_owned(),
        "" => "Turn ended".to_owned(),
        other => format!("Turn ended · {other}"),
    };
    if let Some(error) = message.extra.get("error").and_then(structured_error_text) {
        label.push_str(&format!(" · {error}"));
    }
    label
}

fn assistant_other_body(part: &MessageContent) -> String {
    if let Some(text) = part
        .text
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    {
        return text.to_owned();
    }
    serde_json::to_string_pretty(&Value::Object(part.extra.clone()))
        .unwrap_or_else(|_| "{}".to_owned())
}

fn other_message_body(message: &SessionMessage) -> String {
    if let Some(text) = message
        .text
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    {
        return text.to_owned();
    }
    let mut object = message.extra.clone();
    if !message.content.is_empty()
        && let Ok(content) = serde_json::to_value(&message.content)
    {
        object.insert("content".to_owned(), content);
    }
    serde_json::to_string_pretty(&Value::Object(object)).unwrap_or_else(|_| "{}".to_owned())
}

fn conversation_descriptors(messages: &[SessionMessage]) -> Vec<ConversationRow> {
    let mut rows = Vec::new();
    let mut pending: Vec<PartRef> = Vec::new();
    let mut pending_key: Option<String> = None;
    let mut turn_images: Vec<String> = Vec::new();
    let mut turn_id: Option<String> = None;
    let mut turn_start = 0usize;

    for (message_index, message) in messages.iter().enumerate() {
        match message.kind {
            MessageKind::User => {
                flush_pending(&mut rows, messages, &mut pending, &mut pending_key);
                finish_turn_images(&mut rows, turn_start, &mut turn_id, &mut turn_images);
                turn_start = rows.len();
                turn_id = Some(message.id.clone());
                if message.text.is_some() {
                    rows.push(ConversationRow {
                        key: format!("user-{}", message.id),
                        kind: ConversationRowKind::User {
                            message: message_index,
                        },
                    });
                }
            }
            MessageKind::Assistant => {
                if turn_id.is_none() {
                    turn_id = Some(message.id.clone());
                }
                for (part_index, part) in message.content.iter().enumerate() {
                    match part.kind {
                        ContentKind::Text => {
                            flush_pending(&mut rows, messages, &mut pending, &mut pending_key);
                            if part.text.is_some() {
                                rows.push(ConversationRow {
                                    key: format!("assistant-{}:{part_index}", message.id),
                                    kind: ConversationRowKind::AssistantText {
                                        message: message_index,
                                        part: part_index,
                                    },
                                });
                            }
                        }
                        ContentKind::Reasoning | ContentKind::Tool => {
                            if pending.is_empty() {
                                pending_key = Some(format!("{}:{part_index}", message.id));
                            }
                            pending.push(PartRef {
                                message: message_index,
                                part: part_index,
                            });
                            if part.kind == ContentKind::Tool {
                                turn_images.extend(read_image_keys(
                                    &message.id,
                                    part_index,
                                    part,
                                ));
                            }
                        }
                        ContentKind::Other => {
                            flush_pending(&mut rows, messages, &mut pending, &mut pending_key);
                            if part.text.is_some() {
                                rows.push(ConversationRow {
                                    key: format!("assistant-{}:{part_index}", message.id),
                                    kind: ConversationRowKind::AssistantText {
                                        message: message_index,
                                        part: part_index,
                                    },
                                });
                            } else {
                                rows.push(ConversationRow {
                                    key: format!("assistant-{}:{part_index}", message.id),
                                    kind: ConversationRowKind::AssistantOther {
                                        message: message_index,
                                        part: part_index,
                                    },
                                });
                            }
                        }
                    }
                }
            }
            _ => {
                flush_pending(&mut rows, messages, &mut pending, &mut pending_key);
                finish_turn_images(&mut rows, turn_start, &mut turn_id, &mut turn_images);
                let row = match message.kind {
                    MessageKind::Synthetic => Some((
                        format!("synthetic-{}", message.id),
                        ConversationRowKind::Synthetic {
                            message: message_index,
                        },
                    )),
                    MessageKind::System => Some((
                        format!("system-{}", message.id),
                        ConversationRowKind::System {
                            message: message_index,
                        },
                    )),
                    MessageKind::Skill => Some((
                        format!("skill-{}", message.id),
                        ConversationRowKind::Skill {
                            message: message_index,
                        },
                    )),
                    MessageKind::Shell => Some((
                        format!("shell-{}", message.id),
                        ConversationRowKind::Shell {
                            message: message_index,
                        },
                    )),
                    MessageKind::AgentSwitched => Some((
                        format!("agent-switched-{}", message.id),
                        ConversationRowKind::AgentSwitched {
                            message: message_index,
                        },
                    )),
                    MessageKind::ModelSwitched => Some((
                        format!("model-switched-{}", message.id),
                        ConversationRowKind::ModelSwitched {
                            message: message_index,
                        },
                    )),
                    MessageKind::LocationSwitched => Some((
                        format!("location-switched-{}", message.id),
                        ConversationRowKind::LocationSwitched {
                            message: message_index,
                        },
                    )),
                    MessageKind::Compaction => Some((
                        format!("compaction-{}", message.id),
                        ConversationRowKind::Compaction {
                            message: message_index,
                        },
                    )),
                    MessageKind::Idle => Some((
                        format!("idle-{}", message.id),
                        ConversationRowKind::Idle {
                            message: message_index,
                        },
                    )),
                    MessageKind::Other => Some((
                        format!("other-{}", message.id),
                        ConversationRowKind::Other {
                            message: message_index,
                        },
                    )),
                    _ => None,
                };
                if let Some((key, kind)) = row {
                    rows.push(ConversationRow { key, kind });
                }
                turn_start = rows.len();
            }
        }
    }
    flush_pending(&mut rows, messages, &mut pending, &mut pending_key);
    finish_turn_images(&mut rows, turn_start, &mut turn_id, &mut turn_images);
    rows
}

fn group_text(messages: &[SessionMessage], parts: &[PartRef]) -> String {
    let mut sections = Vec::new();
    for part_ref in parts {
        let Some(part) = messages
            .get(part_ref.message)
            .and_then(|message| message.content.get(part_ref.part))
        else {
            continue;
        };
        let (title, body) = match part.kind {
            ContentKind::Reasoning => (
                "Thinking".to_owned(),
                part.text.clone().unwrap_or_default(),
            ),
            ContentKind::Tool => (tool_label(part), tool_markdown(part)),
            _ => continue,
        };
        let body = body.trim_end();
        if body.is_empty() {
            sections.push(format!("### {title}"));
        } else {
            sections.push(format!("### {title}\n\n{body}"));
        }
    }
    sections.join("\n\n")
}

fn focus_target_body(messages: &[SessionMessage], target: &str) -> Option<String> {
    for descriptor in conversation_descriptors(messages) {
        if descriptor.key == target {
            return match &descriptor.kind {
                ConversationRowKind::User { message } => messages
                    .get(*message)
                    .and_then(|message| message.text.clone()),
                ConversationRowKind::AssistantText { message, part } => messages
                    .get(*message)
                    .and_then(|message| message.content.get(*part))
                    .and_then(|part| part.text.clone()),
                ConversationRowKind::AssistantOther { message, part } => messages
                    .get(*message)
                    .and_then(|message| message.content.get(*part))
                    .map(assistant_other_body),
                ConversationRowKind::Group { parts, .. } => Some(group_text(messages, parts)),
                ConversationRowKind::Images { .. } => None,
                ConversationRowKind::Synthetic { message }
                | ConversationRowKind::System { message } => {
                    messages.get(*message).and_then(|message| message.text.clone())
                }
                ConversationRowKind::Skill { message } => messages
                    .get(*message)
                    .and_then(|message| message.text.clone()),
                ConversationRowKind::Shell { message } => {
                    messages.get(*message).map(shell_markdown)
                }
                ConversationRowKind::AgentSwitched { message } => {
                    messages.get(*message).map(agent_switched_label)
                }
                ConversationRowKind::ModelSwitched { message } => {
                    messages.get(*message).map(model_switched_label)
                }
                ConversationRowKind::LocationSwitched { message } => {
                    messages.get(*message).map(location_switched_label)
                }
                ConversationRowKind::Compaction { message } => {
                    messages.get(*message).map(compaction_body)
                }
                ConversationRowKind::Idle { message } => {
                    messages.get(*message).map(idle_label)
                }
                ConversationRowKind::Other { message } => {
                    messages.get(*message).map(other_message_body)
                }
            };
        }
        if let ConversationRowKind::Group { parts, .. } = &descriptor.kind {
            for (index, part_ref) in parts.iter().enumerate() {
                if target != format!("{}/step-{index}", descriptor.key) {
                    continue;
                }
                let part = messages
                    .get(part_ref.message)
                    .and_then(|message| message.content.get(part_ref.part));
                return match part {
                    Some(part) if part.kind == ContentKind::Reasoning => {
                        Some(part.text.clone().unwrap_or_default())
                    }
                    Some(part) if part.kind == ContentKind::Tool => Some(tool_markdown(part)),
                    _ => None,
                };
            }
        }
    }
    None
}

fn copy_focused_message(s: &mut State, tx: &mut Tx) -> bool {
    if tx.focused() != Some("messages-scroll") || tx.text_selection().is_some() {
        return false;
    }
    let Some(target) = s.focused_target.as_deref() else {
        return true;
    };
    if target_is_group(&s.messages, target) {
        return true;
    }
    if let Some(body) = focus_target_body(&s.messages, target)
        && !body.is_empty()
    {
        tx.copy(body);
    }
    true
}

fn blockquote_text(text: &str) -> Option<String> {
    let text = text.trim_matches(|ch| ch == '\n' || ch == '\r');
    if text.trim().is_empty() {
        return None;
    }
    Some(
        text.lines()
            .map(|line| {
                let line = line.strip_suffix('\r').unwrap_or(line);
                if line.is_empty() {
                    ">".to_owned()
                } else {
                    format!("> {line}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

fn quote_selected_or_focused(s: &mut State, tx: &mut Tx) {
    let selected = if tx.focused() == Some("inspect-field") && s.inspect_target.is_some() {
        let selection = s.inspect_edit.selected();
        (!selection.is_empty()).then(|| selection.to_owned())
    } else {
        None
    };
    let selected = selected.or_else(|| {
        tx.text_selection()
            .map(|selection| selection.text().to_owned())
            .filter(|text| !text.trim().is_empty())
    });
    let text = selected.or_else(|| {
        let target = s.focused_target.as_deref()?;
        if target_is_group(&s.messages, target) {
            return None;
        }
        focus_target_body(&s.messages, target)
    });
    let Some(block) = text.as_deref().and_then(blockquote_text) else {
        return;
    };
    let mut insertion = String::new();
    if !s.composer.text.is_empty() && !s.composer.text.ends_with('\n') {
        insertion.push('\n');
    }
    insertion.push_str(&block);
    insertion.push('\n');
    let end = s.composer.text.len();
    s.composer.set_caret(end);
    s.composer.insert(&insertion);
    tx.focus("composer", true);
}

fn target_is_group(messages: &[SessionMessage], target: &str) -> bool {
    conversation_descriptors(messages)
        .iter()
        .any(|descriptor| {
            descriptor.key == target
                && matches!(descriptor.kind, ConversationRowKind::Group { .. })
        })
}

fn target_is_collapsible_row(messages: &[SessionMessage], target: &str) -> bool {
    conversation_descriptors(messages)
        .iter()
        .any(|descriptor| {
            descriptor.key == target
                && matches!(
                    descriptor.kind,
                    ConversationRowKind::Group { .. }
                        | ConversationRowKind::Skill { .. }
                        | ConversationRowKind::Shell { .. }
                        | ConversationRowKind::Compaction { .. }
                )
        })
}

fn target_step_parent(messages: &[SessionMessage], target: &str) -> Option<String> {
    for descriptor in conversation_descriptors(messages) {
        if let ConversationRowKind::Group { parts, .. } = &descriptor.kind {
            for index in 0..parts.len() {
                if target == format!("{}/step-{index}", descriptor.key) {
                    return Some(descriptor.key);
                }
            }
        }
    }
    None
}

fn event_row(
    key: String,
    glyph: &'static Icon,
    label: String,
    color: Color,
    l: Look,
    focused: bool,
    inspected: Option<&TextEdit>,
) -> El {
    let focus = focused.then(|| focus_ring_overlay(&key, 6.0, l));
    let focus_target = key.clone();
    let mut block = col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .padding(8.0)
        .radius(6.0)
        .fill(color.alpha(if l.theme.dark { 0.10 } else { 0.10 }))
        .border(1.0, color.alpha(0.25))
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(icon(glyph, 14.0).color(color))
                .child(
                    text(label)
                        .font(l.styles.ui_label)
                        .color(color)
                        .grow(1.0)
                        .min_w(0.0)
                        .max_lines(2)
                        .wrap_anywhere(),
                ),
        );
    if let Some(edit) = inspected {
        block = block.child(inspect_field(edit, l));
    }
    if let Some(overlay) = focus {
        block = block.child(overlay);
    }
    block.on_press_with(Mods::ALT, move |s: &mut State, tx: &mut Tx| {
        set_focused_message(s, tx, focus_target.clone());
    })
}

fn conversation_row(s: &State, descriptor: &ConversationRow, l: Look, width: f32) -> El {
    let row_focused = s.focused_target.as_deref() == Some(descriptor.key.as_str());
    let row_inspected = s.inspect_target.as_deref() == Some(descriptor.key.as_str());
    match &descriptor.kind {
        ConversationRowKind::User { message } => s
            .messages
            .get(*message)
            .and_then(|message| message.text.as_deref())
            .map(|body| {
                bubble(
                    descriptor.key.clone(),
                    "You",
                    &ICON_PERSON,
                    true,
                    body,
                    l,
                    width,
                    s.settings.markdown,
                    row_focused,
                    row_inspected.then_some(&s.inspect_edit),
                )
            })
            .unwrap_or_else(|| el().key(format!("missing-{}", descriptor.key))),
        ConversationRowKind::AssistantText { message, part } => s
            .messages
            .get(*message)
            .and_then(|message| message.content.get(*part))
            .and_then(|part| part.text.as_deref())
            .map(|body| {
                bubble(
                    descriptor.key.clone(),
                    "Assistant",
                    &ICON_BOT,
                    false,
                    body,
                    l,
                    width,
                    s.settings.markdown,
                    row_focused,
                    row_inspected.then_some(&s.inspect_edit),
                )
            })
            .unwrap_or_else(|| el().key(format!("missing-{}", descriptor.key))),
        ConversationRowKind::AssistantOther { message, part } => s
            .messages
            .get(*message)
            .and_then(|message| message.content.get(*part))
            .map(|part| {
                let body = assistant_other_body(part);
                bubble(
                    descriptor.key.clone(),
                    "Assistant",
                    &ICON_BOT,
                    false,
                    &body,
                    l,
                    width,
                    s.settings.markdown,
                    row_focused,
                    row_inspected.then_some(&s.inspect_edit),
                )
            })
            .unwrap_or_else(|| el().key(format!("missing-{}", descriptor.key))),
        ConversationRowKind::Images { keys } => {
            image_thumbnails(s, l, &descriptor.key, keys, row_focused)
        }
        ConversationRowKind::Synthetic { message } => s
            .messages
            .get(*message)
            .map(|message| {
                let author = described_author("Synthetic", message);
                bubble(
                    descriptor.key.clone(),
                    &author,
                    &ICON_INFO,
                    false,
                    message.text.as_deref().unwrap_or(""),
                    l,
                    width,
                    s.settings.markdown,
                    row_focused,
                    row_inspected.then_some(&s.inspect_edit),
                )
            })
            .unwrap_or_else(|| el().key(format!("missing-{}", descriptor.key))),
        ConversationRowKind::System { message } => s
            .messages
            .get(*message)
            .map(|message| {
                let author = described_author("System", message);
                bubble(
                    descriptor.key.clone(),
                    &author,
                    &ICON_INFO,
                    false,
                    message.text.as_deref().unwrap_or(""),
                    l,
                    width,
                    s.settings.markdown,
                    row_focused,
                    row_inspected.then_some(&s.inspect_edit),
                )
            })
            .unwrap_or_else(|| el().key(format!("missing-{}", descriptor.key))),
        ConversationRowKind::Skill { message } => s
            .messages
            .get(*message)
            .map(|message| {
                let open = s.open_blocks.contains(&descriptor.key) || row_inspected;
                let body = message.text.clone().unwrap_or_default();
                drawer(
                    descriptor.key.clone(),
                    skill_label(message),
                    open,
                    AgentStepKind::Skill,
                    l,
                    width,
                    s.settings.markdown,
                    None,
                    row_focused,
                    row_inspected.then_some(&s.inspect_edit),
                    move || body,
                )
            })
            .unwrap_or_else(|| el().key(format!("missing-{}", descriptor.key))),
        ConversationRowKind::Shell { message } => s
            .messages
            .get(*message)
            .map(|message| {
                let open = s.open_blocks.contains(&descriptor.key) || row_inspected;
                let body = shell_markdown(message);
                drawer(
                    descriptor.key.clone(),
                    shell_label(message),
                    open,
                    AgentStepKind::Shell,
                    l,
                    width,
                    s.settings.markdown,
                    None,
                    row_focused,
                    row_inspected.then_some(&s.inspect_edit),
                    move || body,
                )
            })
            .unwrap_or_else(|| el().key(format!("missing-{}", descriptor.key))),
        ConversationRowKind::AgentSwitched { message } => s
            .messages
            .get(*message)
            .map(|message| {
                event_row(
                    descriptor.key.clone(),
                    &ICON_PERSON,
                    agent_switched_label(message),
                    l.theme.accent,
                    l,
                    row_focused,
                    row_inspected.then_some(&s.inspect_edit),
                )
            })
            .unwrap_or_else(|| el().key(format!("missing-{}", descriptor.key))),
        ConversationRowKind::ModelSwitched { message } => s
            .messages
            .get(*message)
            .map(|message| {
                event_row(
                    descriptor.key.clone(),
                    &ICON_CPU,
                    model_switched_label(message),
                    l.theme.accent,
                    l,
                    row_focused,
                    row_inspected.then_some(&s.inspect_edit),
                )
            })
            .unwrap_or_else(|| el().key(format!("missing-{}", descriptor.key))),
        ConversationRowKind::LocationSwitched { message } => s
            .messages
            .get(*message)
            .map(|message| {
                event_row(
                    descriptor.key.clone(),
                    &ICON_FOLDER,
                    location_switched_label(message),
                    l.theme.accent,
                    l,
                    row_focused,
                    row_inspected.then_some(&s.inspect_edit),
                )
            })
            .unwrap_or_else(|| el().key(format!("missing-{}", descriptor.key))),
        ConversationRowKind::Compaction { message } => s
            .messages
            .get(*message)
            .map(|message| {
                let open = s.open_blocks.contains(&descriptor.key) || row_inspected;
                let body = compaction_body(message);
                drawer(
                    descriptor.key.clone(),
                    compaction_label(message),
                    open,
                    AgentStepKind::Compaction,
                    l,
                    width,
                    s.settings.markdown,
                    None,
                    row_focused,
                    row_inspected.then_some(&s.inspect_edit),
                    move || body,
                )
            })
            .unwrap_or_else(|| el().key(format!("missing-{}", descriptor.key))),
        ConversationRowKind::Idle { message } => s
            .messages
            .get(*message)
            .map(|message| {
                let outcome = idle_outcome(message);
                let (icon, color) = match outcome {
                    "failed" => (&ICON_WARNING, error_color(l.theme.dark)),
                    "interrupted" => (&ICON_WARNING, warning_color(l.theme.dark)),
                    "succeeded" => (&ICON_CHECK, l.theme.t.text_secondary),
                    _ => (&ICON_INFO, l.theme.t.text_secondary),
                };
                event_row(
                    descriptor.key.clone(),
                    icon,
                    idle_label(message),
                    color,
                    l,
                    row_focused,
                    row_inspected.then_some(&s.inspect_edit),
                )
            })
            .unwrap_or_else(|| el().key(format!("missing-{}", descriptor.key))),
        ConversationRowKind::Other { message } => s
            .messages
            .get(*message)
            .map(|message| {
                let body = other_message_body(message);
                bubble(
                    descriptor.key.clone(),
                    "Unknown message",
                    &ICON_INFO,
                    false,
                    &body,
                    l,
                    width,
                    s.settings.markdown,
                    row_focused,
                    row_inspected.then_some(&s.inspect_edit),
                )
            })
            .unwrap_or_else(|| el().key(format!("missing-{}", descriptor.key))),
        ConversationRowKind::Group { parts, label } => {
            let open = s.open_blocks.contains(&descriptor.key) || row_inspected;
            let contents: Vec<&MessageContent> = parts
                .iter()
                .filter_map(|part_ref| {
                    s.messages
                        .get(part_ref.message)
                        .and_then(|message| message.content.get(part_ref.part))
                })
                .collect();
            let group_kind = group_step_kind(&contents);
            let header = drawer_header(
                &descriptor.key,
                label.clone(),
                open,
                group_kind,
                l,
                row_focused,
            );
            let mut block = col().w_full().min_w(0.0).gap(4.0).child(header);
            if row_inspected {
                block = block.child(
                    col()
                        .w_full()
                        .min_w(0.0)
                        .padding(8.0)
                        .child(inspect_field(&s.inspect_edit, l)),
                );
            } else if open {
                let step_width = (width - 16.0).max(100.0);
                let mut steps = col().w_full().min_w(0.0).gap(4.0).padding(8.0);
                for (index, part_ref) in parts.iter().enumerate() {
                    let Some(part) = s
                        .messages
                        .get(part_ref.message)
                        .and_then(|message| message.content.get(part_ref.part))
                    else {
                        continue;
                    };
                    let step_key = format!("{}/step-{index}", descriptor.key);
                    let step_open = s.open_blocks.contains(&step_key);
                    let step_focused = s.focused_target.as_deref() == Some(step_key.as_str());
                    let step_inspected = s.inspect_target.as_deref() == Some(step_key.as_str());
                    match part.kind {
                        ContentKind::Reasoning => {
                            let body = part.text.clone();
                            steps = steps.child(drawer(
                                step_key,
                                "Thinking".to_owned(),
                                step_open,
                                AgentStepKind::Thinking,
                                l,
                                step_width,
                                s.settings.markdown,
                                None,
                                step_focused,
                                step_inspected.then_some(&s.inspect_edit),
                                move || body.unwrap_or_default(),
                            ));
                        }
                        ContentKind::Tool => {
                            let label = tool_label(part);
                            let kind = part_step_kind(part);
                            let image_keys = read_image_keys(
                                &s.messages[part_ref.message].id,
                                part_ref.part,
                                part,
                            );
                            let extra = (!image_keys.is_empty())
                                .then(|| image_thumbnails(s, l, &step_key, &image_keys, false));
                            steps = steps.child(drawer(
                                step_key,
                                label,
                                step_open,
                                kind,
                                l,
                                step_width,
                                s.settings.markdown,
                                extra,
                                step_focused,
                                step_inspected.then_some(&s.inspect_edit),
                                || tool_markdown(part),
                            ));
                        }
                        _ => {}
                    }
                }
                block = block.child(steps);
            }
            block
        }
    }
}

fn conversation_targets(messages: &[SessionMessage], open_blocks: &HashSet<String>) -> Vec<String> {
    let descriptors = conversation_descriptors(messages);
    let mut targets = Vec::new();
    for descriptor in descriptors {
        if let ConversationRowKind::Group { parts, .. } = &descriptor.kind {
            targets.push(descriptor.key.clone());
            if open_blocks.contains(&descriptor.key) {
                for (index, part_ref) in parts.iter().enumerate() {
                    let visible = messages
                        .get(part_ref.message)
                        .and_then(|message| message.content.get(part_ref.part))
                        .is_some_and(|part| {
                            matches!(part.kind, ContentKind::Reasoning | ContentKind::Tool)
                        });
                    if visible {
                        targets.push(format!("{}/step-{index}", descriptor.key));
                    }
                }
            }
        } else {
            targets.push(descriptor.key);
        }
    }
    targets
}

fn ensure_focused_target_valid(s: &mut State) {
    let targets = conversation_targets(&s.messages, &s.open_blocks);
    if s.focused_target
        .as_ref()
        .is_some_and(|focused| !targets.iter().any(|target| target == focused))
    {
        s.focused_target = None;
    }
    if s.inspect_target
        .as_ref()
        .is_some_and(|inspected| !targets.iter().any(|target| target == inspected))
    {
        clear_inspect(s);
    }
}

fn focus_conversation(s: &mut State, tx: &mut Tx) {
    clear_inspect(s);
    let targets = conversation_targets(&s.messages, &s.open_blocks);
    if targets.is_empty() {
        s.focused_target = None;
        tx.focus("messages-scroll", false);
        return;
    }
    if !s
        .focused_target
        .as_ref()
        .is_some_and(|focused| targets.iter().any(|target| target == focused))
    {
        s.focused_target = targets.last().cloned();
    }
    tx.focus("messages-scroll", false);
    if let Some(target) = s.focused_target.clone() {
        tx.scroll_center_unless_visible_in_instant("messages-scroll", target);
    }
}

fn set_focused_message(s: &mut State, tx: &mut Tx, target: String) {
    clear_inspect(s);
    s.focused_target = Some(target.clone());
    tx.focus("messages-scroll", false);
    tx.scroll_center_unless_visible_in_instant("messages-scroll", target);
}

fn focus_message_by_delta(s: &mut State, tx: &mut Tx, delta: isize) {
    let targets = conversation_targets(&s.messages, &s.open_blocks);
    if targets.is_empty() {
        s.focused_target = None;
        tx.focus("messages-scroll", false);
        return;
    }
    let current = s
        .focused_target
        .as_ref()
        .and_then(|focused| targets.iter().position(|target| target == focused));
    let next = match (current, delta.is_negative()) {
        (Some(index), false) => (index + delta as usize).min(targets.len() - 1),
        (Some(index), true) => index.saturating_sub((-delta) as usize),
        (None, false) => 0,
        (None, true) => targets.len() - 1,
    };
    set_focused_message(s, tx, targets[next].clone());
}

fn focus_first_message(s: &mut State, tx: &mut Tx) {
    let targets = conversation_targets(&s.messages, &s.open_blocks);
    if let Some(target) = targets.first().cloned() {
        set_focused_message(s, tx, target);
    } else {
        s.focused_target = None;
        tx.focus("messages-scroll", false);
    }
}

fn focus_last_message(s: &mut State, tx: &mut Tx) {
    let targets = conversation_targets(&s.messages, &s.open_blocks);
    if let Some(target) = targets.last().cloned() {
        set_focused_message(s, tx, target);
    } else {
        s.focused_target = None;
        tx.focus("messages-scroll", false);
    }
}

fn expand_focused_message(s: &mut State, tx: &mut Tx) {
    let Some(target) = s.focused_target.clone() else {
        return;
    };
    if target_is_group(&s.messages, &target) {
        s.open_blocks.insert(target.clone());
        ensure_focused_target_valid(s);
        if let Some(first) = conversation_targets(&s.messages, &s.open_blocks)
            .into_iter()
            .find(|candidate| candidate.starts_with(&format!("{target}/step-")))
        {
            set_focused_message(s, tx, first);
        }
    } else if target_is_collapsible_row(&s.messages, &target) {
        if !s.open_blocks.contains(&target) {
            clear_inspect(s);
            s.open_blocks.insert(target);
            ensure_focused_target_valid(s);
            tx.focus("messages-scroll", false);
        }
    } else if target_step_parent(&s.messages, &target).is_some()
        && !s.open_blocks.contains(&target)
    {
        clear_inspect(s);
        s.open_blocks.insert(target);
        ensure_focused_target_valid(s);
        tx.focus("messages-scroll", false);
    }
}

fn collapse_focused_message(s: &mut State, tx: &mut Tx) {
    let Some(target) = s.focused_target.clone() else {
        return;
    };
    if target_is_group(&s.messages, &target) {
        if s.open_blocks.remove(&target) || s.inspect_target.as_deref() == Some(target.as_str()) {
            clear_inspect(s);
            ensure_focused_target_valid(s);
            tx.focus("messages-scroll", false);
        }
        return;
    }
    if target_is_collapsible_row(&s.messages, &target) {
        if s.open_blocks.remove(&target) || s.inspect_target.as_deref() == Some(target.as_str()) {
            clear_inspect(s);
            ensure_focused_target_valid(s);
            tx.focus("messages-scroll", false);
        }
        return;
    }
    let Some(parent) = target_step_parent(&s.messages, &target) else {
        return;
    };
    if s.open_blocks.contains(&target) || s.inspect_target.as_deref() == Some(target.as_str()) {
        clear_inspect(s);
        s.open_blocks.remove(&target);
        ensure_focused_target_valid(s);
        tx.focus("messages-scroll", false);
    } else if s.open_blocks.contains(&parent) {
        clear_inspect(s);
        s.open_blocks.remove(&parent);
        ensure_focused_target_valid(s);
        set_focused_message(s, tx, parent);
    }
}

fn toggle_inspect_focused(s: &mut State, tx: &mut Tx) {
    let Some(target) = s.focused_target.clone() else {
        return;
    };
    if s.inspect_target.as_deref() == Some(target.as_str()) {
        clear_inspect(s);
        tx.focus("messages-scroll", false);
        return;
    }
    let Some(body) = focus_target_body(&s.messages, &target) else {
        return;
    };
    clear_inspect(s);
    s.inspect_target = Some(target);
    s.inspect_edit = TextEdit::new(body);
    s.inspect_edit.anchor = 0;
    s.inspect_edit.focus = 0;
    tx.focus("inspect-field", false);
}

fn scroll_messages_half(s: &State, tx: &mut Tx, direction: f32) {
    let [offset, viewport] = s.scroll_live.get();
    let viewport = if viewport > 0.0 { viewport } else { 600.0 };
    let target = (offset + direction * viewport * 0.5).max(0.0);
    tx.scroll_to_y("messages-scroll", target);
}

fn on_key_capture(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    if s.show_settings
        || s.image_overlay.is_some()
        || s.media_grid_open
        || s.open_session.is_none()
    {
        return false;
    }
    if s.inspect_target.is_some() && event.key == Key::Escape {
        clear_inspect(s);
        tx.focus("messages-scroll", false);
        return true;
    }
    if s.session_options.popup.is_some()
        && event.key == Key::Escape
        && event.mods.is_empty()
    {
        s.session_options.close_popup();
        tx.focus("composer", true);
        return true;
    }
    if s.autocomplete.trigger.is_some() && handle_autocomplete_key(s, event) {
        return true;
    }
    for action in ShortcutAction::ALL {
        let matched = s.compiled_shortcuts[action.index()]
            .as_ref()
            .is_some_and(|binding| binding.matches_tx(event, tx));
        if !matched {
            continue;
        }
        if action != ShortcutAction::SendMessage {
            close_autocomplete(s);
        }
        match action {
            ShortcutAction::SendMessage => send_prompt(s),
            ShortcutAction::FocusConversation => focus_conversation(s, tx),
            ShortcutAction::FocusComposer => {
                clear_inspect(s);
                s.focused_target = None;
                tx.focus("composer", true);
            }
            ShortcutAction::ScrollHalfDown => scroll_messages_half(s, tx, 1.0),
            ShortcutAction::ScrollHalfUp => scroll_messages_half(s, tx, -1.0),
            ShortcutAction::ScrollBottom => tx.scroll_to_bottom_instant("messages-scroll"),
            ShortcutAction::ScrollTop => tx.scroll_to_y("messages-scroll", 0.0),
            ShortcutAction::NextMessage => focus_message_by_delta(s, tx, 1),
            ShortcutAction::PreviousMessage => focus_message_by_delta(s, tx, -1),
            ShortcutAction::FirstMessage => focus_first_message(s, tx),
            ShortcutAction::LastMessage => focus_last_message(s, tx),
            ShortcutAction::ExpandMessage => expand_focused_message(s, tx),
            ShortcutAction::CollapseMessage => collapse_focused_message(s, tx),
            ShortcutAction::CopyMessage => {
                if !copy_focused_message(s, tx) {
                    return false;
                }
            }
            ShortcutAction::InspectMessage => toggle_inspect_focused(s, tx),
            ShortcutAction::QuoteMessage => quote_selected_or_focused(s, tx),
        }
        return true;
    }
    false
}

fn messages_view(s: &State, l: Look, width: f32) -> El {
    let scroll_live = s.scroll_live.clone();
    let scroll = col()
        .key("messages-scroll")
        .w(width)
        .min_w(0.0)
        .shrink()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::stick_bottom())
        .focusable(true)
        .no_focus_ring()
        .on_scroll_offset(move |pos| {
            let height = if pos.viewport[1] > 0.0 {
                pos.viewport[1]
            } else {
                pos.drawn[1]
            };
            scroll_live.set([pos.offset[1], height]);
        })
        .on_focus_within_change(|s: &mut State, within, _tx| {
            if !within {
                s.focused_target = None;
                clear_inspect(s);
            }
        });
    if s.messages.is_empty() {
        return scroll.child(
            col()
                .key("messages")
                .w_full()
                .min_w(0.0)
                .padding(24.0)
                .child(note("No messages yet", l)),
        );
    }
    let descriptors = Rc::new(conversation_descriptors(&s.messages));
    let count = descriptors.len();
    let text_width = (width - 72.0).max(100.0);
    let key_descriptors = Rc::clone(&descriptors);
    let rows = col()
        .key("messages")
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .padding(24.0)
        .growth(GrowthSpec::default())
        .virtual_overscan(0.5, 0.25)
        .virtual_rows_key_with(
            count,
            110.0,
            move |_s: &State, i, emit| {
                if let Some(row) = key_descriptors.get(i) {
                    emit(&row.key);
                }
            },
            move |s: &State, i| match descriptors.get(i) {
                Some(descriptor) => conversation_row(s, descriptor, l, text_width),
                None => el(),
            },
        );
    scroll.child(rows)
}

fn autocomplete_popup(s: &State, l: Look, fallback_width: f32) -> Option<El> {
    let trigger = s.autocomplete.trigger.as_ref()?;
    let t = l.theme.t;
    let candidates = autocomplete_candidates(s);
    let width = rune::memo::layout_with("composer", |rect| rect[2].to_bits())
        .map(f32::from_bits)
        .filter(|width| width.is_finite() && *width > 0.0)
        .unwrap_or(fallback_width);
    let mut panel = col()
        .key("autocomplete")
        .w(width)
        .min_w(0.0)
        .padding(6.0)
        .gap(2.0)
        .radius(10.0)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(8.0, 24.0, t.shadow)
        .shadow(0.0, 1.0, t.edge)
        .preserve_focus_on_press(true)
        .hit()
        .anchored_fit("composer", Side::Top, Align::Start, 6.0);
    if candidates.is_empty() {
        let directory = composer_directory(s);
        let key = directory_key(&directory);
        let catalog_ready = s.autocomplete.catalog_key.as_deref() == Some(key.as_str());
        let message = match trigger.mode {
            AutocompleteMode::Command => {
                if catalog_ready {
                    "No matching commands"
                } else {
                    "Searching…"
                }
            }
            AutocompleteMode::Mention => {
                if !catalog_ready
                    || (!trigger.query.is_empty() && s.autocomplete.files_pending)
                {
                    "Searching…"
                } else if s.autocomplete.files_failed {
                    "Could not search files. Keep typing to try again."
                } else {
                    "No matching files, agents, references, or skills"
                }
            }
        };
        return Some(panel.child(
            el()
                .key("autocomplete-empty")
                .min_h(28.0)
                .px(8.0)
                .center_y()
                .child(
                    text(message.to_owned())
                        .font(l.styles.ui_label)
                        .color(t.text_secondary),
                ),
        ));
    }
    let selected = s.autocomplete.selected.min(candidates.len() - 1);
    for (index, candidate) in candidates.iter().enumerate() {
        let kind = match candidate.kind {
            AutocompleteCandidateKind::Command => "command",
            AutocompleteCandidateKind::Skill => "skill",
            AutocompleteCandidateKind::Agent => "agent",
            AutocompleteCandidateKind::Reference => "reference",
            AutocompleteCandidateKind::File { directory: true } => "folder",
            AutocompleteCandidateKind::File { directory: false } => "file",
        };
        let mut item_row = row()
            .key(format!("autocomplete-item-{index}"))
            .w_full()
            .min_h(28.0)
            .px(8.0)
            .gap(8.0)
            .center_y()
            .radius(4.0)
            .fill(if index == selected {
                t.hover
            } else {
                Color::TRANSPARENT
            })
            .child(
                text(candidate.display.clone())
                    .font(l.styles.composer)
                    .color(t.text)
                    .max_lines(1),
            )
            .child(
                text(kind)
                    .font(l.styles.ui_label)
                    .color(l.theme.accent),
            );
        if candidate.detail.is_empty() {
            item_row = item_row.child(el().grow(1.0));
        } else {
            item_row = item_row.child(
                text(candidate.detail.clone())
                    .font(l.styles.ui_label)
                    .color(t.text_secondary)
                    .grow(1.0)
                    .min_w(0.0)
                    .max_lines(1),
            );
        }
        item_row = item_row.on_press(move |s: &mut State| select_autocomplete_index(s, index));
        panel = panel.child(item_row);
    }
    Some(panel)
}

fn composer_option_row(
    index: usize,
    display: String,
    detail: String,
    selected: bool,
    trailing: Option<El>,
    l: Look,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = l.theme.t;
    let mut item = row()
        .key(format!("composer-option-item-{index}"))
        .w_full()
        .min_w(0.0)
        .min_h(32.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(if selected {
            t.hover
        } else {
            Color::TRANSPARENT
        })
        .preserve_focus_on_press(true)
        .hit()
        .child(
            text(display)
                .font(l.styles.ui_body)
                .color(t.text)
                .min_w(80.0)
                .max_lines(1)
                .truncate(),
        );
    if detail.is_empty() {
        item = item.child(el().grow(1.0));
    } else {
        item = item.child(
            text(detail)
                .font(l.styles.ui_label)
                .color(t.text_secondary)
                .grow(1.0)
                .min_w(0.0)
                .max_lines(1)
                .truncate(),
        );
    }
    if let Some(trailing) = trailing {
        item = item.child(trailing);
    }
    item.on_press(move |s: &mut State, tx: &mut Tx| on_press(s, tx))
}

fn model_star_button(
    index: usize,
    favorite: bool,
    provider_id: String,
    id: String,
    l: Look,
) -> El {
    let t = l.theme.t;
    el()
        .key(format!("composer-model-star-{index}"))
        .size(24.0, 24.0)
        .center()
        .radius(4.0)
        .preserve_focus_on_press(true)
        .hit()
        .child(
            icon(
                if favorite {
                    &ICON_STAR_FILLED
                } else {
                    &ICON_STAR
                },
                14.0,
            )
            .color(if favorite {
                l.theme.accent
            } else {
                t.text_secondary
            }),
        )
        .on_press(move |s: &mut State| toggle_favorite_model(s, provider_id.clone(), id.clone()))
}

fn composer_option_empty(panel: El, message: &str, l: Look) -> El {
    let t = l.theme.t;
    panel.child(
        el()
            .key("composer-option-empty")
            .min_h(32.0)
            .px(8.0)
            .center_y()
            .child(
                text(message.to_owned())
                    .font(l.styles.ui_label)
                    .color(t.text_secondary),
            ),
    )
}

fn composer_options_popup(s: &State, l: Look, fallback_width: f32) -> Option<El> {
    let picker = s.session_options.popup?;
    let t = l.theme.t;
    let (anchor_key, min_width) = match picker {
        ComposerOptionPicker::Agent => ("composer-agent", 240.0),
        ComposerOptionPicker::Model => ("composer-model", 340.0),
        ComposerOptionPicker::Thinking => ("composer-thinking", 220.0),
    };
    let width = rune::memo::layout_with(anchor_key, |rect| rect[2].to_bits())
        .map(f32::from_bits)
        .filter(|width| width.is_finite() && *width > 0.0)
        .unwrap_or(min_width)
        .max(min_width)
        .min(fallback_width.max(min_width));
    let panel = col()
        .key("composer-option-popup")
        .w(width)
        .min_w(0.0)
        .padding(6.0)
        .gap(2.0)
        .radius(10.0)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(8.0, 24.0, t.shadow)
        .shadow(0.0, 1.0, t.edge)
        .preserve_focus_on_press(true)
        .hit()
        .anchored_fit(anchor_key, Side::Top, Align::Start, 6.0);
    if !session_options_ready(s) {
        return Some(composer_option_empty(
            panel,
            if s.session_options.failed {
                "Could not load options"
            } else {
                "Loading…"
            },
            l,
        ));
    }
    let search_field = if picker == ComposerOptionPicker::Model {
        Some(
            text_input(&s.session_options.model_search, l.styles.ui_body)
                .key("composer-model-search")
                .label("Search models")
                .placeholder("Search models…", t.text_secondary)
                .color(t.text)
                .single_line()
                .w_full()
                .min_w(0.0)
                .h(32.0)
                .padding(6.0)
                .radius(6.0)
                .fill(t.bg)
                .border(1.0, t.card_border)
                .on_edit(|s: &mut State| &mut s.session_options.model_search),
        )
    } else {
        None
    };
    let mut empty_message = "No options available";
    let mut items = Vec::new();
    match picker {
        ComposerOptionPicker::Agent => {
            let current_agent = s
                .session
                .as_ref()
                .and_then(|session| session.agent.as_deref());
            for agent in s.session_options.agents.iter().filter(|agent| {
                !agent.hidden && agent.mode.as_deref() != Some("subagent")
            }) {
                let index = items.len();
                let display = if agent.name.trim().is_empty() {
                    agent.id.clone()
                } else {
                    agent.name.clone()
                };
                let detail = agent.description.clone().unwrap_or_default();
                let selected = current_agent == Some(agent.id.as_str());
                let id = agent.id.clone();
                items.push(composer_option_row(
                    index,
                    display,
                    detail,
                    selected,
                    None,
                    l,
                    move |s: &mut State, tx: &mut Tx| {
                        choose_session_agent(s, id.clone());
                        tx.focus("composer", true);
                    },
                ));
            }
            if items.is_empty() {
                return Some(composer_option_empty(panel, "No agents available", l));
            }
        }
        ComposerOptionPicker::Model => {
            let current = current_model_ref(s);
            let has_models = s.session_options.models.iter().any(|model| {
                model.enabled
                    && model
                        .kind
                        .as_deref()
                        .is_none_or(|kind| kind == "chat")
            });
            for model in model_choice_rows(s) {
                let index = items.len();
                let display = if model.name.trim().is_empty() {
                    model.id.clone()
                } else {
                    model.name.clone()
                };
                let detail = provider_label(s, &model.provider_id);
                let favorite = model_is_favorite(s, &model.provider_id, &model.id);
                let selected = current.as_ref().is_some_and(|current| {
                    current.provider_id == model.provider_id && current.id == model.id
                });
                let provider_id = model.provider_id.clone();
                let id = model.id.clone();
                let star = model_star_button(
                    index,
                    favorite,
                    provider_id.clone(),
                    id.clone(),
                    l,
                );
                items.push(composer_option_row(
                    index,
                    display,
                    detail,
                    selected,
                    Some(star),
                    l,
                    move |s: &mut State, tx: &mut Tx| {
                        choose_session_model(s, provider_id.clone(), id.clone());
                        tx.focus("composer", true);
                    },
                ));
            }
            empty_message = if has_models {
                "No matching models"
            } else {
                "No models available"
            };
        }
        ComposerOptionPicker::Thinking => {
            let current = current_model_ref(s);
            let current_variant = current
                .as_ref()
                .and_then(|model| thinking_variant_id(model.variant.as_deref()));
            let mut choices: Vec<Option<String>> = vec![None];
            if let Some(model) = current_model_info(s) {
                for variant in &model.variants {
                    if thinking_variant_id(Some(variant.id.as_str())).is_some()
                        && !choices
                            .iter()
                            .any(|choice| choice.as_deref() == Some(variant.id.as_str()))
                    {
                        choices.push(Some(variant.id.clone()));
                    }
                }
            }
            if let Some(current_variant) = current_variant
                && !choices
                    .iter()
                    .any(|choice| choice.as_deref() == Some(current_variant))
            {
                choices.push(Some(current_variant.to_owned()));
            }
            for choice in &choices {
                let index = items.len();
                let display = thinking_variant_label(choice.as_deref());
                let detail = if choice.is_none() {
                    "Use model default".to_owned()
                } else {
                    String::new()
                };
                let selected = current_variant == choice.as_deref();
                let value = choice.clone();
                items.push(composer_option_row(
                    index,
                    display,
                    detail,
                    selected,
                    None,
                    l,
                    move |s: &mut State, tx: &mut Tx| {
                        choose_thinking_variant(s, value.clone());
                        tx.focus("composer", true);
                    },
                ));
            }
            if items.is_empty() {
                empty_message = "No thinking levels available";
            }
        }
    }
    let mut content = panel;
    if let Some(search) = search_field {
        content = content.child(search);
    }
    if items.is_empty() {
        return Some(composer_option_empty(content, empty_message, l));
    }
    let list = col()
        .key("composer-option-list")
        .w_full()
        .shrink()
        .min_h(0.0)
        .max_h(360.0)
        .scroll(ScrollSpec::default())
        .child(
            col()
                .w_full()
                .min_w(0.0)
                .gap(2.0)
                .children(items),
        );
    Some(content.child(list))
}

fn composer_option_chip(
    key: &str,
    label: &str,
    value: String,
    open: bool,
    l: Look,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = l.theme.t;
    row()
        .key(key)
        .min_w(0.0)
        .min_h(26.0)
        .px(8.0)
        .gap(5.0)
        .center_y()
        .radius(6.0)
        .fill(if open { t.press } else { t.control_track })
        .preserve_focus_on_press(true)
        .hit()
        .child(text(label).font(l.styles.ui_label).color(t.text_secondary))
        .child(
            text(value)
                .font(l.styles.ui_label)
                .color(t.text)
                .max_lines(1)
                .truncate(),
        )
        .child(
            icon(&ICON_ARROW_RIGHT, 12.0).color(if open {
                l.theme.accent
            } else {
                t.text_secondary
            }),
        )
        .on_press(on_press)
}

fn composer_options_bar(s: &State, l: Look) -> El {
    let popup = s.session_options.popup;
    row()
        .key("composer-options")
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .pb(10.0)
        .gap(6.0)
        .center_y()
        .child(
            composer_option_chip(
                "composer-agent",
                "Agent",
                agent_display_label(s),
                popup == Some(ComposerOptionPicker::Agent),
                l,
                |s: &mut State, _tx: &mut Tx| {
                    toggle_composer_option_popup(s, ComposerOptionPicker::Agent)
                },
            )
            .max_w(200.0),
        )
        .child(
            composer_option_chip(
                "composer-model",
                "Model",
                model_display_label(s),
                popup == Some(ComposerOptionPicker::Model),
                l,
                |s: &mut State, tx: &mut Tx| {
                    toggle_composer_option_popup(s, ComposerOptionPicker::Model);
                    if s.session_options.popup == Some(ComposerOptionPicker::Model) {
                        tx.focus_when_shown("composer-model-search", false);
                    }
                },
            )
            .max_w(360.0),
        )
        .child(
            composer_option_chip(
                "composer-thinking",
                "Thinking",
                thinking_display_label(s),
                popup == Some(ComposerOptionPicker::Thinking),
                l,
                |s: &mut State, _tx: &mut Tx| {
                    toggle_composer_option_popup(s, ComposerOptionPicker::Thinking)
                },
            )
            .max_w(180.0),
        )
}

fn composer(s: &State, l: Look) -> El {
    let t = l.theme.t;
    let spans = Highlighter::builtin().shared_spans(
        Some("markdown"),
        &s.composer.text,
        &l.theme.syntax,
        0,
    );
    let field = text_input(&s.composer, l.styles.composer)
        .key("composer")
        .label("Message")
        .placeholder("Message…", t.text_secondary)
        .color(t.text)
        .return_inserts_newline(true)
        .w_full()
        .min_w(0.0)
        .padding(10.0)
        .radius(8.0)
        .fill(t.bg)
        .spans_shared(spans)
        .on_edit(|s: &mut State| &mut s.composer);
    let field = auto_grow(field, 1, 10).grow(1.0).min_w(0.0);
    let send = el()
        .key("send")
        .h((l.styles.composer.line_px() + 22.0)
            .max(l.styles.ui_label.line_px() + 22.0)
            .max(40.0))
        .px(16.0)
        .center()
        .radius(8.0)
        .fill(l.theme.accent)
        .child(text("Send").font(l.styles.ui_label).color(t.bg))
        .on_press(|s: &mut State| send_prompt(s));
    let composer_row = row()
        .key("composer-row")
        .w_full()
        .gap(8.0)
        .padding(12.0)
        .center_y()
        .fill(t.card)
        .child(field)
        .child(send);
    col()
        .key("composer-shell")
        .w_full()
        .min_w(0.0)
        .fill(t.card)
        .child(composer_row)
        .child(composer_options_bar(s, l))
}

fn context_usage_percent(s: &State) -> Option<u32> {
    let usage = s.context_usage.as_ref()?;
    if usage.window.limit == 0 {
        return None;
    }
    Some(((usage.estimated_total as f64 / usage.window.limit as f64) * 100.0).round() as u32)
}

fn context_usage_text(s: &State) -> String {
    context_usage_percent(s)
        .map(|percent| format!("{percent}%"))
        .unwrap_or_else(|| "—".to_owned())
}

fn session_view(s: &State, session_id: &str, l: Look, width: f32) -> El {
    let t = l.theme.t;
    let title = s
        .session
        .as_ref()
        .and_then(|session| session.title.clone())
        .unwrap_or_else(|| session_id.to_owned());
    let usage_text = context_usage_text(s);
    let usage = row()
        .key("context-usage")
        .gap(6.0)
        .center_y()
        .label(format!("Context usage: {usage_text}"))
        .child(
            text(usage_text)
                .key("context-usage-value")
                .font(l.styles.ui_label)
                .color(l.theme.accent)
                .max_lines(1),
        );
    let media_button = el()
        .key("session-media-button")
        .role("button")
        .label("Session media")
        .size(32.0, 32.0)
        .center()
        .radius(6.0)
        .fill(Color::TRANSPARENT)
        .hover(t.hover)
        .press(t.press)
        .focusable(true)
        .child(icon(&ICON_PICTURE, 16.0).color(t.text_secondary))
        .on_press(|s: &mut State| open_media_grid(s));
    col()
        .key("convo")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(t.bg)
        .child(
            row()
                .key("conversation-header")
                .w_full()
                .min_h(52.0)
                .px(24.0)
                .py(12.0)
                .gap(12.0)
                .center_y()
                .fill(t.card)
                .child(
                    text(title)
                        .font(l.styles.ui_title)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .max_lines(1),
                )
                .child(usage)
                .child(media_button),
        )
        .child(messages_view(s, l, width))
        .child(composer(s, l))
}

fn settings_kit(l: Look) -> rune_kit::Kit {
    let t = l.theme.t;
    let dark = l.theme.dark;
    let mut k = rune_kit::Kit::neutral(dark);
    k.dark = dark;
    k.c.page = t.bg;
    k.c.bg_base = t.bg;
    k.c.bg_deep = t.bg;
    k.c.layer_01 = t.card;
    k.c.layer_02 = t.card;
    k.c.layer_03 = t.card;
    k.c.layer_04 = t.card;
    k.c.bg_inverse = t.text;
    k.c.bg_contrast = t.card;
    k.c.bg_button_neutral = t.card;
    k.c.bg_icon_button_contrast = t.card;
    k.c.bg_accent = l.theme.accent;
    k.c.submit_fg = t.bg;
    k.c.text_base = t.text;
    k.c.text_strong = t.text;
    k.c.text_muted = t.text_secondary;
    k.c.text_weak = t.text_secondary;
    k.c.text_faint = t.text_secondary;
    k.c.text_accent = l.theme.accent;
    k.c.text_inverse = t.bg;
    k.c.text_contrast = t.text;
    k.c.icon_base = t.text;
    k.c.icon_muted = t.text_secondary;
    k.c.icon_faint = t.text_secondary;
    k.c.icon_accent = l.theme.accent;
    k.c.icon_inverse = t.bg;
    k.c.icon_contrast = t.text;
    k.c.border_muted = t.separator;
    k.c.border_base = t.card_border;
    k.c.border_strong = t.card_border;
    k.c.border_focus = l.theme.accent;
    k.c.border_weak = t.separator;
    k.c.border_hover = t.card_border;
    k.c.border_active = l.theme.accent;
    k.c.hover = t.hover;
    k.c.pressed = t.press;
    k.c.scrim = Color::BLACK.alpha(0.35);
    k.c.knob = t.knob;
    k.c.knob_on = t.knob;
    k.c.surface_base = t.card;
    k.c.surface_weak = t.bg;
    k.c.surface_hover = t.hover;
    k.c.surface_raised = t.card;
    k.c.surface_raised_base = t.card;
    k.c.surface_raised_hover = t.card;
    k.c.surface_float = t.card;
    k.c.surface_disabled = t.bg;
    k.c.std_border = t.card_border;
    k.c.std_icon = t.text;
    k.c.std_icon_invert = t.bg;
    k.c.std_icon_strong = t.text;
    k.c.std_text = t.text;
    let ui = l.styles.ui_body;
    k.ty.ui = ui;
    k.ty.ui_medium = TextStyle {
        weight: 500.0,
        ..ui
    };
    k.ty.ui_compact = TextStyle {
        line_height: ui.size * 1.25,
        ..ui
    };
    k.ty.small = l.styles.ui_label;
    k.ty.small_medium = TextStyle {
        weight: 500.0,
        ..l.styles.ui_label
    };
    k.ty.body = ui;
    k.ty.body_medium = TextStyle {
        weight: 500.0,
        ..ui
    };
    k.ty.text_small = ui;
    k.ty.text_small_medium = TextStyle {
        weight: 500.0,
        ..ui
    };
    k.ty.text_xsmall = l.styles.ui_label;
    k.ty.text_xsmall_medium = TextStyle {
        weight: 500.0,
        ..l.styles.ui_label
    };
    k.ty.mono = TextStyle::new(ui.size, 400.0)
        .family(Family::Mono)
        .lh(ui.line_px());
    k
}

fn settings_section(key: &str, title: &str, rows: Vec<El>, l: Look) -> El {
    let t = l.theme.t;
    let mut card = col()
        .w_full()
        .min_w(0.0)
        .padding(4.0)
        .radius(10.0)
        .fill(t.card)
        .border(1.0, t.card_border);
    for (index, row) in rows.into_iter().enumerate() {
        if index > 0 {
            card = card.child(
                el().h(1.0).mx(12.0).fill(t.separator).a11y_hidden(),
            );
        }
        card = card.child(row);
    }
    col()
        .key(format!("settings-section-{key}"))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(
            text(title)
                .font(l.styles.ui_section)
                .color(t.text_secondary)
                .ml(8.0),
        )
        .child(card)
}

fn settings_row(key: &str, label: &str, control: El, l: Look) -> El {
    let t = l.theme.t;
    row()
        .key(format!("settings-row-{key}"))
        .w_full()
        .min_w(0.0)
        .min_h(44.0)
        .px(12.0)
        .py(8.0)
        .gap(12.0)
        .center_y()
        .justify_between()
        .child(
            text(label)
                .font(l.styles.ui_body)
                .color(t.text)
                .grow(1.0)
                .min_w(0.0),
        )
        .child(control)
}

fn settings_button(
    key: impl Into<String>,
    label: impl Into<String>,
    selected: bool,
    l: Look,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = l.theme.t;
    el()
        .key(key.into())
        .min_h(28.0)
        .px(10.0)
        .py(4.0)
        .center()
        .radius(6.0)
        .fill(if selected {
            l.theme.accent.alpha(0.18)
        } else {
            Color::TRANSPARENT
        })
        .border(1.0, if selected { l.theme.accent } else { t.card_border })
        .hover(t.hover)
        .press(t.press)
        .focusable(true)
        .child(
            text(label.into())
                .font(l.styles.ui_label)
                .color(if selected { t.text } else { t.text_secondary }),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| on_press(s, tx))
}

fn format_size(value: f32) -> String {
    if (value.fract()).abs() < 0.05 {
        format!("{value:.0} pt")
    } else {
        format!("{value:.1} pt")
    }
}

fn settings_stepper(key: &str, value: f32, field: SizeField, l: Look) -> El {
    let t = l.theme.t;
    row()
        .key(format!("settings-stepper-{key}"))
        .gap(6.0)
        .center_y()
        .child(settings_button(
            format!("{key}-minus"),
            "−",
            false,
            l,
            move |s, tx| adjust_text_size(s, -1.0, tx, field),
        ))
        .child(
            row()
                .w((l.styles.ui_label.size * 4.5).max(54.0))
                .center()
                .child(
                    text(format_size(value))
                        .font(l.styles.ui_label)
                        .color(t.text),
                ),
        )
        .child(settings_button(
            format!("{key}-plus"),
            "+",
            false,
            l,
            move |s, tx| adjust_text_size(s, 1.0, tx, field),
        ))
}

#[allow(clippy::too_many_arguments)]
fn font_picker(
    kit: &rune_kit::Kit,
    overlays: &mut Vec<El>,
    key: &'static str,
    label: &'static str,
    default_label: &'static str,
    current: Option<&str>,
    options: &[rune_kit::ComboboxOption],
    state: &rune_kit::ComboboxState,
    access: fn(&mut State) -> &mut rune_kit::ComboboxState,
    choose: fn(&mut State, Option<String>, &mut Tx),
) -> El {
    let current_id = current.unwrap_or(DEFAULT_FONT_ID);
    let current_label = current.unwrap_or(default_label);
    rune_kit::Combobox::new(key, state, options, move |s: &mut State| access(s))
        .label(label)
        .current(Some(current_id))
        .current_label(Some(current_label))
        .placeholder(default_label)
        .search_placeholder("Search installed fonts…")
        .width(220.0)
        .placement(rune_kit::Placement::BottomEnd)
        .on_choose(move |s: &mut State, chosen: &str, tx: &mut Tx| {
            access(s).close();
            let value = (chosen != DEFAULT_FONT_ID).then(|| chosen.to_owned());
            choose(s, value, tx);
        })
        .build(kit, overlays)
}

fn settings_view(s: &State, l: Look, width: f32, overlays: &mut Vec<El>) -> El {
    let t = l.theme.t;
    let kit = settings_kit(l);
    let (theme_id, theme_label) = if let Some(path) = &s.settings.theme_file {
        let label = s
            .theme_files
            .iter()
            .find(|file| file.path == *path)
            .map(|file| file.label.clone())
            .or_else(|| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "Custom".to_owned());
        (path.to_string_lossy().into_owned(), label)
    } else if let Some(id) = &s.settings.theme_id {
        let label = builtin_theme_label(id).unwrap_or_else(|| format!("Unknown ({id})"));
        (id.clone(), label)
    } else {
        (DEFAULT_THEME_ID.to_owned(), "Built-in".to_owned())
    };
    let mut theme_options = vec![rune_kit::ComboboxOption::new(DEFAULT_THEME_ID, "Built-in")];
    for theme in builtin_themes() {
        theme_options.push(
            rune_kit::ComboboxOption::new(theme.id.clone(), theme.name.clone())
                .detail(theme.source.clone()),
        );
    }
    for file in &s.theme_files {
        theme_options.push(rune_kit::ComboboxOption::new(
            file.path.to_string_lossy().into_owned(),
            file.label.clone(),
        ));
    }
    if let Some(path) = &s.settings.theme_file
        && !theme_options
            .iter()
            .any(|option| option.id == path.to_string_lossy())
    {
        theme_options.push(
            rune_kit::ComboboxOption::new(path.to_string_lossy().into_owned(), theme_label.clone())
                .detail("Loaded theme file"),
        );
    }
    if let Some(id) = &s.settings.theme_id
        && !theme_options.iter().any(|option| option.id == *id)
    {
        theme_options.push(
            rune_kit::ComboboxOption::new(id.clone(), theme_label.clone())
                .detail("Unknown built-in theme"),
        );
    }
    let theme_picker = rune_kit::Combobox::new(
        "theme-picker",
        &s.pickers.theme,
        &theme_options,
        |s: &mut State| &mut s.pickers.theme,
    )
    .label("Theme")
    .current(Some(theme_id.as_str()))
    .current_label(Some(theme_label.as_str()))
    .placeholder("Built-in")
    .width(280.0)
    .placement(rune_kit::Placement::BottomEnd)
    .on_choose(|s: &mut State, chosen: &str, tx: &mut Tx| {
        s.pickers.theme.close();
        if chosen == DEFAULT_THEME_ID {
            s.settings.theme_id = None;
            s.settings.theme_file = None;
        } else if builtin_themes().iter().any(|theme| theme.id == chosen) {
            s.settings.theme_id = Some(chosen.to_owned());
            s.settings.theme_file = None;
        } else {
            s.settings.theme_id = None;
            s.settings.theme_file = Some(PathBuf::from(chosen));
        }
        apply_settings_changes(s, tx);
    })
    .build(&kit, overlays);

    let scheme = row()
        .key("theme-scheme")
        .gap(6.0)
        .center_y()
        .child(settings_button(
            "theme-dark",
            "Dark",
            s.settings.dark,
            l,
            |s, tx| {
                s.settings.dark = true;
                apply_settings_changes(s, tx);
            },
        ))
        .child(settings_button(
            "theme-light",
            "Light",
            !s.settings.dark,
            l,
            |s, tx| {
                s.settings.dark = false;
                apply_settings_changes(s, tx);
            },
        ));
    let reload = settings_button(
        "themes-reload",
        "Reload",
        false,
        l,
        |s, tx| reload_themes(s, tx),
    );
    let markdown_mode = row()
        .key("markdown-mode")
        .gap(6.0)
        .center_y()
        .child(settings_button(
            "markdown-mode-highlight",
            "Highlight",
            s.settings.markdown == MarkdownMode::Highlight,
            l,
            |s, tx| {
                s.settings.markdown = MarkdownMode::Highlight;
                apply_settings_changes(s, tx);
            },
        ))
        .child(settings_button(
            "markdown-mode-render",
            "Render",
            s.settings.markdown == MarkdownMode::Render,
            l,
            |s, tx| {
                s.settings.markdown = MarkdownMode::Render;
                apply_settings_changes(s, tx);
            },
        ));
    let mut appearance_rows = vec![
        settings_row("theme-scheme-row", "Color scheme", scheme, l),
        settings_row("theme-file-row", "Theme file", theme_picker, l),
        settings_row("themes-reload-row", "Theme folder", reload, l),
        settings_row("markdown-mode-row", "Markdown rendering", markdown_mode, l),
    ];
    let dirs = theme_dirs()
        .into_iter()
        .map(|dir| dir.display().to_string())
        .collect::<Vec<_>>()
        .join("  ·  ");
    appearance_rows.push(
        row().px(12.0).pb(8.0).child(
            text(format!("Drop .json themes in: {dirs}"))
                .font(l.styles.ui_label)
                .color(t.text_secondary)
                .wrap_anywhere()
                .w_full()
                .min_w(0.0),
        ),
    );
    if let Some(error) = &s.settings_error {
        appearance_rows.push(
            row().px(12.0).pb(8.0).child(
                text(error.clone())
                    .font(l.styles.ui_label)
                    .color(rune::oklch(0.68, 0.18, 25.0))
                    .wrap_anywhere()
                    .w_full()
                    .min_w(0.0),
            ),
        );
    }

    let size_rows = vec![
        settings_row(
            "ui-size-row",
            "UI text size",
            settings_stepper("ui-size", s.settings.ui_size, SizeField::Ui, l),
            l,
        ),
        settings_row(
            "conversation-size-row",
            "Conversation text size",
            settings_stepper(
                "conversation-size",
                s.settings.conversation_size,
                SizeField::Conversation,
                l,
            ),
            l,
        ),
        settings_row(
            "composer-size-row",
            "Composer text size",
            settings_stepper(
                "composer-size",
                s.settings.composer_size,
                SizeField::Composer,
                l,
            ),
            l,
        ),
    ];

    let ui_font = font_picker(
        &kit,
        overlays,
        "ui-font",
        "UI font",
        "Default (Inter)",
        s.settings.ui_font.as_deref(),
        &s.font_options,
        &s.pickers.ui,
        |s| &mut s.pickers.ui,
        |s, value, tx| {
            s.settings.ui_font = value;
            apply_settings_changes(s, tx);
        },
    );
    let composer_font = font_picker(
        &kit,
        overlays,
        "composer-font",
        "Composer font",
        "Default (Inter)",
        s.settings.composer_font.as_deref(),
        &s.font_options,
        &s.pickers.composer,
        |s| &mut s.pickers.composer,
        |s, value, tx| {
            s.settings.composer_font = value;
            apply_settings_changes(s, tx);
        },
    );
    let conversation_font = font_picker(
        &kit,
        overlays,
        "conversation-font",
        "Conversation font",
        "Default (Inter)",
        s.settings.conversation_font.as_deref(),
        &s.font_options,
        &s.pickers.conversation,
        |s| &mut s.pickers.conversation,
        |s, value, tx| {
            s.settings.conversation_font = value;
            apply_settings_changes(s, tx);
        },
    );
    let mono_font = font_picker(
        &kit,
        overlays,
        "mono-font",
        "Monospace font",
        "Default (System Mono)",
        s.settings.mono_font.as_deref(),
        &s.mono_font_options,
        &s.pickers.mono,
        |s| &mut s.pickers.mono,
        |s, value, tx| {
            s.settings.mono_font = value;
            apply_settings_changes(s, tx);
        },
    );
    let font_rows = vec![
        settings_row("ui-font-row", "UI font", ui_font, l),
        settings_row("composer-font-row", "Composer font", composer_font, l),
        settings_row(
            "conversation-font-row",
            "Conversation font",
            conversation_font,
            l,
        ),
        settings_row("mono-font-row", "Monospace font", mono_font, l),
    ];

    let error_color = rune::oklch(0.68, 0.18, 25.0);
    let mut shortcut_rows = Vec::with_capacity(ShortcutAction::COUNT);
    for action in ShortcutAction::ALL {
        let index = action.index();
        let error = s.shortcut_errors[index].clone();
        let field = text_input(&s.shortcut_edits[index], l.styles.ui_body)
            .key(format!("shortcut-{}", action.id()))
            .label(action.label())
            .placeholder(action.default_spec(), t.text_secondary)
            .color(t.text)
            .single_line()
            .w(240.0)
            .h(32.0)
            .padding(6.0)
            .radius(6.0)
            .fill(t.bg)
            .border(
                1.0,
                if error.is_some() {
                    error_color
                } else {
                    t.card_border
                },
            )
            .on_edit(move |s: &mut State| &mut s.shortcut_edits[index])
            .on_input_change(move |s: &mut State, _tx: &mut Tx| {
                validate_shortcut_edit(s, action);
            })
            .on_focus_change(move |s: &mut State, focused, tx| {
                if !focused {
                    commit_shortcut_edit(s, action, tx);
                }
            })
            .on_submit(move |s: &mut State, tx: &mut Tx| {
                commit_shortcut_edit(s, action, tx);
            });
        let mut control = col().w(240.0).gap(2.0).child(field);
        if let Some(error) = error {
            control = control.child(
                text(error)
                    .font(l.styles.ui_label)
                    .color(error_color)
                    .wrap_anywhere()
                    .w_full()
                    .min_w(0.0),
            );
        }
        shortcut_rows.push(
            row()
                .key(format!("shortcut-row-{}", action.id()))
                .w_full()
                .min_w(0.0)
                .min_h(44.0)
                .px(12.0)
                .py(8.0)
                .gap(12.0)
                .center_y()
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(text(action.label()).font(l.styles.ui_body).color(t.text))
                        .child(
                            text(format!("Default: {}", action.default_spec()))
                                .font(l.styles.ui_label)
                                .color(t.text_secondary),
                        ),
                )
                .child(control),
        );
    }

    let footer = row()
        .key("settings-footer")
        .w_full()
        .gap(12.0)
        .center_y()
        .child(settings_button(
            "settings-reset",
            "Reset to defaults",
            false,
            l,
            |s, tx| reset_settings(s, tx),
        ))
        .child(
            text(format!(
                "Saved to {}",
                settings_path().display()
            ))
            .font(l.styles.ui_label)
            .color(t.text_secondary)
            .grow(1.0)
            .min_w(0.0)
            .wrap_anywhere(),
        );

    col()
        .key("settings-view")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(t.bg)
        .child(
            row()
                .w_full()
                .min_h(52.0)
                .px(24.0)
                .py(12.0)
                .center_y()
                .fill(t.card)
                .child(text("Settings").font(l.styles.ui_title).color(t.text).max_lines(1)),
        )
        .child(
            col()
                .key("settings-scroll")
                .w(width)
                .min_w(0.0)
                .shrink()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(
                    col()
                        .key("settings-content")
                        .w_full()
                        .min_w(0.0)
                        .padding(24.0)
                        .gap(16.0)
                        .child(settings_section(
                            "appearance",
                            "Appearance",
                            appearance_rows,
                            l,
                        ))
                        .child(settings_section("text-size", "Text size", size_rows, l))
                        .child(settings_section("fonts", "Fonts", font_rows, l))
                        .child(settings_section("shortcuts", "Shortcuts", shortcut_rows, l))
                        .child(footer),
                ),
        )
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    let l = s.look();
    let t = l.theme.t;
    let mut sidebar_scroll = col()
        .key("sidebar-scroll")
        .w_full()
        .min_w(0.0)
        .shrink()
        .grow(1.0)
        .min_h(0.0)
        .gap(2.0)
        .scroll(ScrollSpec::default());
    sidebar_scroll = sidebar_scroll.child(running_sessions(&s.running, l));
    sidebar_scroll = sidebar_scroll.child(projects_list(s, l));
    if !s.pending.is_empty() && s.running.is_empty() && s.projects.is_empty() {
        sidebar_scroll = sidebar_scroll.child(note("Loading…", l));
    }
    if let Some(error) = &s.error {
        sidebar_scroll = sidebar_scroll.child(note(error, l));
    }
    let settings_nav = row()
        .key("settings-nav")
        .w_full()
        .min_h(32.0)
        .px(10.0)
        .center_y()
        .radius(6.0)
        .fill(if s.show_settings {
            t.hover
        } else {
            Color::TRANSPARENT
        })
        .child(
            row()
                .gap(8.0)
                .center_y()
                .grow(1.0)
                .min_w(0.0)
                .child(
                    icon(&ICON_GEAR, 15.0).color(if s.show_settings {
                        l.theme.accent
                    } else {
                        t.text_secondary
                    }),
                )
                .child(
                    text("Settings")
                        .font(l.styles.ui_body)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0),
                ),
        )
        .on_press(|s: &mut State| {
            if s.show_settings {
                commit_all_shortcut_edits(s);
                s.show_settings = false;
            } else {
                open_settings(s);
            }
        });
    let sidebar = col()
        .key("sidebar")
        .w(220.0)
        .h_full()
        .padding(8.0)
        .gap(2.0)
        .fill(t.card)
        .child(sidebar_scroll)
        .child(settings_nav);

    let (window_width, window_height) = cx.window_size();
    let mut overlays = Vec::new();
    let main = if s.show_settings {
        settings_view(s, l, window_width - 220.0, &mut overlays)
    } else {
        match &s.open_session {
            Some(session_id) => session_view(s, session_id, l, window_width - 220.0),
            None => el().key("main").grow(1.0).h_full(),
        }
    };
    if !s.show_settings
        && s.open_session.is_some()
        && let Some(popup) =
            autocomplete_popup(s, l, (window_width - 220.0 - 120.0).max(260.0))
    {
        overlays.push(popup);
    }
    if !s.show_settings
        && s.open_session.is_some()
        && let Some(popup) =
            composer_options_popup(s, l, (window_width - 220.0 - 48.0).max(240.0))
    {
        overlays.push(popup);
    }
    if let Some(overlay) = image_overlay_view(s, l, window_width, window_height) {
        overlays.push(overlay);
    }
    if let Some(overlay) = media_grid_view(s, l, window_width, window_height) {
        overlays.push(overlay);
    }
    if let Some(request) = &s.popup_menu
        && request.is_open()
    {
        let kit = settings_kit(l);
        let _ = rune_kit::Menu::from_popup_menu(
            "context-menu",
            request,
            |s: &mut State, picked, tx: &mut Tx| {
                s.popup_menu = None;
                tx.resolve_popup_menu(picked);
            },
        )
        .build(&kit, &mut overlays);
    }

    // Explicit `transition` registers Rune's layer-effects hook. The default presence fade
    // (opacity on mounts/unmounts) emits an isolated `Kind::Layer` without registering it.
    // `instant_changes` lands click-driven layout and growth changes at once: expanding a large
    // agent group adds ~1900 nodes, and animating their growth made the whole window repaint for
    // seconds. Colours and loops keep their motion.
    let base = row()
        .transition(Transition::opacity())
        .instant_changes()
        .w_full()
        .h_full()
        .fill(t.bg)
        .child(sidebar)
        .child(main);
    rune_kit::root(base, overlays)
}

fn main() {
    let password = std::env::var("OPENCODE_SERVER_PASSWORD")
        .ok()
        .or_else(opencode_sdk::local_service_password)
        .expect("OPENCODE_SERVER_PASSWORD is not set and opencode/service.json has no password");
    let client = OpencodeClient::new_with_password(HOST, PORT, &password);
    AppSpec {
        setup: Some(setup),
        poll: Some(poll),
        ..AppSpec::without_init("EchoChamber", (960.0, 640.0), view)
    }
    .with_init(move || State::new(EchochamberClient::new(client)))
    .on_key_capture(on_key_capture)
    .on_popup_menu(on_popup_menu)
    .run();
}

#[cfg(test)]
mod headless_tests;
