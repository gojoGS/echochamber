use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::Duration;

use echo_sdk::client::EchochamberClient;
use opencode_sdk::{
    AgentInfo, CommandInfo, ContentKind, CreateWorktreeInput, FileDiffInfo, FileSystemEntry,
    FileSystemKind, FormInfo, InboxDelivery, InboxItem, McpServer, MessageContent,
    MessageKind, MessageTime, ModelInfo, ModelRef, OpencodeClient, PermissionRequest, Project,
    PromptAgentAttachment, PromptFileAttachment, PromptMention, PromptSkillAttachment,
    ProviderInfo, ReferenceInfo, RevertInfo, ServerEvent, Session, SessionCommandInput,
    SessionContextUsage, SessionLocation, SessionMessage, SessionOutcome, SessionPromptInput,
    SessionStats, SkillInfo, TokenUsage, UsageLimitsInfo, UsageLimitsMeter, VcsMode, Worktree,
};
use rune::tok::{self, Theme};
use rune::{
    Align, AppSpec, Color, ColorScheme, Cx, Cycle, Easing, El, Family, FileDialogOptions,
    Chord, ChordKey, ChordMod, FileHandle, GrowthSpec, Icon, Image, ImageCache, ImageFilter,
    ImageLimits, Key, KeyEvent, KeyPlatform, Keybind, Live, LoopSpec, Mods, Pixels, PointerPress,
    PopupItem, PopupMenu, PopupMenuRequest,
    ScrollSpec, SelectionMenuContext, Side, Span, SurfaceFit, TextCase, TextDecoration, TextEdit,
    TextStyle, Transition, Tx, Waker,
    auto_grow, col, el, icon, row, text, text_input,
};
use rune_kit::syntax::{Highlighter, Syntax, SyntaxTheme, lang_for_path};
use serde_json::Value;

mod brainstorm;
mod features;
mod files;
mod mobile;
mod panels;
mod review;
mod search;
mod share;
mod tabs;
mod pair;
mod quote;
mod servers;
pub use mobile::run_mobile;
pub use pair::{PAIR_URI_PREFIX, ServerCredentials, ServerOrigin, decode_pair_qr_luma};
pub use servers::ServerProfile;
pub type ServerConnection = ServerProfile;

pub type FileOpenHandler = fn(&str, &str) -> Result<(), String>;
pub type PairScanHandler = fn() -> Result<(), String>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairScanOutcome {
    Payload(String),
    Error(String),
    Cancelled,
}

/// Sends a user-facing notification through the platform host (Android) or desktop notifier.
pub type NotificationHandler = Arc<dyn Fn(&str, &str) + Send + Sync>;

static NOTIFICATION_HANDLER: Mutex<Option<NotificationHandler>> = Mutex::new(None);

/// Registers the platform notification sink. Desktop and Android install their own; headless
/// tests can install a recorder.
pub fn set_notification_handler(handler: impl Fn(&str, &str) + Send + Sync + 'static) {
    if let Ok(mut slot) = NOTIFICATION_HANDLER.lock() {
        *slot = Some(Arc::new(handler));
    }
}

fn notify_user(title: &str, body: &str) {
    let handler = NOTIFICATION_HANDLER
        .lock()
        .ok()
        .and_then(|slot| slot.clone());
    if let Some(handler) = handler {
        handler(title, body);
    }
}

fn session_notification_label(s: &State, session_id: &str) -> String {
    cached_session(s, session_id)
        .and_then(|session| session.title)
        .map(|title| title.trim().to_owned())
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| session_id.to_owned())
}

fn notification_error_text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => {
            let text = text.trim();
            (!text.is_empty()).then(|| text.to_owned())
        }
        Value::Object(map) => map
            .get("message")
            .or_else(|| map.get("error"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned),
        _ => None,
    }
}

fn start_desktop_notifications() {
    set_notification_handler(|title, body| {
        let title = title.to_owned();
        let body = body.to_owned();
        thread::spawn(move || {
            let _ = std::process::Command::new("notify-send")
                .arg("--app-name=EchoChamber")
                .arg("--icon=echochamber")
                .arg("--")
                .arg(title)
                .arg(body)
                .status();
        });
    });
}

static FILE_OPEN_HANDLER: OnceLock<FileOpenHandler> = OnceLock::new();
static PAIR_SCAN_HANDLER: OnceLock<PairScanHandler> = OnceLock::new();
static PAIR_SCAN_OUTCOME: Mutex<Option<PairScanOutcome>> = Mutex::new(None);
static PAIR_SCAN_WAKER: Mutex<Option<Waker>> = Mutex::new(None);

/// Registers the platform host's opener for local files fetched from the OpenCode server.
/// Android uses this to hand a cached copy to the system file handler; desktop opens via
/// Rune's `Tx::open_path` when no handler is registered.
pub fn set_file_open_handler(handler: FileOpenHandler) {
    let _ = FILE_OPEN_HANDLER.set(handler);
}

/// Registers the platform host's camera QR scanner for pairing credentials.
pub fn set_pair_scan_handler(handler: PairScanHandler) {
    let _ = PAIR_SCAN_HANDLER.set(handler);
}

/// Delivers a scanner outcome from the platform host and wakes the UI to consume it.
pub fn deliver_pair_scan_outcome(outcome: PairScanOutcome) {
    if let Ok(mut slot) = PAIR_SCAN_OUTCOME.lock() {
        *slot = Some(outcome);
    }
    let waker = PAIR_SCAN_WAKER.lock().ok().and_then(|slot| slot.clone());
    if let Some(waker) = waker {
        waker();
    }
}

fn set_pair_scan_waker(waker: Waker) {
    if let Ok(mut slot) = PAIR_SCAN_WAKER.lock() {
        *slot = Some(waker);
    }
}

fn take_pair_scan_outcome() -> Option<PairScanOutcome> {
    PAIR_SCAN_OUTCOME
        .lock()
        .ok()
        .and_then(|mut slot| slot.take())
}

fn request_pair_scan() -> Result<(), String> {
    let Some(handler) = PAIR_SCAN_HANDLER.get().copied() else {
        return Err("Camera scanning is not available on this device".to_owned());
    };
    handler()
}

const HOST: &str = "127.0.0.1";
const PORT: u16 = 4096;
const WORKERS: usize = 3;
const EVENT_SEEN_LIMIT: usize = 4096;
const MAX_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;
const EVENT_BACKOFF_MIN: Duration = Duration::from_millis(500);
const EVENT_BACKOFF_MAX: Duration = Duration::from_secs(15);
/// Events EchoChamber consumes. Large events that are not needed for state/transcript
/// (notably `session.tool.success`, whose payload carries full tool output) are omitted;
/// the open session is reconciled with targeted message/session GETs instead.
const EVENT_TYPES: &[&str] = &[
    "location.shutdown",
    "models-dev.refreshed",
    "config.updated",
    "agent.updated",
    "model.updated",
    "provider.updated",
    "command.updated",
    "skill.updated",
    "reference.updated",
    "project.updated",
    "worktree.updated",
    "worktree.resolved",
    "session.created",
    "session.agent.selected",
    "session.model.selected",
    "session.moved",
    "session.renamed",
    "session.metadata.updated",
    "session.permissions",
    "session.viewed",
    "session.archived",
    "session.unarchived",
    "session.deleted",
    "session.forked",
    "session.usage.updated",
    "session.status",
    "session.idle",
    "session.execution.started",
    "session.execution.succeeded",
    "session.execution.failed",
    "session.execution.interrupted",
    "session.text.started",
    "session.text.delta",
    "session.text.ended",
    "session.reasoning.started",
    "session.reasoning.delta",
    "session.reasoning.ended",
    "session.tool.called",
    "session.step.ended",
    "session.step.failed",
    "session.synthetic",
    "session.skill.activated",
    "session.shell.started",
    "session.shell.ended",
    "session.compaction.started",
    "session.compaction.ended",
    "session.compaction.failed",
    "session.revert.staged",
    "session.revert.cleared",
    "session.revert.committed",
    "session.inbox.delivered",
    "session.inbox.enqueued",
    "session.inbox.cancelled",
    "session.inbox.delivery.changed",
    "form.created",
    "form.replied",
    "form.cancelled",
    "permission.asked",
    "permission.replied",
    "filesystem.changed",
];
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

static ICON_FILE: Icon = Icon {
    name: "echochamber-file",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/></g>"#,
};

static ICON_FOLDER: Icon = Icon {
    name: "echochamber-folder",
    view: 24.0,
    body: r#"<path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/>"#,
};

static ICON_SEARCH: Icon = Icon {
    name: "echochamber-search",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="11" cy="11" r="7"/><path d="m20 20-3.5-3.5"/></g>"#,
};

static ICON_CLOCK: Icon = Icon {
    name: "echochamber-clock",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/></g>"#,
};

static ICON_MORE: Icon = Icon {
    name: "echochamber-more",
    view: 24.0,
    body: r#"<g fill="currentColor"><circle cx="5" cy="12" r="1.6"/><circle cx="12" cy="12" r="1.6"/><circle cx="19" cy="12" r="1.6"/></g>"#,
};

static ICON_WORKTREE: Icon = Icon {
    name: "echochamber-worktree",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="6" cy="6" r="2.5"/><circle cx="6" cy="18" r="2.5"/><circle cx="18" cy="9" r="2.5"/><path d="M6 8.5v7"/><path d="M18 11.5a5 5 0 0 1-5 5H6"/></g>"#,
};

static ICON_BRAINSTORM: Icon = Icon {
    name: "echochamber-brainstorm",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="5" cy="12" r="2.5"/><circle cx="19" cy="6" r="2.5"/><circle cx="19" cy="18" r="2.5"/><path d="M7.2 11 16.7 7"/><path d="m7.2 13 9.5 4"/></g>"#,
};

static ICON_REFRESH: Icon = Icon {
    name: "echochamber-refresh",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 1 1-3-6.7L21 8"/><path d="M21 3v5h-5"/></g>"#,
};

static ICON_QR: Icon = Icon {
    name: "echochamber-qr",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="7" height="7" rx="1"/><rect x="14" y="3" width="7" height="7" rx="1"/><rect x="3" y="14" width="7" height="7" rx="1"/><path d="M14 14h3v3h-3z"/><path d="M20 14v3"/><path d="M14 20h7"/><path d="M20 20h.01"/></g>"#,
};

static ICON_PLUS: Icon = Icon {
    name: "echochamber-plus",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M12 5v14"/><path d="M5 12h14"/></g>"#,
};

static ICON_SEND: Icon = Icon {
    name: "echochamber-send",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 19V5"/><path d="m5 12 7-7 7 7"/></g>"#,
};

const IMAGE_THUMB_W: f32 = 112.0;
const IMAGE_THUMB_H: f32 = 80.0;
const MEDIA_TILE_W: f32 = 148.0;
const MEDIA_TILE_H: f32 = 108.0;
const IMAGE_SCALE: f32 = 2.0;
const IMAGE_FULL_BOX: [f32; 2] = [1400.0, 1000.0];
const MARKDOWN_IMAGE_MAX_SIDE: u32 = 4096;
const MARKDOWN_IMAGE_MAX_PIXELS: u64 = 4096 * 4096;
const MARKDOWN_IMAGE_MAX_ALLOC: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AgentStepKind {
    Thinking,
    ToolCall,
    Read,
    Write,
    Skill,
    Shell,
    Compaction,
    Subagent,
    Synthetic,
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
            Self::Subagent => &ICON_PERSON,
            Self::Synthetic => &ICON_INFO,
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
            Self::Subagent => rune::oklch(lightness, 0.11, 330.0),
            Self::Synthetic => rune::oklch(lightness, 0.08, 270.0),
        }
    }
}

fn error_color(dark: bool) -> Color {
    rune::oklch(if dark { 0.72 } else { 0.55 }, 0.17, 25.0)
}

fn warning_color(dark: bool) -> Color {
    rune::oklch(if dark { 0.80 } else { 0.62 }, 0.13, 75.0)
}

/// Softens non-primary message accents without stripping their identifying hue.
fn muted_color(color: Color) -> Color {
    let [l, a, b, alpha] = color.to_oklab();
    Color::from_oklab([l, a * 0.8, b * 0.8, alpha])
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
            let name = part
                .extra
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("tool");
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

#[derive(Clone, Debug, PartialEq, Eq)]
struct ServerFileRef {
    fetch_path: String,
    location: Option<String>,
    name: String,
    mime: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum OpenTarget {
    ServerFile(ServerFileRef),
    DataUri(String),
}

impl OpenTarget {
    fn display_name(&self) -> String {
        match self {
            Self::ServerFile(file) => file.name.clone(),
            Self::DataUri(uri) => data_uri_file_name(uri),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Request {
    Running,
    Projects,
    ProjectSessions {
        project_id: String,
        directory: String,
    },
    ProjectWorktrees {
        project_id: String,
    },
    ProjectWorktreeStatuses {
        canonical: String,
        directories: Vec<String>,
    },
    MergeWorktree {
        project_id: String,
        canonical: String,
        directory: String,
    },
    Session(String),
    BrainstormSessions,
    Messages(String),
    OlderMessages {
        session: String,
        cursor: String,
        attempt: u8,
    },
    Message {
        session: String,
        message: String,
    },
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
    CreateSession {
        directory: Option<String>,
    },
    CreateProject {
        directory: String,
    },
    ListDirectory {
        path: String,
    },
    CreateWorktree {
        project_id: String,
        name: String,
    },
    RemoveWorktree {
        project_id: String,
        directory: String,
        force: bool,
    },
    ForkSession {
        session: String,
        before: Option<String>,
    },
    DeleteSession {
        session: String,
    },
    SetSessionArchived {
        session: String,
        archived: bool,
    },
    RenameSession {
        session: String,
        title: String,
    },
    MoveSessionToWorktree {
        session: String,
        project_id: String,
        name: String,
    },
    InterruptSession {
        session: String,
        take_back: bool,
    },
    StageRevert {
        session: String,
        message: String,
    },
    ClearRevert {
        session: String,
    },
    RevertThenPrompt {
        session: String,
        input: SessionPromptInput,
    },
    RevertThenCommand {
        session: String,
        input: SessionCommandInput,
    },
    CompactSession {
        session: String,
    },
    ExportSession {
        session: String,
        path: Option<String>,
    },
    SessionStats {
        project: Option<String>,
    },
    UsageLimits {
        directory: Option<String>,
    },
    McpServers {
        directory: Option<String>,
    },
    SessionInbox {
        session: String,
    },
    CancelInboxItem {
        session: String,
        item: String,
    },
    UpdateInboxDelivery {
        session: String,
        item: String,
        delivery: InboxDelivery,
    },
    SessionPermissions {
        session: String,
    },
    ReplyPermission {
        session: String,
        request: String,
        decision: String,
        message: Option<String>,
    },
    SessionForms {
        session: String,
    },
    ReplyForm {
        session: String,
        form: String,
        answer: Value,
    },
    CancelForm {
        session: String,
        form: String,
    },
    SessionDiff {
        session: String,
    },
    VcsDiff {
        directory: String,
        mode: VcsMode,
    },
    FsList {
        directory: String,
        path: String,
    },
    FsRead {
        directory: String,
        path: String,
    },
    SearchSessions,
    FindFiles {
        directory: Option<String>,
        query: String,
    },
    ReadAttachment {
        handle: AttachmentHandle,
        session: Option<String>,
    },
    ReadMarkdownImage {
        session_id: String,
        directory: String,
        src: String,
    },
    OpenReference {
        target: OpenTarget,
    },
}

#[derive(Clone, Debug)]
struct AttachmentHandle(FileHandle);

impl PartialEq for AttachmentHandle {
    fn eq(&self, other: &Self) -> bool {
        self.0.name() == other.0.name()
            && self.0.mime() == other.0.mime()
            && self.0.size() == other.0.size()
    }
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
    BuiltinCommand,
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

struct BuiltinCommand {
    name: &'static str,
    description: &'static str,
}

const BUILTIN_COMMANDS: &[BuiltinCommand] = &[
    BuiltinCommand {
        name: "fork",
        description: "Fork session (optionally before a message id)",
    },
    BuiltinCommand {
        name: "new",
        description: "New session (optionally for a project or directory)",
    },
    BuiltinCommand {
        name: "undo",
        description: "Undo previous message",
    },
    BuiltinCommand {
        name: "redo",
        description: "Redo cleared revert",
    },
    BuiltinCommand {
        name: "timeline",
        description: "Jump to message",
    },
    BuiltinCommand {
        name: "stats",
        description: "Usage statistics",
    },
    BuiltinCommand {
        name: "rename",
        description: "Rename session",
    },
    BuiltinCommand {
        name: "compact",
        description: "Compact session",
    },
    BuiltinCommand {
        name: "export",
        description: "Export session transcript",
    },
    BuiltinCommand {
        name: "find",
        description: "Find in session",
    },
    BuiltinCommand {
        name: "mcps",
        description: "MCP servers",
    },
    BuiltinCommand {
        name: "brainstorm",
        description: "Open brainstorming workspace",
    },
];

fn builtin_command(name: &str) -> Option<&'static BuiltinCommand> {
    BUILTIN_COMMANDS.iter().find(|command| command.name == name)
}

#[derive(Clone, Debug, PartialEq)]
struct ProjectSession {
    session: Session,
    latest_user: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
struct ProjectWorktree {
    worktree: Worktree,
    sessions: Vec<ProjectSession>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorktreeState {
    Active,
    Merged,
    Dirty,
    Conflicts,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WorktreeStatus {
    state: WorktreeState,
    branch: Option<String>,
    base: Option<String>,
}

impl WorktreeStatus {
    fn unknown() -> Self {
        Self {
            state: WorktreeState::Unknown,
            branch: None,
            base: None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct PartRef {
    message: usize,
    part: usize,
}

#[derive(Clone, Debug)]
enum ConversationRowKind {
    User { message: usize },
    AssistantText { message: usize, part: usize },
    AssistantOther { message: usize, part: usize },
    Step { message: usize, part: usize },
    Group { parts: Vec<PartRef>, label: String },
    Images { keys: Vec<String> },
    Synthetic { message: usize },
    Subagent { message: usize },
    System { message: usize },
    Skill { message: usize },
    Shell { message: usize },
    AgentSwitched { message: usize },
    ModelSwitched { message: usize },
    LocationSwitched { message: usize },
    Compaction { message: usize },
    Idle { message: usize },
    Other { message: usize },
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
    NewSession,
    ForkSession,
    UndoMessage,
    RedoMessage,
    CompactSession,
    RenameSession,
    FindInSession,
    OpenTimeline,
    OpenSessionMenu,
    InterruptSession,
    TogglePromptFold,
    NextTab,
    PreviousTab,
    NextRecentTab,
    PreviousRecentTab,
    CloseTab,
    OpenCommandPalette,
    OpenSearch,
    OpenFilesPanel,
    OpenReviewPanel,
    OpenMediaPanel,
    OpenBrainstorm,
    OpenSettings,
    NewDraftTab,
    ReopenClosedTab,
    ReopenClosedWindow,
    CloseActivePanel,
    MoveTabLeft,
    MoveTabRight,
    ExportSession,
    UsageStatistics,
    McpServers,
    OpenForkDialog,
    TogglePinCurrentSession,
    ToggleHideCurrentSession,
    ToggleArchiveCurrentSession,
    CyclePanelPlacement,
    UsageLimits,
}

impl ShortcutAction {
    const ALL: [Self; 54] = [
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
        Self::NewSession,
        Self::ForkSession,
        Self::UndoMessage,
        Self::RedoMessage,
        Self::CompactSession,
        Self::RenameSession,
        Self::FindInSession,
        Self::OpenTimeline,
        Self::OpenSessionMenu,
        Self::InterruptSession,
        Self::TogglePromptFold,
        Self::NextTab,
        Self::PreviousTab,
        Self::NextRecentTab,
        Self::PreviousRecentTab,
        Self::CloseTab,
        Self::OpenCommandPalette,
        Self::OpenSearch,
        Self::OpenFilesPanel,
        Self::OpenReviewPanel,
        Self::OpenMediaPanel,
        Self::OpenBrainstorm,
        Self::OpenSettings,
        Self::NewDraftTab,
        Self::ReopenClosedTab,
        Self::ReopenClosedWindow,
        Self::CloseActivePanel,
        Self::MoveTabLeft,
        Self::MoveTabRight,
        Self::ExportSession,
        Self::UsageStatistics,
        Self::McpServers,
        Self::OpenForkDialog,
        Self::TogglePinCurrentSession,
        Self::ToggleHideCurrentSession,
        Self::ToggleArchiveCurrentSession,
        Self::CyclePanelPlacement,
        Self::UsageLimits,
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
            Self::NewSession => 16,
            Self::ForkSession => 17,
            Self::UndoMessage => 18,
            Self::RedoMessage => 19,
            Self::CompactSession => 20,
            Self::RenameSession => 21,
            Self::FindInSession => 22,
            Self::OpenTimeline => 23,
            Self::OpenSessionMenu => 24,
            Self::InterruptSession => 25,
            Self::TogglePromptFold => 26,
            Self::NextTab => 27,
            Self::PreviousTab => 28,
            Self::NextRecentTab => 29,
            Self::PreviousRecentTab => 30,
            Self::CloseTab => 31,
            Self::OpenCommandPalette => 32,
            Self::OpenSearch => 33,
            Self::OpenFilesPanel => 34,
            Self::OpenReviewPanel => 35,
            Self::OpenMediaPanel => 36,
            Self::OpenBrainstorm => 37,
            Self::OpenSettings => 38,
            Self::NewDraftTab => 39,
            Self::ReopenClosedTab => 40,
            Self::ReopenClosedWindow => 41,
            Self::CloseActivePanel => 42,
            Self::MoveTabLeft => 43,
            Self::MoveTabRight => 44,
            Self::ExportSession => 45,
            Self::UsageStatistics => 46,
            Self::McpServers => 47,
            Self::OpenForkDialog => 48,
            Self::TogglePinCurrentSession => 49,
            Self::ToggleHideCurrentSession => 50,
            Self::ToggleArchiveCurrentSession => 51,
            Self::CyclePanelPlacement => 52,
            Self::UsageLimits => 53,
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
            Self::NewSession => "new_session",
            Self::ForkSession => "fork_session",
            Self::UndoMessage => "undo_message",
            Self::RedoMessage => "redo_message",
            Self::CompactSession => "compact_session",
            Self::RenameSession => "rename_session",
            Self::FindInSession => "find_in_session",
            Self::OpenTimeline => "open_timeline",
            Self::OpenSessionMenu => "open_session_menu",
            Self::InterruptSession => "interrupt_session",
            Self::TogglePromptFold => "toggle_prompt_fold",
            Self::NextTab => "next_tab",
            Self::PreviousTab => "previous_tab",
            Self::NextRecentTab => "next_recent_tab",
            Self::PreviousRecentTab => "previous_recent_tab",
            Self::CloseTab => "close_tab",
            Self::OpenCommandPalette => "open_command_palette",
            Self::OpenSearch => "open_search",
            Self::OpenFilesPanel => "open_files_panel",
            Self::OpenReviewPanel => "open_review_panel",
            Self::OpenMediaPanel => "open_media_panel",
            Self::OpenBrainstorm => "open_brainstorm",
            Self::OpenSettings => "open_settings",
            Self::NewDraftTab => "new_draft_tab",
            Self::ReopenClosedTab => "reopen_closed_tab",
            Self::ReopenClosedWindow => "reopen_closed_window",
            Self::CloseActivePanel => "close_active_panel",
            Self::MoveTabLeft => "move_tab_left",
            Self::MoveTabRight => "move_tab_right",
            Self::ExportSession => "export_session",
            Self::UsageStatistics => "usage_statistics",
            Self::McpServers => "mcp_servers",
            Self::OpenForkDialog => "open_fork_dialog",
            Self::TogglePinCurrentSession => "toggle_pin_current_session",
            Self::ToggleHideCurrentSession => "toggle_hide_current_session",
            Self::ToggleArchiveCurrentSession => "toggle_archive_current_session",
            Self::CyclePanelPlacement => "cycle_panel_placement",
            Self::UsageLimits => "usage_limits",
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
            Self::NewSession => "New session",
            Self::ForkSession => "Fork session",
            Self::UndoMessage => "Undo previous message",
            Self::RedoMessage => "Redo",
            Self::CompactSession => "Compact session",
            Self::RenameSession => "Rename session",
            Self::FindInSession => "Find in session",
            Self::OpenTimeline => "Open timeline",
            Self::OpenSessionMenu => "Open session actions",
            Self::InterruptSession => "Interrupt session",
            Self::TogglePromptFold => "Toggle long prompt fold",
            Self::NextTab => "Next tab",
            Self::PreviousTab => "Previous tab",
            Self::NextRecentTab => "Next recently used tab",
            Self::PreviousRecentTab => "Previous recently used tab",
            Self::CloseTab => "Close tab",
            Self::OpenCommandPalette => "Open command palette",
            Self::OpenSearch => "Open search",
            Self::OpenFilesPanel => "Open project files",
            Self::OpenReviewPanel => "Open review changes",
            Self::OpenMediaPanel => "Open session media",
            Self::OpenBrainstorm => "Open brainstorming workspace",
            Self::OpenSettings => "Open settings",
            Self::NewDraftTab => "New draft tab",
            Self::ReopenClosedTab => "Reopen closed tab",
            Self::ReopenClosedWindow => "Reopen closed window",
            Self::CloseActivePanel => "Close active panel",
            Self::MoveTabLeft => "Move tab left",
            Self::MoveTabRight => "Move tab right",
            Self::ExportSession => "Export session",
            Self::UsageStatistics => "Usage statistics",
            Self::McpServers => "MCP servers",
            Self::OpenForkDialog => "Open fork session dialog",
            Self::TogglePinCurrentSession => "Pin/unpin current session",
            Self::ToggleHideCurrentSession => "Hide/unhide current session",
            Self::ToggleArchiveCurrentSession => "Archive/unarchive current session",
            Self::CyclePanelPlacement => "Cycle active panel placement",
            Self::UsageLimits => "Plan usage limits",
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
            Self::NewSession => "alt+n",
            Self::ForkSession => "alt+shift+f",
            Self::UndoMessage => "alt+z",
            Self::RedoMessage => "alt+shift+z",
            Self::CompactSession => "alt+shift+c",
            Self::RenameSession => "alt+r",
            Self::FindInSession => "ctrl+f",
            Self::OpenTimeline => "alt+g",
            Self::OpenSessionMenu => "alt+a",
            Self::InterruptSession => "ctrl+escape",
            Self::TogglePromptFold => "alt+x",
            Self::NextTab => "alt+shift+right",
            Self::PreviousTab => "alt+shift+left",
            Self::NextRecentTab => "ctrl+tab",
            Self::PreviousRecentTab => "ctrl+shift+tab",
            Self::CloseTab => "ctrl+q",
            Self::OpenCommandPalette
            | Self::OpenSearch
            | Self::OpenFilesPanel
            | Self::OpenReviewPanel
            | Self::OpenMediaPanel
            | Self::OpenBrainstorm
            | Self::OpenSettings
            | Self::NewDraftTab
            | Self::ReopenClosedTab
            | Self::ReopenClosedWindow
            | Self::CloseActivePanel
            | Self::MoveTabLeft
            | Self::MoveTabRight
            | Self::ExportSession
            | Self::UsageStatistics
            | Self::McpServers
            | Self::OpenForkDialog
            | Self::TogglePinCurrentSession
            | Self::ToggleHideCurrentSession
            | Self::ToggleArchiveCurrentSession
            | Self::CyclePanelPlacement
            | Self::UsageLimits => "none",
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

fn split_shortcut_alternatives(spec: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    for (index, ch) in spec.char_indices() {
        if ch != ',' {
            continue;
        }
        let prefix = spec[start..index].trim_end();
        if let Some(before) = prefix.strip_suffix('+') {
            let before = before.trim_end();
            if !before.is_empty() && !before.ends_with('+') {
                // A comma directly after a modifier plus is the comma key ("ctrl+,").
                continue;
            }
        }
        parts.push(&spec[start..index]);
        start = index + 1;
    }
    parts.push(&spec[start..]);
    parts
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ShortcutBinding {
    /// Comma-separated alternatives, each a space-separated chord sequence.
    sequences: Vec<Vec<Chord>>,
}

impl ShortcutBinding {
    fn parse(spec: &str) -> Result<Self, String> {
        let spec = spec.trim();
        if spec.is_empty() || spec.eq_ignore_ascii_case("none") {
            return Ok(Self {
                sequences: Vec::new(),
            });
        }
        // Rune's parser covers single chords and comma alternatives, including literal
        // punctuation keys. Multi-chord sequences fall through to the sequence parser.
        if let Ok(binding) = spec.parse::<Keybind>() {
            return Ok(Self {
                sequences: binding.chords().iter().map(|chord| vec![*chord]).collect(),
            });
        }
        let mut sequences = Vec::new();
        for part in split_shortcut_alternatives(spec) {
            let part = part.trim();
            if part.is_empty() {
                return Err("invalid key chord: empty alternative".to_owned());
            }
            let mut chords = Vec::new();
            let mut pending = String::new();
            for token in part.split_whitespace() {
                if !pending.is_empty() {
                    pending.push(' ');
                }
                pending.push_str(token);
                if let Ok(chord) = pending.parse::<Chord>() {
                    chords.push(chord);
                    pending.clear();
                }
            }
            if !pending.is_empty() {
                return Err(format!("invalid key chord: {pending}"));
            }
            if chords.is_empty() {
                return Err(format!("invalid key chord: {part}"));
            }
            sequences.push(chords);
        }
        if sequences.is_empty() {
            return Err(format!("invalid key chord: {spec}"));
        }
        Ok(Self { sequences })
    }

    fn is_empty(&self) -> bool {
        self.sequences.is_empty()
    }

    fn from_sequence(sequence: Vec<Chord>) -> Self {
        Self {
            sequences: vec![sequence],
        }
    }

    fn spec(&self) -> String {
        self.sequences
            .iter()
            .map(|sequence| {
                sequence
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn label(&self) -> String {
        self.sequences
            .iter()
            .map(|sequence| {
                sequence
                    .iter()
                    .map(Chord::label)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn chords_match_platform(a: &Chord, b: &Chord) -> bool {
    a.same_keys(b, KeyPlatform::current())
}

/// Two bindings collide when any sequence is an exact copy or a prefix of another.
fn shortcuts_conflict(a: &ShortcutBinding, b: &ShortcutBinding) -> bool {
    a.sequences.iter().any(|left| {
        b.sequences.iter().any(|right| {
            let common = left.len().min(right.len());
            common > 0
                && (0..common).all(|index| chords_match_platform(&left[index], &right[index]))
        })
    })
}

fn shortcut_conflicts_for(
    s: &State,
    action: ShortcutAction,
    binding: &ShortcutBinding,
) -> Vec<ShortcutAction> {
    ShortcutAction::ALL
        .iter()
        .copied()
        .filter(|other| *other != action)
        .filter(|other| {
            s.compiled_shortcuts[other.index()]
                .as_ref()
                .is_some_and(|other_binding| shortcuts_conflict(binding, other_binding))
        })
        .collect()
}

fn conflict_names(conflicts: &[ShortcutAction]) -> String {
    conflicts
        .iter()
        .map(|action| action.label())
        .collect::<Vec<_>>()
        .join(", ")
}

fn chord_from_event(event: &KeyEvent) -> Option<Chord> {
    let key = match &event.key {
        Key::Text(text) => {
            let mut chars = text.chars();
            let ch = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            ChordKey::Char(ch)
        }
        Key::Command(ch) => ChordKey::Char(*ch),
        Key::Enter => ChordKey::Enter,
        Key::Backspace => ChordKey::Backspace,
        Key::Delete => ChordKey::Delete,
        Key::Left => ChordKey::Left,
        Key::Right => ChordKey::Right,
        Key::Up => ChordKey::Up,
        Key::Down => ChordKey::Down,
        Key::Home => ChordKey::Home,
        Key::End => ChordKey::End,
        Key::PageUp => ChordKey::PageUp,
        Key::PageDown => ChordKey::PageDown,
        Key::Insert => ChordKey::Insert,
        Key::PrintScreen => ChordKey::PrintScreen,
        Key::CapsLock => ChordKey::CapsLock,
        Key::NumLock => ChordKey::NumLock,
        Key::ScrollLock => ChordKey::ScrollLock,
        Key::ModeChange => ChordKey::ModeChange,
        Key::GroupNext => ChordKey::GroupNext,
        Key::Pause => ChordKey::Pause,
        Key::Escape => ChordKey::Escape,
        Key::Tab => ChordKey::Tab,
        Key::Function(number) => ChordKey::Function(*number),
        Key::ContextMenu => ChordKey::ContextMenu,
        Key::Media(media) => ChordKey::Media(*media),
        Key::BrowserBack => ChordKey::BrowserBack,
        Key::BrowserForward => ChordKey::BrowserForward,
        Key::Modifier { .. } => return None,
        _ => return None,
    };
    let mut chord = Chord::new(key);
    if event.mods.ctrl {
        chord = chord.with(ChordMod::Ctrl);
    }
    if event.mods.alt {
        chord = chord.with(ChordMod::Alt);
    }
    if event.mods.shift {
        chord = chord.with(ChordMod::Shift);
    }
    if event.mods.cmd && !event.mods.ctrl {
        chord = chord.with(ChordMod::Primary);
    }
    if event.mods.logo && !event.mods.cmd {
        chord = chord.with(ChordMod::Super);
    }
    Some(chord)
}

#[derive(Clone, Debug)]
struct ShortcutCapture {
    action: ShortcutAction,
    chords: Vec<Chord>,
}

fn start_shortcut_capture(s: &mut State, action: ShortcutAction) {
    clear_chord_pending(s);
    s.shortcut_capture = Some(ShortcutCapture {
        action,
        chords: Vec::new(),
    });
}

fn cancel_shortcut_capture(s: &mut State) {
    s.shortcut_capture = None;
}

fn finish_shortcut_editing(s: &mut State) {
    s.shortcut_capture = None;
    clear_chord_pending(s);
}

fn save_shortcut_binding(s: &mut State, action: ShortcutAction, binding: Option<ShortcutBinding>) {
    let spec = binding
        .as_ref()
        .map(ShortcutBinding::spec)
        .unwrap_or_else(|| "none".to_owned());
    s.settings.shortcuts.set(action, spec);
    s.compiled_shortcuts[action.index()] = binding.filter(|binding| !binding.is_empty());
    s.shortcut_capture = None;
    clear_chord_pending(s);
    save_shortcut_settings(s);
}

fn save_shortcut_capture(s: &mut State) {
    let Some(capture) = s.shortcut_capture.clone() else {
        return;
    };
    if capture.chords.is_empty() {
        return;
    }
    save_shortcut_binding(
        s,
        capture.action,
        Some(ShortcutBinding::from_sequence(capture.chords)),
    );
}

fn reset_shortcut_action(s: &mut State, action: ShortcutAction) {
    let binding = ShortcutBinding::parse(action.default_spec()).ok();
    save_shortcut_binding(s, action, binding);
}

fn handle_shortcut_capture_key(s: &mut State, event: &KeyEvent) -> bool {
    if matches!(event.key, Key::Modifier { .. }) {
        return true;
    }
    let plain = event.mods.is_empty();
    if plain && event.key == Key::Escape {
        cancel_shortcut_capture(s);
        return true;
    }
    if plain && event.key == Key::Enter {
        save_shortcut_capture(s);
        return true;
    }
    if plain && event.key == Key::Backspace {
        if let Some(capture) = s.shortcut_capture.as_mut()
            && !capture.chords.is_empty()
        {
            capture.chords.pop();
            return true;
        }
    }
    if let Some(chord) = chord_from_event(event)
        && let Some(capture) = s.shortcut_capture.as_mut()
        && capture.chords.len() < 6
    {
        capture.chords.push(chord);
    }
    true
}

fn compile_shortcuts(shortcuts: &Shortcuts) -> [Option<ShortcutBinding>; ShortcutAction::COUNT] {
    std::array::from_fn(|index| {
        let action = ShortcutAction::ALL[index];
        ShortcutBinding::parse(shortcuts.spec(action))
            .ok()
            .filter(|binding| !binding.is_empty())
    })
}

#[derive(Clone, Copy, Debug)]
struct ShortcutPrefix {
    action: ShortcutAction,
    sequence: usize,
    next: usize,
}

enum ShortcutMatch {
    Action(ShortcutAction),
    Prefix,
    None,
}

const SHORTCUT_CHORD_TIMEOUT: Duration = Duration::from_millis(1800);

fn clear_chord_pending(s: &mut State) {
    s.shortcut_chord_pending.clear();
    s.shortcut_chord_pending_at = None;
}

fn match_shortcut_event(s: &mut State, event: &KeyEvent, tx: &Tx) -> ShortcutMatch {
    if s
        .shortcut_chord_pending_at
        .is_some_and(|at| at.elapsed() > SHORTCUT_CHORD_TIMEOUT)
    {
        clear_chord_pending(s);
    }
    if !s.shortcut_chord_pending.is_empty() {
        let mut next_candidates = Vec::new();
        let mut completed = None;
        for candidate in s.shortcut_chord_pending.clone() {
            let Some(binding) = s.compiled_shortcuts[candidate.action.index()].as_ref() else {
                continue;
            };
            let Some(sequence) = binding.sequences.get(candidate.sequence) else {
                continue;
            };
            let Some(chord) = sequence.get(candidate.next) else {
                continue;
            };
            if !chord.matches_tx(event, tx) {
                continue;
            }
            if candidate.next + 1 >= sequence.len() {
                if completed.is_none() {
                    completed = Some(candidate.action);
                }
            } else {
                next_candidates.push(ShortcutPrefix {
                    action: candidate.action,
                    sequence: candidate.sequence,
                    next: candidate.next + 1,
                });
            }
        }
        if let Some(action) = completed {
            clear_chord_pending(s);
            return ShortcutMatch::Action(action);
        }
        if !next_candidates.is_empty() {
            s.shortcut_chord_pending = next_candidates;
            s.shortcut_chord_pending_at = Some(std::time::Instant::now());
            return ShortcutMatch::Prefix;
        }
        // The pending chord was cancelled; let the event start a fresh binding.
        clear_chord_pending(s);
    }
    let mut prefixes = Vec::new();
    for action in ShortcutAction::ALL {
        let Some(binding) = s.compiled_shortcuts[action.index()].as_ref() else {
            continue;
        };
        for (sequence_index, sequence) in binding.sequences.iter().enumerate() {
            let Some(first) = sequence.first() else {
                continue;
            };
            if !first.matches_tx(event, tx) {
                continue;
            }
            if sequence.len() == 1 {
                return ShortcutMatch::Action(action);
            }
            prefixes.push(ShortcutPrefix {
                action,
                sequence: sequence_index,
                next: 1,
            });
        }
    }
    if !prefixes.is_empty() {
        s.shortcut_chord_pending = prefixes;
        s.shortcut_chord_pending_at = Some(std::time::Instant::now());
        return ShortcutMatch::Prefix;
    }
    ShortcutMatch::None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThemeMode {
    System,
    Light,
    Dark,
}

impl ThemeMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    fn from_value(value: Option<&Value>, legacy_dark: bool) -> Self {
        match value
            .and_then(Value::as_str)
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("system" | "auto") => Self::System,
            Some("light") => Self::Light,
            Some("dark") => Self::Dark,
            _ if legacy_dark => Self::Dark,
            _ => Self::Light,
        }
    }

    fn resolve(self, system_dark: bool) -> bool {
        match self {
            Self::System => system_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }

    fn color_scheme(self) -> ColorScheme {
        match self {
            Self::System => ColorScheme::System,
            Self::Light => ColorScheme::Light,
            Self::Dark => ColorScheme::Dark,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct AppSettings {
    ui_size: f32,
    conversation_size: f32,
    composer_size: f32,
    dark: bool,
    theme_mode: ThemeMode,
    markdown: MarkdownMode,
    theme_id: Option<String>,
    theme_file: Option<PathBuf>,
    ui_font: Option<String>,
    composer_font: Option<String>,
    conversation_font: Option<String>,
    mono_font: Option<String>,
    shortcuts: Shortcuts,
    pinned_projects: Vec<String>,
    archived_projects: Vec<String>,
    favorite_models: Vec<String>,
    panel_placement: panels::PanelPlacement,
    panel_width: f32,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            ui_size: 13.0,
            conversation_size: 13.0,
            composer_size: 13.0,
            dark: true,
            theme_mode: ThemeMode::Dark,
            markdown: MarkdownMode::Highlight,
            theme_id: None,
            theme_file: None,
            ui_font: None,
            composer_font: None,
            conversation_font: None,
            mono_font: None,
            shortcuts: Shortcuts::default(),
            pinned_projects: Vec::new(),
            archived_projects: Vec::new(),
            favorite_models: Vec::new(),
            panel_placement: panels::PanelPlacement::Sidebar,
            panel_width: 380.0,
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
    #[cfg(any(target_os = "android", target_os = "ios"))]
    if let Some(dirs) = rune::dirs::AppDirs::new("dev.echochamber") {
        return dirs.config().to_path_buf();
    }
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
    let dark = v
        .get("dark")
        .and_then(Value::as_bool)
        .unwrap_or(defaults.dark);
    let theme_mode = ThemeMode::from_value(v.get("theme_mode"), dark);
    let dark = match theme_mode {
        ThemeMode::Light => false,
        ThemeMode::Dark => true,
        ThemeMode::System => dark,
    };
    AppSettings {
        ui_size: size("ui_size", defaults.ui_size),
        conversation_size: size("conversation_size", defaults.conversation_size),
        composer_size: size("composer_size", defaults.composer_size),
        dark,
        theme_mode,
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
        archived_projects: v
            .get("archived_projects")
            .or_else(|| v.get("hidden_projects"))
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
        panel_placement: panels::PanelPlacement::from_value(v.get("panel_placement")),
        panel_width: v
            .get("panel_width")
            .and_then(Value::as_f64)
            .map(|value| (value as f32).clamp(240.0, 900.0))
            .unwrap_or(defaults.panel_width),
    }
}

fn settings_to_value(s: &AppSettings) -> Value {
    serde_json::json!({
        "ui_size": s.ui_size,
        "conversation_size": s.conversation_size,
        "composer_size": s.composer_size,
        "dark": s.dark,
        "theme_mode": s.theme_mode.as_str(),
        "markdown": s.markdown.as_str(),
        "theme_id": s.theme_id,
        "theme_file": s.theme_file.as_ref().map(|path| path.to_string_lossy().into_owned()),
        "ui_font": s.ui_font,
        "composer_font": s.composer_font,
        "conversation_font": s.conversation_font,
        "mono_font": s.mono_font,
        "shortcuts": s.shortcuts.to_value(),
        "pinned_projects": s.pinned_projects,
        "archived_projects": s.archived_projects,
        "favorite_models": s.favorite_models,
        "panel_placement": s.panel_placement.id(),
        "panel_width": s.panel_width,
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
        fs::create_dir_all(parent)
            .map_err(|error| format!("Could not create settings directory: {error}"))?;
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
                format!(
                    "{base} ({})",
                    dir.file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("theme")
                )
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

#[derive(Clone, Copy, Debug)]
struct AppThemeSet {
    dark: AppTheme,
    light: AppTheme,
}

impl AppThemeSet {
    fn select(self, dark: bool) -> AppTheme {
        if dark { self.dark } else { self.light }
    }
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
        0x000000, 0x800000, 0x008000, 0x808000, 0x000080, 0x800080, 0x008080, 0xc0c0c0, 0x808080,
        0xff0000, 0x00ff00, 0xffff00, 0x0000ff, 0xff00ff, 0x00ffff, 0xffffff,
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
        control_track: get(&[
            "v2-background-bg-layer-03",
            "color-v2-background-bg-layer-03",
        ])
        .unwrap_or(border_subtle),
        control_off: get(&[
            "v2-background-bg-layer-03",
            "color-v2-background-bg-layer-03",
        ])
        .unwrap_or(border_subtle),
        indicator: get(&["backgroundElement", "v2-background-bg-layer-01"]).unwrap_or(card),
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

fn load_app_theme_for(settings: &AppSettings, dark: bool) -> (AppTheme, Option<String>) {
    if let Some(path) = settings.theme_file.as_ref() {
        return match load_theme_file(path, dark) {
            Ok(theme) => (theme, None),
            Err(error) => (AppTheme::builtin(dark), Some(error)),
        };
    }
    if let Some(id) = settings.theme_id.as_deref() {
        return match builtin_theme(id, dark) {
            Ok(theme) => (theme, None),
            Err(error) => (AppTheme::builtin(dark), Some(error)),
        };
    }
    (AppTheme::builtin(dark), None)
}

fn load_app_themes(settings: &AppSettings) -> (AppThemeSet, Option<String>) {
    let (dark, dark_error) = load_app_theme_for(settings, true);
    let (light, light_error) = load_app_theme_for(settings, false);
    (
        AppThemeSet { dark, light },
        dark_error.or(light_error),
    )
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
    let escapes = name
        .bytes()
        .filter(|byte| matches!(byte, b'\\' | b'"'))
        .count();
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

/// Selection highlight for raw selectable text, matching Markdown's `Kit::selection()`.
fn selection_highlight(l: Look) -> Color {
    l.theme.accent.alpha(0.3)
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
        session_meta: HashMap<String, SessionMeta>,
    },
    ProjectSessions {
        project_id: String,
        sessions: Vec<ProjectSession>,
    },
    ProjectWorktrees {
        project_id: String,
        worktrees: Vec<ProjectWorktree>,
    },
    WorktreeStatuses {
        statuses: Vec<(String, WorktreeStatus)>,
    },
    WorktreeMerged {
        project_id: String,
        directory: String,
        base: String,
    },
    Session(Box<Session>),
    BrainstormSessions(Vec<Session>),
    Messages {
        session_id: String,
        messages: Vec<SessionMessage>,
        next_cursor: Option<String>,
    },
    Message {
        session_id: String,
        message: Box<SessionMessage>,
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
    SessionCreated(Box<Session>),
    ProjectCreated(Box<Session>),
    DirectoryListed {
        path: String,
        directory: String,
        entries: Vec<FileSystemEntry>,
    },
    WorktreeCreated {
        project_id: String,
        worktree: Worktree,
        session: Box<Session>,
    },
    WorktreeRemoved {
        project_id: String,
        directory: String,
    },
    WorktreeRemoveNeedsForce {
        project_id: String,
        directory: String,
        message: String,
    },
    SessionForked(Box<Session>),
    SessionDeleted {
        session_id: String,
    },
    SessionArchiveUpdated {
        session_id: String,
        archived: bool,
    },
    SessionRenamed(Box<Session>),
    SessionMovedToWorktree {
        worktree: Worktree,
        session: Option<Box<Session>>,
    },
    SessionInterrupted {
        session_id: String,
        interrupted: bool,
        /// The interrupted prompt's projected message, when it was taken back.
        restored: Option<serde_json::Value>,
    },
    RevertStaged {
        session_id: String,
        revert: RevertInfo,
    },
    RevertCleared {
        session_id: String,
    },
    SessionCompacted {
        session_id: String,
    },
    SessionExported {
        session_id: String,
        path: String,
    },
    SessionStats {
        stats: SessionStats,
    },
    UsageLimits {
        limits: Option<UsageLimitsInfo>,
    },
    McpServers {
        servers: Vec<McpServer>,
    },
    SessionInbox {
        session_id: String,
        items: Vec<InboxItem>,
    },
    InboxUpdated {
        session_id: String,
    },
    Permissions {
        session_id: String,
        requests: Vec<PermissionRequest>,
    },
    Forms {
        session_id: String,
        forms: Vec<FormInfo>,
    },
    PermissionReplied {
        session_id: String,
        request_id: String,
    },
    FormReplied {
        session_id: String,
        form_id: String,
    },
    SessionDiff {
        session_id: String,
        files: Vec<FileDiffInfo>,
    },
    VcsDiff {
        directory: String,
        files: Vec<FileDiffInfo>,
    },
    FsDirectory {
        directory: String,
        path: String,
        entries: Vec<FileSystemEntry>,
    },
    FsFile {
        directory: String,
        path: String,
        bytes: Vec<u8>,
    },
    SearchSessions(Vec<Session>),
    FilesFound {
        query: String,
        entries: Vec<FileSystemEntry>,
    },
    AttachmentReady {
        name: String,
        uri: String,
        is_image: bool,
    },
    MarkdownImage {
        session_id: String,
        directory: String,
        src: String,
        bytes: Vec<u8>,
    },
    FileReady {
        path: String,
        mime: String,
    },
}

struct Res {
    cmd: Cmd,
    result: Result<Payload, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EventStatus {
    Disconnected,
    Connected,
}

enum EventMsg {
    Connected { stream: Option<String> },
    Disconnected,
    Event(ServerEvent),
}

fn is_syncing(s: &State) -> bool {
    !s.pending.is_empty() || (s.event_status == EventStatus::Disconnected && s.event_connected_once)
}

/// The I/O half of the app: moved to the worker pool at startup.
struct Services {
    client: EchochamberClient,
    cmd_rx: mpsc::Receiver<Cmd>,
    res_tx: mpsc::Sender<Res>,
    event_tx: mpsc::Sender<EventMsg>,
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

#[derive(Clone)]
struct CachedMessages {
    messages: Vec<SessionMessage>,
    cursor: Option<String>,
}

#[derive(Clone, Default)]
struct MarkdownImageLookup {
    images: Rc<HashMap<String, Image>>,
    overlay_keys: Rc<HashMap<String, String>>,
}

#[derive(Clone, Debug, PartialEq)]
struct SessionMeta {
    project_id: String,
    is_subagent: bool,
    title: Option<String>,
    idle: Option<f64>,
    viewed: Option<f64>,
    archived: bool,
}

impl SessionMeta {
    fn is_unread(&self) -> bool {
        self.idle
            .is_some_and(|idle| self.viewed.is_none_or(|viewed| viewed < idle))
    }
}

struct ImageOverlay {
    keys: Vec<String>,
    index: usize,
}

#[derive(Clone, Default)]
struct ComposerBuffer {
    edit: TextEdit,
    mentions: Vec<ComposerMention>,
    files: Vec<ComposerAttachment>,
    comments: Vec<quote::PendingComment>,
    loading: usize,
}

impl ComposerBuffer {
    fn is_empty(&self) -> bool {
        self.edit.text.is_empty()
            && self.mentions.is_empty()
            && self.files.is_empty()
            && self.comments.is_empty()
            && self.loading == 0
    }
}

/// All per-server data and runtime channels that move with the active connection when the user
/// switches servers. Shared UI chrome (settings, theme, mobile shell) stays on `State`.
struct SavedServerView {
    services: Option<Services>,
    cmd_tx: mpsc::Sender<Cmd>,
    res_rx: mpsc::Receiver<Res>,
    event_rx: mpsc::Receiver<EventMsg>,
    next_id: u64,
    event_status: EventStatus,
    event_connected_once: bool,
    event_stream_id: Option<String>,
    event_seen_ids: HashSet<String>,
    event_seen_order: VecDeque<String>,
    durable_seq: HashMap<String, u64>,
    pending: HashMap<u64, Request>,
    running: Vec<Session>,
    projects: Vec<Project>,
    project_latest_finished: HashMap<String, f64>,
    session_meta: HashMap<String, SessionMeta>,
    unread_projects: HashSet<String>,
    expanded_projects: HashSet<String>,
    archived_open: bool,
    collapsed_session_children: HashSet<String>,
    collapsed_worktree_sessions: HashSet<String>,
    project_sessions: HashMap<String, Vec<ProjectSession>>,
    project_worktrees: HashMap<String, Vec<ProjectWorktree>>,
    worktree_statuses: HashMap<String, WorktreeStatus>,
    open_session: Option<String>,
    session: Option<Session>,
    messages: Vec<SessionMessage>,
    messages_cursor: Option<String>,
    message_cache: HashMap<String, CachedMessages>,
    context_usage: Option<SessionContextUsage>,
    read_images: HashMap<String, ReadImage>,
    markdown_image_keys: HashMap<String, String>,
    markdown_image_requested: HashSet<String>,
    image_cache: Option<ImageCache>,
    image_overlay: Option<ImageOverlay>,
    media_grid_open: bool,
    open_blocks: HashSet<String>,
    focused_target: Option<String>,
    inspect_target: Option<String>,
    inspect_edit: TextEdit,
    scroll_live: Live<[f32; 2]>,
    composer: TextEdit,
    autocomplete: AutocompleteState,
    session_options: SessionOptionsState,
    composer_mentions: Vec<ComposerMention>,
    composer_files: Vec<ComposerAttachment>,
    composer_buffers: HashMap<String, ComposerBuffer>,
    attachment_loading: usize,
    attachment_menu_open: bool,
    error: Option<String>,
    notice: Option<String>,
    session_menu_open: bool,
    fork_dialog_open: bool,
    fork_dialog_session: Option<String>,
    fork_dialog_messages: Vec<SessionMessage>,
    timeline_open: bool,
    rename_open: bool,
    rename_target: Option<String>,
    rename_edit: TextEdit,
    find_open: bool,
    find_edit: TextEdit,
    show_stats: bool,
    stats: Option<SessionStats>,
    stats_error: Option<String>,
    stats_loading: bool,
    stats_scope: Option<String>,
    show_usage_limits: bool,
    usage_limits: Option<UsageLimitsInfo>,
    usage_limits_error: Option<String>,
    usage_limits_loading: bool,
    show_mcps: bool,
    mcp_servers: Option<Vec<McpServer>>,
    mcps_error: Option<String>,
    mcps_loading: bool,
    project_create_open: bool,
    project_create_path: TextEdit,
    project_create_browse_path: String,
    project_create_entries: Vec<FileSystemEntry>,
    project_create_loading_path: Option<String>,
    project_create_error: Option<String>,
    worktree_create_open: bool,
    worktree_create_project: Option<String>,
    worktree_create_name: TextEdit,
    worktree_create_error: Option<String>,
    worktree_remove_open: bool,
    worktree_remove_project: Option<String>,
    worktree_remove_directory: Option<String>,
    worktree_remove_force: bool,
    worktree_remove_error: Option<String>,
    brainstorm: brainstorm::BrainstormState,
    features: features::FeatureState,
}

struct ServerEntry {
    profile: ServerProfile,
    saved: Option<SavedServerView>,
}

impl SavedServerView {
    fn new(client: EchochamberClient) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (res_tx, res_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        Self {
            services: Some(Services {
                client,
                cmd_rx,
                res_tx,
                event_tx,
            }),
            cmd_tx,
            res_rx,
            event_rx,
            next_id: 0,
            event_status: EventStatus::Disconnected,
            event_connected_once: false,
            event_stream_id: None,
            event_seen_ids: HashSet::new(),
            event_seen_order: VecDeque::new(),
            durable_seq: HashMap::new(),
            pending: HashMap::new(),
            running: Vec::new(),
            projects: Vec::new(),
            project_latest_finished: HashMap::new(),
            session_meta: HashMap::new(),
            unread_projects: HashSet::new(),
            expanded_projects: HashSet::new(),
            archived_open: false,
            collapsed_session_children: HashSet::new(),
            collapsed_worktree_sessions: HashSet::new(),
            project_sessions: HashMap::new(),
            project_worktrees: HashMap::new(),
            worktree_statuses: HashMap::new(),
            open_session: None,
            session: None,
            messages: Vec::new(),
            messages_cursor: None,
            message_cache: HashMap::new(),
            context_usage: None,
            read_images: HashMap::new(),
            markdown_image_keys: HashMap::new(),
            markdown_image_requested: HashSet::new(),
            image_cache: None,
            image_overlay: None,
            media_grid_open: false,
            open_blocks: HashSet::new(),
            focused_target: None,
            inspect_target: None,
            inspect_edit: TextEdit::default(),
            scroll_live: Live::new([0.0, 0.0]),
            composer: TextEdit::default(),
            autocomplete: AutocompleteState::default(),
            session_options: SessionOptionsState::default(),
            composer_mentions: Vec::new(),
            composer_files: Vec::new(),
            composer_buffers: HashMap::new(),
            attachment_loading: 0,
            attachment_menu_open: false,
            error: None,
            notice: None,
            session_menu_open: false,
            fork_dialog_open: false,
            fork_dialog_session: None,
            fork_dialog_messages: Vec::new(),
            timeline_open: false,
            rename_open: false,
            rename_target: None,
            rename_edit: TextEdit::default(),
            find_open: false,
            find_edit: TextEdit::default(),
            show_stats: false,
            stats: None,
            stats_error: None,
            stats_loading: false,
            stats_scope: None,
            show_usage_limits: false,
            usage_limits: None,
            usage_limits_error: None,
            usage_limits_loading: false,
            show_mcps: false,
            mcp_servers: None,
            mcps_error: None,
            mcps_loading: false,
            project_create_open: false,
            project_create_path: TextEdit::default(),
            project_create_browse_path: String::new(),
            project_create_entries: Vec::new(),
            project_create_loading_path: None,
            project_create_error: None,
            worktree_create_open: false,
            worktree_create_project: None,
            worktree_create_name: TextEdit::default(),
            worktree_create_error: None,
            worktree_remove_open: false,
            worktree_remove_project: None,
            worktree_remove_directory: None,
            worktree_remove_force: false,
            worktree_remove_error: None,
            brainstorm: brainstorm::BrainstormState::default(),
            features: features::FeatureState::default(),
        }
    }
}

struct State {
    services: Option<Services>,
    cmd_tx: mpsc::Sender<Cmd>,
    res_rx: mpsc::Receiver<Res>,
    event_rx: mpsc::Receiver<EventMsg>,
    next_id: u64,
    event_status: EventStatus,
    event_connected_once: bool,
    event_stream_id: Option<String>,
    event_seen_ids: HashSet<String>,
    event_seen_order: VecDeque<String>,
    durable_seq: HashMap<String, u64>,
    pending: HashMap<u64, Request>,
    running: Vec<Session>,
    projects: Vec<Project>,
    project_latest_finished: HashMap<String, f64>,
    session_meta: HashMap<String, SessionMeta>,
    unread_projects: HashSet<String>,
    expanded_projects: HashSet<String>,
    archived_open: bool,
    collapsed_session_children: HashSet<String>,
    collapsed_worktree_sessions: HashSet<String>,
    project_sessions: HashMap<String, Vec<ProjectSession>>,
    project_worktrees: HashMap<String, Vec<ProjectWorktree>>,
    worktree_statuses: HashMap<String, WorktreeStatus>,
    open_session: Option<String>,
    session: Option<Session>,
    messages: Vec<SessionMessage>,
    messages_cursor: Option<String>,
    message_cache: HashMap<String, CachedMessages>,
    context_usage: Option<SessionContextUsage>,
    read_images: HashMap<String, ReadImage>,
    markdown_image_keys: HashMap<String, String>,
    markdown_image_requested: HashSet<String>,
    image_cache: Option<ImageCache>,
    image_overlay: Option<ImageOverlay>,
    media_grid_open: bool,
    open_blocks: HashSet<String>,
    focused_target: Option<String>,
    inspect_target: Option<String>,
    inspect_edit: TextEdit,
    scroll_live: Live<[f32; 2]>,
    compiled_shortcuts: [Option<ShortcutBinding>; ShortcutAction::COUNT],
    shortcut_chord_pending: Vec<ShortcutPrefix>,
    shortcut_chord_pending_at: Option<std::time::Instant>,
    shortcut_capture: Option<ShortcutCapture>,
    composer: TextEdit,
    autocomplete: AutocompleteState,
    session_options: SessionOptionsState,
    composer_mentions: Vec<ComposerMention>,
    composer_files: Vec<ComposerAttachment>,
    composer_buffers: HashMap<String, ComposerBuffer>,
    attachment_loading: usize,
    attachment_menu_open: bool,
    error: Option<String>,
    settings: AppSettings,
    styles: Styles,
    app_themes: AppThemeSet,
    system_dark: AtomicBool,
    theme_files: Vec<ThemeFile>,
    settings_error: Option<String>,
    show_settings: bool,
    command_palette_open: bool,
    command_palette_selected: usize,
    command_palette_search: TextEdit,
    popup_menu: Option<PopupMenuRequest>,
    notice: Option<String>,
    session_menu_open: bool,
    fork_dialog_open: bool,
    fork_dialog_session: Option<String>,
    fork_dialog_messages: Vec<SessionMessage>,
    timeline_open: bool,
    rename_open: bool,
    rename_target: Option<String>,
    rename_edit: TextEdit,
    find_open: bool,
    find_edit: TextEdit,
    show_stats: bool,
    stats: Option<SessionStats>,
    stats_error: Option<String>,
    stats_loading: bool,
    stats_scope: Option<String>,
    show_usage_limits: bool,
    usage_limits: Option<UsageLimitsInfo>,
    usage_limits_error: Option<String>,
    usage_limits_loading: bool,
    show_mcps: bool,
    mcp_servers: Option<Vec<McpServer>>,
    mcps_error: Option<String>,
    mcps_loading: bool,
    project_create_open: bool,
    project_create_path: TextEdit,
    project_create_browse_path: String,
    project_create_entries: Vec<FileSystemEntry>,
    project_create_loading_path: Option<String>,
    project_create_error: Option<String>,
    worktree_create_open: bool,
    worktree_create_project: Option<String>,
    worktree_create_name: TextEdit,
    worktree_create_error: Option<String>,
    worktree_remove_open: bool,
    worktree_remove_project: Option<String>,
    worktree_remove_directory: Option<String>,
    worktree_remove_force: bool,
    worktree_remove_error: Option<String>,
    font_options: Vec<rune_kit::ComboboxOption>,
    mono_font_options: Vec<rune_kit::ComboboxOption>,
    font_options_loaded: bool,
    pickers: Pickers,
    runtime_style_applied: bool,
    mobile_drawer_open: bool,
    mobile_server_settings: bool,
    mobile_server_form: bool,
    mobile_settings_open: bool,
    mobile_host: TextEdit,
    mobile_port: TextEdit,
    mobile_password: TextEdit,
    mobile_connect_error: Option<String>,
    mobile_waker: Option<Waker>,
    mobile_started: bool,
    mobile_prev_open_session: Option<String>,
    mobile_prev_show_settings: bool,
    mobile_scan_in_flight: bool,
    mobile_resolve_in_flight: bool,
    server_credentials: Option<ServerCredentials>,
    pair_qr: Option<Pixels>,
    pair_qr_error: Option<String>,
    show_pair: bool,
    server_entries: Vec<ServerEntry>,
    active_server: usize,
    server_draft: bool,
    show_servers: bool,
    server_form_open: bool,
    server_form_editing: Option<String>,
    server_save_error: Option<String>,
    runtime_waker: Option<Waker>,
    workers_started: bool,
    brainstorm: brainstorm::BrainstormState,
    share: share::ShareState,
    features: features::FeatureState,
}

impl State {
    fn new(client: EchochamberClient) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (res_tx, res_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let settings = load_settings();
        let (app_themes, settings_error) = load_app_themes(&settings);
        let styles = Styles::from_settings(&settings);
        let compiled_shortcuts = compile_shortcuts(&settings.shortcuts);
        let ui_font = css_font(settings.ui_font.as_deref(), "Inter");
        let mono_font = css_font(settings.mono_font.as_deref(), "ui-monospace");
        rune::text::choose_families(&ui_font, &mono_font);
        let mut state = Self {
            services: Some(Services {
                client,
                cmd_rx,
                res_tx,
                event_tx,
            }),
            cmd_tx,
            res_rx,
            event_rx,
            next_id: 0,
            event_status: EventStatus::Disconnected,
            event_connected_once: false,
            event_stream_id: None,
            event_seen_ids: HashSet::new(),
            event_seen_order: VecDeque::new(),
            durable_seq: HashMap::new(),
            pending: HashMap::new(),
            running: Vec::new(),
            projects: Vec::new(),
            project_latest_finished: HashMap::new(),
            session_meta: HashMap::new(),
            unread_projects: HashSet::new(),
            expanded_projects: HashSet::new(),
            archived_open: false,
            collapsed_session_children: HashSet::new(),
            collapsed_worktree_sessions: HashSet::new(),
            project_sessions: HashMap::new(),
            project_worktrees: HashMap::new(),
            worktree_statuses: HashMap::new(),
            open_session: None,
            session: None,
            messages: Vec::new(),
            messages_cursor: None,
            message_cache: HashMap::new(),
            context_usage: None,
            read_images: HashMap::new(),
            markdown_image_keys: HashMap::new(),
            markdown_image_requested: HashSet::new(),
            image_cache: None,
            image_overlay: None,
            media_grid_open: false,
            open_blocks: HashSet::new(),
            focused_target: None,
            inspect_target: None,
            inspect_edit: TextEdit::default(),
            scroll_live: Live::new([0.0, 0.0]),
            compiled_shortcuts,
            shortcut_chord_pending: Vec::new(),
            shortcut_chord_pending_at: None,
            shortcut_capture: None,
            composer: TextEdit::default(),
            autocomplete: AutocompleteState::default(),
            session_options: SessionOptionsState::default(),
            composer_mentions: Vec::new(),
            composer_files: Vec::new(),
            composer_buffers: HashMap::new(),
            attachment_loading: 0,
            attachment_menu_open: false,
            error: None,
            settings,
            styles,
            app_themes,
            system_dark: AtomicBool::new(true),
            theme_files: discover_theme_files(),
            settings_error,
            show_settings: false,
            command_palette_open: false,
            command_palette_selected: 0,
            command_palette_search: TextEdit::default(),
            popup_menu: None,
            notice: None,
            session_menu_open: false,
            fork_dialog_open: false,
            fork_dialog_session: None,
            fork_dialog_messages: Vec::new(),
            timeline_open: false,
            rename_open: false,
            rename_target: None,
            rename_edit: TextEdit::default(),
            find_open: false,
            find_edit: TextEdit::default(),
            show_stats: false,
            stats: None,
            stats_error: None,
            stats_loading: false,
            stats_scope: None,
            show_usage_limits: false,
            usage_limits: None,
            usage_limits_error: None,
            usage_limits_loading: false,
            show_mcps: false,
            mcp_servers: None,
            mcps_error: None,
            mcps_loading: false,
            project_create_open: false,
            project_create_path: TextEdit::default(),
            project_create_browse_path: String::new(),
            project_create_entries: Vec::new(),
            project_create_loading_path: None,
            project_create_error: None,
            worktree_create_open: false,
            worktree_create_project: None,
            worktree_create_name: TextEdit::default(),
            worktree_create_error: None,
            worktree_remove_open: false,
            worktree_remove_project: None,
            worktree_remove_directory: None,
            worktree_remove_force: false,
            worktree_remove_error: None,
            font_options: Vec::new(),
            mono_font_options: Vec::new(),
            font_options_loaded: false,
            pickers: Pickers::default(),
            runtime_style_applied: false,
            mobile_drawer_open: false,
            mobile_server_settings: false,
            mobile_server_form: false,
            mobile_settings_open: false,
            mobile_host: TextEdit::new("10.0.2.2"),
            mobile_port: TextEdit::new("4096"),
            mobile_password: TextEdit::default(),
            mobile_connect_error: None,
            mobile_waker: None,
            mobile_started: false,
            mobile_prev_open_session: None,
            mobile_prev_show_settings: false,
            mobile_scan_in_flight: false,
            mobile_resolve_in_flight: false,
            server_credentials: None,
            pair_qr: None,
            pair_qr_error: None,
            show_pair: false,
            server_entries: vec![ServerEntry {
                profile: ServerProfile::placeholder(),
                saved: None,
            }],
            active_server: 0,
            server_draft: false,
            show_servers: false,
            server_form_open: false,
            server_form_editing: None,
            server_save_error: None,
            runtime_waker: None,
            workers_started: false,
            brainstorm: brainstorm::BrainstormState::default(),
            share: share::ShareState::default(),
            features: features::FeatureState::default(),
        };
        tabs::restore_persisted(&mut state);
        state
    }

    fn capture_view(&mut self) -> SavedServerView {
        let (dummy_cmd_tx, _) = mpsc::channel();
        let (_dummy_res_tx, dummy_res_rx) = mpsc::channel();
        let (_dummy_event_tx, dummy_event_rx) = mpsc::channel();
        SavedServerView {
            services: self.services.take(),
            cmd_tx: std::mem::replace(&mut self.cmd_tx, dummy_cmd_tx),
            res_rx: std::mem::replace(&mut self.res_rx, dummy_res_rx),
            event_rx: std::mem::replace(&mut self.event_rx, dummy_event_rx),
            next_id: std::mem::take(&mut self.next_id),
            event_status: std::mem::replace(&mut self.event_status, EventStatus::Disconnected),
            event_connected_once: std::mem::take(&mut self.event_connected_once),
            event_stream_id: self.event_stream_id.take(),
            event_seen_ids: std::mem::take(&mut self.event_seen_ids),
            event_seen_order: std::mem::take(&mut self.event_seen_order),
            durable_seq: std::mem::take(&mut self.durable_seq),
            pending: std::mem::take(&mut self.pending),
            running: std::mem::take(&mut self.running),
            projects: std::mem::take(&mut self.projects),
            project_latest_finished: std::mem::take(&mut self.project_latest_finished),
            session_meta: std::mem::take(&mut self.session_meta),
            unread_projects: std::mem::take(&mut self.unread_projects),
            expanded_projects: std::mem::take(&mut self.expanded_projects),
            archived_open: std::mem::take(&mut self.archived_open),
            collapsed_session_children: std::mem::take(&mut self.collapsed_session_children),
            collapsed_worktree_sessions: std::mem::take(&mut self.collapsed_worktree_sessions),
            project_sessions: std::mem::take(&mut self.project_sessions),
            project_worktrees: std::mem::take(&mut self.project_worktrees),
            worktree_statuses: std::mem::take(&mut self.worktree_statuses),
            open_session: self.open_session.take(),
            session: self.session.take(),
            messages: std::mem::take(&mut self.messages),
            messages_cursor: self.messages_cursor.take(),
            message_cache: std::mem::take(&mut self.message_cache),
            context_usage: self.context_usage.take(),
            read_images: std::mem::take(&mut self.read_images),
            markdown_image_keys: std::mem::take(&mut self.markdown_image_keys),
            markdown_image_requested: std::mem::take(&mut self.markdown_image_requested),
            image_cache: self.image_cache.take(),
            image_overlay: self.image_overlay.take(),
            media_grid_open: std::mem::take(&mut self.media_grid_open),
            open_blocks: std::mem::take(&mut self.open_blocks),
            focused_target: self.focused_target.take(),
            inspect_target: self.inspect_target.take(),
            inspect_edit: std::mem::take(&mut self.inspect_edit),
            scroll_live: std::mem::replace(&mut self.scroll_live, Live::new([0.0, 0.0])),
            composer: std::mem::take(&mut self.composer),
            autocomplete: std::mem::take(&mut self.autocomplete),
            session_options: std::mem::take(&mut self.session_options),
            composer_mentions: std::mem::take(&mut self.composer_mentions),
            composer_files: std::mem::take(&mut self.composer_files),
            composer_buffers: std::mem::take(&mut self.composer_buffers),
            attachment_loading: std::mem::take(&mut self.attachment_loading),
            attachment_menu_open: std::mem::take(&mut self.attachment_menu_open),
            error: self.error.take(),
            notice: self.notice.take(),
            session_menu_open: std::mem::take(&mut self.session_menu_open),
            fork_dialog_open: std::mem::take(&mut self.fork_dialog_open),
            fork_dialog_session: self.fork_dialog_session.take(),
            fork_dialog_messages: std::mem::take(&mut self.fork_dialog_messages),
            timeline_open: std::mem::take(&mut self.timeline_open),
            rename_open: std::mem::take(&mut self.rename_open),
            rename_target: self.rename_target.take(),
            rename_edit: std::mem::take(&mut self.rename_edit),
            find_open: std::mem::take(&mut self.find_open),
            find_edit: std::mem::take(&mut self.find_edit),
            show_stats: std::mem::take(&mut self.show_stats),
            stats: self.stats.take(),
            stats_error: self.stats_error.take(),
            stats_loading: std::mem::take(&mut self.stats_loading),
            stats_scope: self.stats_scope.take(),
            show_usage_limits: std::mem::take(&mut self.show_usage_limits),
            usage_limits: self.usage_limits.take(),
            usage_limits_error: self.usage_limits_error.take(),
            usage_limits_loading: std::mem::take(&mut self.usage_limits_loading),
            show_mcps: std::mem::take(&mut self.show_mcps),
            mcp_servers: self.mcp_servers.take(),
            mcps_error: self.mcps_error.take(),
            mcps_loading: std::mem::take(&mut self.mcps_loading),
            project_create_open: std::mem::take(&mut self.project_create_open),
            project_create_path: std::mem::take(&mut self.project_create_path),
            project_create_browse_path: std::mem::take(&mut self.project_create_browse_path),
            project_create_entries: std::mem::take(&mut self.project_create_entries),
            project_create_loading_path: self.project_create_loading_path.take(),
            project_create_error: self.project_create_error.take(),
            worktree_create_open: std::mem::take(&mut self.worktree_create_open),
            worktree_create_project: self.worktree_create_project.take(),
            worktree_create_name: std::mem::take(&mut self.worktree_create_name),
            worktree_create_error: self.worktree_create_error.take(),
            worktree_remove_open: std::mem::take(&mut self.worktree_remove_open),
            worktree_remove_project: self.worktree_remove_project.take(),
            worktree_remove_directory: self.worktree_remove_directory.take(),
            worktree_remove_force: std::mem::take(&mut self.worktree_remove_force),
            worktree_remove_error: self.worktree_remove_error.take(),
            brainstorm: std::mem::take(&mut self.brainstorm),
            features: std::mem::take(&mut self.features),
        }
    }

    fn restore_view(&mut self, view: SavedServerView) {
        let SavedServerView {
            services,
            cmd_tx,
            res_rx,
            event_rx,
            next_id,
            event_status,
            event_connected_once,
            event_stream_id,
            event_seen_ids,
            event_seen_order,
            durable_seq,
            pending,
            running,
            projects,
            project_latest_finished,
            session_meta,
            unread_projects,
            expanded_projects,
            archived_open,
            collapsed_session_children,
            collapsed_worktree_sessions,
            project_sessions,
            project_worktrees,
            worktree_statuses,
            open_session,
            session,
            messages,
            messages_cursor,
            message_cache,
            context_usage,
            read_images,
            markdown_image_keys,
            markdown_image_requested,
            image_cache,
            image_overlay,
            media_grid_open,
            open_blocks,
            focused_target,
            inspect_target,
            inspect_edit,
            scroll_live,
            composer,
            autocomplete,
            session_options,
            composer_mentions,
            composer_files,
            composer_buffers,
            attachment_loading,
            attachment_menu_open,
            error,
            notice,
            session_menu_open,
            fork_dialog_open,
            fork_dialog_session,
            fork_dialog_messages,
            timeline_open,
            rename_open,
            rename_target,
            rename_edit,
            find_open,
            find_edit,
            show_stats,
            stats,
            stats_error,
            stats_loading,
            stats_scope,
            show_usage_limits,
            usage_limits,
            usage_limits_error,
            usage_limits_loading,
            show_mcps,
            mcp_servers,
            mcps_error,
            mcps_loading,
            project_create_open,
            project_create_path,
            project_create_browse_path,
            project_create_entries,
            project_create_loading_path,
            project_create_error,
            worktree_create_open,
            worktree_create_project,
            worktree_create_name,
            worktree_create_error,
            worktree_remove_open,
            worktree_remove_project,
            worktree_remove_directory,
            worktree_remove_force,
            worktree_remove_error,
            brainstorm,
            features,
        } = view;
        self.services = services;
        self.cmd_tx = cmd_tx;
        self.res_rx = res_rx;
        self.event_rx = event_rx;
        self.next_id = next_id;
        self.event_status = event_status;
        self.event_connected_once = event_connected_once;
        self.event_stream_id = event_stream_id;
        self.event_seen_ids = event_seen_ids;
        self.event_seen_order = event_seen_order;
        self.durable_seq = durable_seq;
        self.pending = pending;
        self.running = running;
        self.projects = projects;
        self.project_latest_finished = project_latest_finished;
        self.session_meta = session_meta;
        self.unread_projects = unread_projects;
        self.expanded_projects = expanded_projects;
        self.archived_open = archived_open;
        self.collapsed_session_children = collapsed_session_children;
        self.collapsed_worktree_sessions = collapsed_worktree_sessions;
        self.project_sessions = project_sessions;
        self.project_worktrees = project_worktrees;
        self.worktree_statuses = worktree_statuses;
        self.open_session = open_session;
        self.session = session;
        self.messages = messages;
        self.messages_cursor = messages_cursor;
        self.message_cache = message_cache;
        self.context_usage = context_usage;
        self.read_images = read_images;
        self.markdown_image_keys = markdown_image_keys;
        self.markdown_image_requested = markdown_image_requested;
        self.image_cache = image_cache;
        self.image_overlay = image_overlay;
        self.media_grid_open = media_grid_open;
        self.open_blocks = open_blocks;
        self.focused_target = focused_target;
        self.inspect_target = inspect_target;
        self.inspect_edit = inspect_edit;
        self.scroll_live = scroll_live;
        self.composer = composer;
        self.autocomplete = autocomplete;
        self.session_options = session_options;
        self.composer_mentions = composer_mentions;
        self.composer_files = composer_files;
        self.composer_buffers = composer_buffers;
        self.attachment_loading = attachment_loading;
        self.attachment_menu_open = attachment_menu_open;
        self.error = error;
        self.notice = notice;
        self.session_menu_open = session_menu_open;
        self.fork_dialog_open = fork_dialog_open;
        self.fork_dialog_session = fork_dialog_session;
        self.fork_dialog_messages = fork_dialog_messages;
        self.timeline_open = timeline_open;
        self.rename_open = rename_open;
        self.rename_target = rename_target;
        self.rename_edit = rename_edit;
        self.find_open = find_open;
        self.find_edit = find_edit;
        self.show_stats = show_stats;
        self.stats = stats;
        self.stats_error = stats_error;
        self.stats_loading = stats_loading;
        self.stats_scope = stats_scope;
        self.show_usage_limits = show_usage_limits;
        self.usage_limits = usage_limits;
        self.usage_limits_error = usage_limits_error;
        self.usage_limits_loading = usage_limits_loading;
        self.show_mcps = show_mcps;
        self.mcp_servers = mcp_servers;
        self.mcps_error = mcps_error;
        self.mcps_loading = mcps_loading;
        self.project_create_open = project_create_open;
        self.project_create_path = project_create_path;
        self.project_create_browse_path = project_create_browse_path;
        self.project_create_entries = project_create_entries;
        self.project_create_loading_path = project_create_loading_path;
        self.project_create_error = project_create_error;
        self.worktree_create_open = worktree_create_open;
        self.worktree_create_project = worktree_create_project;
        self.worktree_create_name = worktree_create_name;
        self.worktree_create_error = worktree_create_error;
        self.worktree_remove_open = worktree_remove_open;
        self.worktree_remove_project = worktree_remove_project;
        self.worktree_remove_directory = worktree_remove_directory;
        self.worktree_remove_force = worktree_remove_force;
        self.worktree_remove_error = worktree_remove_error;
        self.brainstorm = brainstorm;
        self.features = features;
    }

    fn swap_active_view_to(&mut self, index: usize) {
        if index == self.active_server || index >= self.server_entries.len() {
            return;
        }
        let current = self.capture_view();
        let previous = self.active_server;
        self.server_entries[previous].saved = Some(current);
        let target = self.server_entries[index]
            .saved
            .take()
            .expect("inactive server entry must hold a saved view");
        self.restore_view(target);
        self.active_server = index;
    }

    fn active_profile(&self) -> &ServerProfile {
        &self.server_entries[self.active_server].profile
            }

    fn profiles(&self) -> Vec<ServerProfile> {
        self.server_entries
            .iter()
            .map(|entry| entry.profile.clone())
            .collect()
    }

    fn next_server_id(&self) -> String {
        let mut next = self.server_entries.len() + 1;
        loop {
            let id = format!("server-{next}");
            if !self
                .server_entries
                .iter()
                .any(|entry| entry.profile.id == id)
            {
                return id;
            }
            next += 1;
        }
    }

    fn save_server_store(&mut self) {
        let profiles = self.profiles();
        let active = self.active_profile().id.clone();
        match servers::save_store(&profiles, Some(&active)) {
            Ok(()) => self.server_save_error = None,
            Err(error) => self.server_save_error = Some(error),
        }
    }

    fn switch_server(&mut self, index: usize) -> bool {
        if index >= self.server_entries.len() {
            return false;
        }
        if index != self.active_server {
            self.swap_active_view_to(index);
            self.popup_menu = None;
            self.mobile_prev_open_session = self.open_session.clone();
            self.mobile_prev_show_settings = self.show_settings;
        }
        self.save_server_store();
        true
    }

    fn start_active_workers(&mut self) {
        let Some(waker) = self.runtime_waker.clone() else {
            return;
        };
        start_server_workers(self, waker);
                            }

    fn from_profiles(
        profiles: Vec<ServerProfile>,
        active: usize,
        active_client: Option<EchochamberClient>,
    ) -> Self {
        assert!(
            !profiles.is_empty(),
            "at least one server profile is required"
                            );
        let active = active.min(profiles.len() - 1);
        let client = active_client
            .unwrap_or_else(|| EchochamberClient::new(profiles[active].build_client()));
        let mut state = State::new(client);
        let entries = profiles
            .into_iter()
            .enumerate()
            .map(|(index, profile)| ServerEntry {
                saved: (index != active)
                    .then(|| SavedServerView::new(EchochamberClient::new(profile.build_client()))),
                profile,
            })
            .collect();
        state.server_entries = entries;
        state.active_server = active;
        state.mobile_prev_open_session = state.open_session.clone();
        state.mobile_prev_show_settings = state.show_settings;
        state
                        }

    fn open_add_server_form(&mut self) {
        self.server_form_editing = None;
        self.mobile_host = TextEdit::new("");
        self.mobile_port = TextEdit::new("4096");
        self.mobile_password = TextEdit::default();
        self.mobile_connect_error = None;
        self.server_save_error = None;
        self.server_form_open = true;
        self.mobile_server_form = true;
                    }

    fn open_edit_server_form(&mut self, id: &str) {
        let Some(profile) = self
            .server_entries
            .iter()
            .find(|entry| entry.profile.id == id)
            .map(|entry| entry.profile.clone())
        else {
            return;
                    };
        let origin = profile.primary_origin();
        self.server_form_editing = Some(id.to_owned());
        self.mobile_host = TextEdit::new(origin.host.clone());
        self.mobile_port = TextEdit::new(origin.port.to_string());
        self.mobile_password = TextEdit::new(profile.password.clone());
        self.mobile_connect_error = None;
        self.server_save_error = None;
        self.server_form_open = true;
        self.mobile_server_form = true;
    }

    fn connect_server_form(&mut self) -> bool {
        let host = self.mobile_host.text.trim().to_owned();
        if host.is_empty() {
            self.mobile_connect_error = Some("Server host is required".to_owned());
            return false;
                        }
        if host.contains("://") || host.contains('/') {
            self.mobile_connect_error =
                Some("Enter a host name or IP address, not a URL".to_owned());
            return false;
        }
        let Ok(port) = self.mobile_port.text.trim().parse::<u16>() else {
            self.mobile_connect_error = Some("Enter a port between 1 and 65535".to_owned());
            return false;
        };
        if port == 0 {
            self.mobile_connect_error = Some("Enter a port between 1 and 65535".to_owned());
            return false;
        }
        let Ok(origin) = ServerOrigin::new(host.clone(), port) else {
            self.mobile_connect_error = Some("Enter a valid host name or IP address".to_owned());
            return false;
        };
        let password = self.mobile_password.text.clone();
        let editing = self.server_form_editing.clone();
        let existing = editing
            .as_deref()
            .and_then(|id| {
                self.server_entries
                    .iter()
                    .position(|entry| entry.profile.id == id)
            })
            .or_else(|| {
                self.server_entries
                    .iter()
                    .position(|entry| entry.profile.matches_endpoint(&origin))
            })
            .or_else(|| {
                (self.server_draft
                    && self.server_entries.len() == 1
                    && self.server_entries[0].profile.id == "default"
                    && self.server_entries[0].profile.name.is_empty())
                .then_some(0)
            });
        let (id, name) = match existing {
            Some(index) => {
                let profile = &self.server_entries[index].profile;
                (profile.id.clone(), profile.name.clone())
            }
            None => (self.next_server_id(), String::new()),
        };
        let profile = match ServerProfile::new(id, name, [origin], password) {
            Ok(profile) => profile,
            Err(error) => {
                self.mobile_connect_error = Some(error);
                return false;
            }
        };
        let changed = existing.is_none_or(|index| {
            let old = &self.server_entries[index].profile;
            old.origins != profile.origins || old.password != profile.password
        });
        let mut view_reset = false;
        let target = match existing {
            Some(index) => {
                self.server_entries[index].profile = profile.clone();
                if changed {
                    let fresh =
                        SavedServerView::new(EchochamberClient::new(profile.build_client()));
                    if index == self.active_server {
                        self.restore_view(fresh);
                        view_reset = true;
                    } else {
                        self.server_entries[index].saved = Some(fresh);
                    }
                }
                index
            }
            None => {
                let saved = SavedServerView::new(EchochamberClient::new(profile.build_client()));
                let index = self.server_entries.len();
                self.server_entries.push(ServerEntry {
                    profile,
                    saved: Some(saved),
                });
                index
            }
        };
        if target != self.active_server {
            self.switch_server(target);
            view_reset = true;
        }
        if self.runtime_waker.is_some() {
            if !self.workers_started {
                self.workers_started = true;
                self.mobile_started = true;
            }
            self.start_active_workers();
        }
        self.save_server_store();
        self.mobile_connect_error = None;
        self.server_save_error = None;
        self.server_draft = false;
        self.mobile_server_form = false;
        self.mobile_settings_open = false;
        self.server_form_open = false;
        self.server_form_editing = None;
        self.mobile_server_settings = false;
        self.show_servers = false;
        self.mobile_drawer_open = false;
        if view_reset {
            share::apply_share_snapshot(self);
        }
        self.mobile_prev_open_session = self.open_session.clone();
        true
    }

    fn remove_server_profile(&mut self, id: &str) -> bool {
        if self.server_entries.len() <= 1 {
            self.server_save_error = Some("At least one server connection is required".to_owned());
            return false;
        }
        let Some(index) = self
            .server_entries
            .iter()
            .position(|entry| entry.profile.id == id)
        else {
            return false;
        };
        if index == self.active_server {
            let next = if index + 1 < self.server_entries.len() {
                index + 1
            } else {
                index - 1
            };
            self.switch_server(next);
        }
        self.server_entries.remove(index);
        if index < self.active_server {
            self.active_server -= 1;
        }
        if self.server_form_editing.as_deref() == Some(id) {
            self.server_form_editing = None;
            self.mobile_server_form = false;
            self.server_form_open = false;
        }
        servers::delete_profile_credentials(id);
        self.server_save_error = None;
        self.save_server_store();
        self.mobile_prev_open_session = self.open_session.clone();
        true
    }

    fn sync_system_dark(&self, dark: bool) {
        if self.system_dark.load(AtomicOrdering::Relaxed) != dark {
            self.system_dark.store(dark, AtomicOrdering::Relaxed);
        }
    }

    fn resolved_dark(&self) -> bool {
        self.settings
            .theme_mode
            .resolve(self.system_dark.load(AtomicOrdering::Relaxed))
    }

    fn look(&self) -> Look {
        Look {
            theme: self.app_themes.select(self.resolved_dark()),
            styles: self.styles,
        }
    }

    fn set_server_credentials(&mut self, credentials: ServerCredentials) {
        let uri = credentials.pairing_uri();
        match pair::pair_qr_pixels(&uri) {
            Ok(pixels) => {
                self.pair_qr = Some(pixels);
                self.pair_qr_error = None;
            }
            Err(error) => {
                self.pair_qr = None;
                self.pair_qr_error = Some(error);
            }
        }
        self.server_credentials = Some(credentials);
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
                        let thumb = cache.load_scaled(bytes.clone(), IMAGE_THUMB_W, IMAGE_SCALE);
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
        let directory = self
            .session
            .as_ref()
            .map(|session| session.location.directory.clone());
        let mut markdown_keys = HashMap::new();
        let mut markdown_requests = Vec::new();
        if let Some(directory) = directory.as_deref() {
            let session_id = self.open_session.clone().unwrap_or_default();
            for src in collect_markdown_image_sources(&self.messages) {
                let key = markdown_image_key(directory, &src);
                present.insert(key.clone());
                markdown_keys.insert(src.clone(), key.clone());
                if self.read_images.contains_key(&key)
                    || self.markdown_image_requested.contains(&key)
                {
                    continue;
                }
                self.markdown_image_requested.insert(key.clone());
                match parse_reference(&src) {
                    ParsedReference::DataUri(_) => {
                        let Some(bytes) = decode_data_uri(&src) else {
                            continue;
                        };
                        let bytes: Arc<[u8]> = bytes.into();
                        let full = cache.load_with_limits(bytes.clone(), markdown_image_limits());
                        let thumb = cache.load_scaled(bytes.clone(), IMAGE_THUMB_W, IMAGE_SCALE);
                        self.read_images.insert(
                            key,
                            ReadImage {
                                name: markdown_image_name(&src),
                                thumb,
                                full: Some(full),
                                bytes,
                            },
                        );
                    }
                    ParsedReference::LocalPath(_) => {
                        if resolve_server_file(&src, directory).is_some() {
                            markdown_requests.push(Request::ReadMarkdownImage {
                                session_id: session_id.clone(),
                                directory: directory.to_owned(),
                                src,
                            });
                        }
                    }
                    ParsedReference::ExternalUrl(_) | ParsedReference::Unsupported => {}
                }
            }
        }
        self.markdown_image_keys = markdown_keys;
        self.markdown_image_requested
            .retain(|key| present.contains(key));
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
        for request in markdown_requests {
            self.request(request);
        }
    }

    fn insert_markdown_image(&mut self, key: String, src: &str, bytes: Vec<u8>) -> bool {
        if self.read_images.contains_key(&key) {
            return false;
        }
        let Some(cache) = self.image_cache.as_ref() else {
            return false;
        };
        let bytes: Arc<[u8]> = bytes.into();
        let full = cache.load_with_limits(bytes.clone(), markdown_image_limits());
        let thumb = cache.load_scaled(bytes.clone(), IMAGE_THUMB_W, IMAGE_SCALE);
        self.read_images.insert(
            key,
            ReadImage {
                name: markdown_image_name(src),
                thumb,
                full: Some(full),
                bytes,
            },
        );
        true
    }

    fn markdown_image_lookup(&self) -> MarkdownImageLookup {
        let mut images = HashMap::new();
        let mut overlay_keys = HashMap::new();
        for (src, key) in &self.markdown_image_keys {
            if let Some(asset) = self.read_images.get(key)
                && let Some(image) = asset.full.as_ref()
            {
                images.insert(src.clone(), image.clone());
                overlay_keys.insert(src.clone(), key.clone());
            }
        }
        MarkdownImageLookup {
            images: Rc::new(images),
            overlay_keys: Rc::new(overlay_keys),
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
                        rune_kit::ComboboxOption::new(name, name)
                            .detail("Not installed · fallback"),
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

    fn request_project_worktrees(&mut self, project_id: &str) {
        if !self.projects.iter().any(|project| project.id == project_id) {
            return;
        }
        self.request(Request::ProjectWorktrees {
            project_id: project_id.to_owned(),
        });
    }

    fn request_project_worktree_statuses(&mut self, project_id: &str) {
        let Some(canonical) = self
            .projects
            .iter()
            .find(|project| project.id == project_id)
            .map(|project| project.canonical.clone())
        else {
            return;
        };
        let Some(worktrees) = self.project_worktrees.get(project_id) else {
            return;
        };
        let directories: Vec<String> = worktrees
            .iter()
            .map(|item| item.worktree.directory.clone())
            .collect();
        if directories.is_empty() {
            return;
        }
        self.request(Request::ProjectWorktreeStatuses {
            canonical,
            directories,
        });
    }

    fn refresh_worktree_statuses(&mut self) {
        for project_id in self.expanded_projects.iter().cloned().collect::<Vec<_>>() {
            self.request_project_worktree_statuses(&project_id);
        }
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
        s.attachment_menu_open = false;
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
                .filter(|model| model.id == current.id && model.provider_id == current.provider_id)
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
    let Some(id) = s
        .session
        .as_ref()
        .and_then(|session| session.agent.as_deref())
    else {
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
        if !model.enabled || model.kind.as_deref().is_some_and(|kind| kind != "chat") {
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

fn toggle_attachment_menu(s: &mut State) {
    if s.attachment_menu_open {
        s.attachment_menu_open = false;
        return;
    }
    s.autocomplete.close_popup();
    s.session_options.close_popup();
    s.attachment_menu_open = true;
}

fn composer_target_is_active(s: &State, session: Option<&str>) -> bool {
    session.is_none_or(|id| s.open_session.as_deref() == Some(id))
}

fn begin_attachment_loading(s: &mut State, session: Option<&str>) {
    if composer_target_is_active(s, session) {
        s.attachment_loading += 1;
    } else if let Some(id) = session {
        s.composer_buffers.entry(id.to_owned()).or_default().loading += 1;
    }
}

fn finish_attachment_loading(s: &mut State, session: Option<&str>) -> bool {
    if composer_target_is_active(s, session) {
        let before = s.attachment_loading;
        s.attachment_loading = s.attachment_loading.saturating_sub(1);
        return before != s.attachment_loading;
    }
    let Some(id) = session else {
        return false;
    };
    let mut remove = false;
    let changed = if let Some(buffer) = s.composer_buffers.get_mut(id) {
        let before = buffer.loading;
        buffer.loading = buffer.loading.saturating_sub(1);
        remove = buffer.is_empty();
        before != buffer.loading
    } else {
        false
    };
    if remove {
        s.composer_buffers.remove(id);
    }
    changed
}

fn add_attachment_for_session(
    s: &mut State,
    session: Option<&str>,
    attachment: ComposerAttachment,
) -> bool {
    if composer_target_is_active(s, session) {
        if s.composer_files
            .iter()
            .any(|item| item.file.uri == attachment.file.uri)
        {
            return false;
        }
        s.composer_files.push(attachment);
        return true;
    }
    let Some(id) = session else {
        return false;
    };
    let files = &mut s.composer_buffers.entry(id.to_owned()).or_default().files;
    if files
        .iter()
        .any(|item| item.file.uri == attachment.file.uri)
    {
        return false;
    }
    files.push(attachment);
    true
}

fn open_attachment_picker(s: &mut State, tx: &mut Tx, images_only: bool) {
    s.attachment_menu_open = false;
    let session = s.open_session.clone();
    let mut options = FileDialogOptions {
        title: if images_only {
            "Attach images".to_owned()
        } else {
            "Attach files".to_owned()
        },
        confirm_label: Some("Attach".to_owned()),
        ..Default::default()
    };
    if images_only {
        options = options.filter(
            "Images",
            &[
                "png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "heic", "heif",
            ],
        );
    }
    tx.pick_files(options, move |s: &mut State, result, _tx| match result {
        Ok(Some(handles)) => {
            for handle in handles {
                begin_attachment_loading(s, session.as_deref());
                s.enqueue(Request::ReadAttachment {
                    handle: AttachmentHandle(handle),
                    session: session.clone(),
                });
            }
        }
        Ok(None) => {}
        Err(error) => s.notice = Some(format!("Could not open file picker: {error}")),
    });
}

fn toggle_composer_option_popup(s: &mut State, picker: ComposerOptionPicker) {
    if s.session_options.popup == Some(picker) {
        s.session_options.close_popup();
        return;
    }
    s.autocomplete.close_popup();
    s.attachment_menu_open = false;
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
    if s.session
        .as_ref()
        .and_then(|session| session.agent.as_deref())
        == Some(agent.as_str())
    {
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
            let mut scored: Vec<(i32, String, String, AutocompleteCandidateKind)> = Vec::new();
            for command in BUILTIN_COMMANDS {
                let score = if query.is_empty() {
                    Some(0)
                } else {
                    let name_score = fuzzy_score(query, command.name).map(|score| score * 4);
                    let detail_score = fuzzy_score(query, command.description);
                    name_score.into_iter().chain(detail_score).max()
                };
                if let Some(score) = score {
                    scored.push((
                        score,
                        command.name.to_owned(),
                        command.description.to_owned(),
                        AutocompleteCandidateKind::BuiltinCommand,
                    ));
                }
            }
            if catalog_ready {
                for command in &s.autocomplete.commands {
                    if builtin_command(&command.name).is_some() {
                        continue;
                    }
                    let score = if query.is_empty() {
                        Some(0)
                    } else {
                        let name_score = fuzzy_score(query, &command.name).map(|score| score * 4);
                        let detail_score = command
                            .description
                            .as_deref()
                            .and_then(|description| fuzzy_score(query, description));
                        name_score.into_iter().chain(detail_score).max()
                    };
                    let Some(score) = score else {
                        continue;
                    };
                    scored.push((
                        score,
                        command.name.clone(),
                        command.description.clone().unwrap_or_default(),
                        AutocompleteCandidateKind::Command,
                    ));
                }
            }
            if query.is_empty() {
                scored.sort_by(|a, b| {
                    let a_builtin = matches!(a.3, AutocompleteCandidateKind::BuiltinCommand);
                    let b_builtin = matches!(b.3, AutocompleteCandidateKind::BuiltinCommand);
                    b_builtin
                        .cmp(&a_builtin)
                        .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
                        .then_with(|| a.1.cmp(&b.1))
                });
            } else {
                scored.sort_by(|a, b| {
                    b.0.cmp(&a.0)
                        .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
                        .then_with(|| a.1.cmp(&b.1))
                });
            }
            scored.truncate(13);
            scored
                .into_iter()
                .map(|(_, name, detail, kind)| AutocompleteCandidate {
                    kind,
                    display: format!("/{name}"),
                    detail,
                    token: format!("/{name}"),
                    name,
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
                let by_score = |a: &(i32, AutocompleteCandidate),
                                b: &(i32, AutocompleteCandidate)| {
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
        AutocompleteCandidateKind::Command | AutocompleteCandidateKind::BuiltinCommand => None,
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

#[derive(Clone)]
struct ComposerAttachment {
    file: PromptFileAttachment,
    is_image: bool,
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
            Some((name.to_owned(), rest[index..].trim_start().to_owned()))
        }
        None => Some((rest.to_owned(), String::new())),
    }
}

fn collect_directory_sessions(
    client: &EchochamberClient,
    directory: &str,
) -> Result<Vec<ProjectSession>, String> {
    let sessions = client
        .list_directory_sessions(directory)
        .map_err(|error| error.to_string())?;
    let mut items = Vec::with_capacity(sessions.len());
    for session in sessions {
        let latest_user = client.latest_user_message_time(&session.id).ok().flatten();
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
    Ok(items)
}

fn canonical_base_branch(client: &EchochamberClient, canonical: &str) -> Option<String> {
    client
        .vcs_info(canonical)
        .ok()
        .and_then(|info| info.branch.current.or(info.branch.default_branch))
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

/// The server creates worktrees with a detached HEAD. Attach the requested branch in the
/// new worktree, reusing an existing branch of the same name when it isn't checked out elsewhere.
fn ensure_worktree_branch(
    client: &EchochamberClient,
    directory: &str,
    branch: &str,
) -> Result<(), String> {
    let quoted = shell_quote(branch);
    let command = format!(
        "git checkout -q -b {quoted} 2>/dev/null || git checkout -q {quoted}"
    );
    let result = client
        .run_shell(directory, directory, &command, 30_000)
        .map_err(|error| {
            format!(
                "Worktree created at {directory} but checking out branch {branch} failed: {error}"
            )
        })?;
    if result.status == "exited" && result.exit == Some(0) {
        return Ok(());
    }
    let output = result.output.trim();
    let reason = if output.is_empty() {
        format!("git exited with status {}", result.status)
    } else {
        output.to_owned()
    };
    Err(format!(
        "Worktree created at {directory} but branch {branch} could not be checked out: {reason}"
    ))
}

fn load_worktree_status(
    client: &EchochamberClient,
    canonical: &str,
    directory: &str,
    base: Option<&str>,
) -> WorktreeStatus {
    let Ok(info) = client.vcs_info(directory) else {
        return WorktreeStatus::unknown();
    };
    let branch = info.branch.current.clone();
    let Some(base) = base else {
        return WorktreeStatus {
            branch,
            ..WorktreeStatus::unknown()
        };
    };
    let Ok(status) = client.vcs_status(directory) else {
        return WorktreeStatus {
            branch,
            base: Some(base.to_owned()),
            ..WorktreeStatus::unknown()
        };
    };
    let Ok(diff) = client.vcs_committed_diff(directory, base) else {
        return WorktreeStatus {
            branch,
            base: Some(base.to_owned()),
            ..WorktreeStatus::unknown()
        };
    };
    let state = if !status.is_empty() {
        WorktreeState::Dirty
    } else if diff.is_empty() {
        WorktreeState::Merged
    } else {
        match branch.as_deref() {
            Some(branch) => {
                let command = format!(
                    "git merge-tree --write-tree --no-messages {} {} >/dev/null 2>&1",
                    shell_quote(base),
                    shell_quote(branch)
                );
                match client.run_shell(canonical, canonical, &command, 30_000) {
                    Ok(result) if result.status == "exited" && result.exit == Some(0) => {
                        WorktreeState::Active
                    }
                    Ok(result) if result.status == "exited" && result.exit == Some(1) => {
                        WorktreeState::Conflicts
                    }
                    _ => WorktreeState::Unknown,
                }
            }
            None => WorktreeState::Active,
        }
    };
    WorktreeStatus {
        state,
        branch,
        base: Some(base.to_owned()),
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
                    latest_by_id
                        .entry(session.project_id.as_str())
                        .or_insert(idle),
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
            let mut session_meta = HashMap::with_capacity(sessions.len());
            for session in &sessions {
                let project_id = projects
                    .iter()
                    .find(|project| project.id == session.project_id)
                    .or_else(|| {
                        projects.iter().find(|project| {
                            project.canonical == session.location.directory
                                || project
                                    .sandboxes
                                    .iter()
                                    .any(|directory| directory == &session.location.directory)
                        })
                    })
                    .map(|project| project.id.clone())
                    .unwrap_or_else(|| session.project_id.clone());
                session_meta.insert(
                    session.id.clone(),
                    SessionMeta {
                        is_subagent: session.parent_id.is_some(),
                        project_id,
                        title: session.title.clone(),
                        idle: session.time.idle,
                        viewed: session.time.viewed,
                        archived: session.time.archived.is_some(),
                    },
                );
            }
            Ok(Payload::Projects {
                projects,
                latest_finished,
                session_meta,
            })
        }
        Request::ProjectSessions {
            project_id,
            directory,
        } => {
            let sessions = collect_directory_sessions(client, directory)?;
            Ok(Payload::ProjectSessions {
                project_id: project_id.clone(),
                sessions,
            })
        }
        Request::ProjectWorktrees { project_id } => {
            let worktrees = client
                .list_worktrees(project_id)
                .map_err(|error| error.to_string())?;
            let mut items = Vec::with_capacity(worktrees.len());
            for worktree in worktrees {
                let sessions = collect_directory_sessions(client, &worktree.directory)?;
                items.push(ProjectWorktree { worktree, sessions });
            }
            Ok(Payload::ProjectWorktrees {
                project_id: project_id.clone(),
                worktrees: items,
            })
        }
        Request::ProjectWorktreeStatuses {
            canonical,
            directories,
        } => {
            let base = canonical_base_branch(client, canonical);
            let statuses = directories
                .iter()
                .map(|directory| {
                    (
                        directory.clone(),
                        load_worktree_status(client, canonical, directory, base.as_deref()),
                    )
                })
                .collect();
            Ok(Payload::WorktreeStatuses { statuses })
        }
        Request::MergeWorktree {
            project_id,
            canonical,
            directory,
        } => {
            let Some(base) = canonical_base_branch(client, canonical) else {
                return Err("Could not determine the canonical branch".to_owned());
            };
            let status = load_worktree_status(client, canonical, directory, Some(&base));
            if status.state != WorktreeState::Active {
                return Err(match status.state {
                    WorktreeState::Dirty => "Worktree has uncommitted changes".to_owned(),
                    WorktreeState::Merged => "Worktree is already merged".to_owned(),
                    WorktreeState::Conflicts => {
                        format!("Worktree conflicts with {base}")
                    }
                    WorktreeState::Unknown => {
                        "Could not determine worktree status".to_owned()
                    }
                    WorktreeState::Active => unreachable!(),
                });
            }
            let Some(branch) = status.branch.as_deref() else {
                return Err("Worktree has no checked-out branch".to_owned());
            };
            let command = format!("git merge --no-edit {}", shell_quote(branch));
            let result = client.run_shell(canonical, canonical, &command, 120_000)?;
            if result.status != "exited" || result.exit != Some(0) {
                let detail = result.output.trim();
                return Err(if detail.is_empty() {
                    format!("Could not merge {branch} into {base}")
                } else {
                    format!("Could not merge {branch} into {base}: {detail}")
                });
            }
            client.remove_worktree(project_id, directory, false).map_err(|error| {
                format!("Merged {branch} into {base}, but could not remove worktree: {error}")
            })?;
            Ok(Payload::WorktreeMerged {
                project_id: project_id.clone(),
                directory: directory.clone(),
                base,
            })
        }
        Request::Session(session_id) => client
            .get_session(session_id)
            .map(|session| Payload::Session(Box::new(session)))
            .map_err(|error| error.to_string()),
        Request::BrainstormSessions => client
            .list_sessions()
            .map(Payload::BrainstormSessions)
            .map_err(|error| error.to_string()),
        Request::Messages(session_id) => client
            .get_messages_page(session_id, None)
            .map(|page| {
                let mut messages = page.data;
                messages.reverse();
                Payload::Messages {
                    session_id: session_id.clone(),
                    messages,
                    next_cursor: page.cursor.next.filter(|cursor| !cursor.is_empty()),
                }
            })
            .map_err(|error| error.to_string()),
        Request::OlderMessages {
            session,
            cursor,
            ..
        } => client
            .get_messages_page(session, Some(cursor))
            .map(|page| {
                let mut messages = page.data;
                messages.reverse();
                Payload::Messages {
                    session_id: session.clone(),
                    messages,
                    next_cursor: page.cursor.next.filter(|cursor| !cursor.is_empty()),
                }
            })
            .map_err(|error| error.to_string()),
        Request::Message { session, message } => client
            .get_message(session, message)
            .map(|message| Payload::Message {
                session_id: session.clone(),
                message: Box::new(message),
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
        Request::CreateSession { directory } => client
            .create_session(directory.as_deref())
            .map(|session| Payload::SessionCreated(Box::new(session)))
            .map_err(|error| error.to_string()),
        Request::CreateProject { directory } => client
            .create_session(Some(directory))
            .map(|session| Payload::ProjectCreated(Box::new(session)))
            .map_err(|error| error.to_string()),
        Request::ListDirectory { path } => {
            let listing = client
                .list_directory(path)
                .map_err(|error| error.to_string())?;
            let directory = listing
                .location
                .map(|location| location.directory)
                .unwrap_or_else(|| path.clone());
            Ok(Payload::DirectoryListed {
                path: path.clone(),
                directory,
                entries: listing.data,
            })
        }
        Request::CreateWorktree { project_id, name } => {
            let worktree = client
                .create_worktree(&CreateWorktreeInput {
                    project_id: project_id.clone(),
                    name: Some(name.clone()),
                    ..Default::default()
                })
                .map_err(|error| error.to_string())?;
            ensure_worktree_branch(&client, &worktree.directory, name)?;
            let session = client
                .create_session(Some(&worktree.directory))
                .map_err(|error| {
                    format!(
                        "Worktree created at {} but session creation failed: {error}",
                        worktree.directory
                    )
                })?;
            Ok(Payload::WorktreeCreated {
                project_id: project_id.clone(),
                worktree,
                session: Box::new(session),
            })
        }
        Request::RemoveWorktree {
            project_id,
            directory,
            force,
        } => match client.remove_worktree(project_id, directory, *force) {
            Ok(()) => Ok(Payload::WorktreeRemoved {
                project_id: project_id.clone(),
                directory: directory.clone(),
            }),
            Err(opencode_sdk::Error::Worktree(error))
                if error.data.force_required.unwrap_or(false) && !*force =>
            {
                Ok(Payload::WorktreeRemoveNeedsForce {
                    project_id: project_id.clone(),
                    directory: directory.clone(),
                    message: error.data.message,
                })
            }
            Err(error) => Err(error.to_string()),
        },
        Request::ForkSession { session, before } => client
            .fork_session(session, before.as_deref())
            .map(|forked| Payload::SessionForked(Box::new(forked)))
            .map_err(|error| error.to_string()),
        Request::DeleteSession { session } => client
            .delete_session(session)
            .map(|()| Payload::SessionDeleted {
                session_id: session.clone(),
            })
            .map_err(|error| error.to_string()),
        Request::SetSessionArchived { session, archived } => client
            .set_session_archived(session, *archived)
            .map(|()| Payload::SessionArchiveUpdated {
                session_id: session.clone(),
                archived: *archived,
            })
            .map_err(|error| error.to_string()),
        Request::RenameSession { session, title } => client
            .rename_session(session, title)
            .map(|session| Payload::SessionRenamed(Box::new(session)))
            .map_err(|error| error.to_string()),
        Request::MoveSessionToWorktree {
            session,
            project_id,
            name,
        } => {
            let worktree = client
                .create_worktree(&CreateWorktreeInput {
                    project_id: project_id.clone(),
                    name: Some(name.clone()),
                    ..Default::default()
                })
                .map_err(|error| error.to_string())?;
            ensure_worktree_branch(&client, &worktree.directory, name)?;
            client
                .move_session(session, &worktree.directory)
                .map_err(|error| {
                format!(
                    "Worktree created at {} but moving session failed: {error}",
                    worktree.directory
                )
            })?;
            let moved = client.get_session(session).ok().map(Box::new);
            Ok(Payload::SessionMovedToWorktree {
                worktree,
                session: moved,
            })
        }
        Request::InterruptSession { session, take_back } => {
            let interrupted = client
                .interrupt_session_with_resume(session, true)
                .map_err(|error| error.to_string())?;
            if !*take_back || !interrupted {
                return Ok(Payload::SessionInterrupted {
                    session_id: session.clone(),
                    interrupted,
                    restored: None,
                });
            }
            client
                .wait_session(session)
                .map_err(|error| error.to_string())?;
            let messages = client.get_messages(session).map_err(|error| error.to_string())?;
            let Some(message) = interrupt_unanswered_prompt(&messages) else {
                return Ok(Payload::SessionInterrupted {
                    session_id: session.clone(),
                    interrupted,
                    restored: None,
                });
            };
            let message_id = message.id.clone();
            let restored =
                serde_json::to_value(message).map_err(|error| error.to_string())?;
            client
                .stage_revert(session, &message_id, Some(false))
                .map_err(|error| error.to_string())?;
            client
                .commit_revert(session)
                .map_err(|error| error.to_string())?;
            Ok(Payload::SessionInterrupted {
                session_id: session.clone(),
                interrupted,
                restored: Some(restored),
            })
        }
        Request::StageRevert { session, message } => client
            .stage_revert(session, message, Some(false))
            .map(|revert| Payload::RevertStaged {
                session_id: session.clone(),
                revert,
            })
            .map_err(|error| error.to_string()),
        Request::ClearRevert { session } => client
            .clear_revert(session)
            .map(|()| Payload::RevertCleared {
                session_id: session.clone(),
            })
            .map_err(|error| error.to_string()),
        Request::RevertThenPrompt { session, input } => client
            .commit_revert(session)
            .and_then(|()| client.send_prompt(session, input))
            .map(|()| Payload::Prompted)
            .map_err(|error| error.to_string()),
        Request::RevertThenCommand { session, input } => client
            .commit_revert(session)
            .and_then(|()| client.run_command(session, input))
            .map(|()| Payload::Prompted)
            .map_err(|error| error.to_string()),
        Request::CompactSession { session } => client
            .compact_session(session)
            .map(|()| Payload::SessionCompacted {
                session_id: session.clone(),
            })
            .map_err(|error| error.to_string()),
        Request::ExportSession { session, path } => {
            let export = client
                .export_session(session)
                .map_err(|error| error.to_string())?;
            let destination =
                resolve_export_path(session, &export.info.location.directory, path.as_deref())?;
            if let Some(parent) = destination.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent).map_err(|error| {
                    format!(
                        "Could not create export directory {}: {error}",
                        parent.display()
                    )
                })?;
            }
            let body = serde_json::to_string_pretty(&export)
                .map_err(|error| format!("Could not serialize export: {error}"))?;
            fs::write(&destination, body)
                .map_err(|error| format!("Could not write {}: {error}", destination.display()))?;
            Ok(Payload::SessionExported {
                session_id: session.clone(),
                path: destination.display().to_string(),
            })
        }
        Request::SessionStats { project } => client
            .session_stats(project.as_deref())
            .map(|stats| Payload::SessionStats { stats })
            .map_err(|error| error.to_string()),
        Request::UsageLimits { directory } => client
            .usage_limits(directory.as_deref())
            .map(|limits| Payload::UsageLimits { limits })
            .map_err(|error| error.to_string()),
        Request::McpServers { directory } => client
            .list_mcp_servers(directory.as_deref())
            .map(|servers| Payload::McpServers { servers })
            .map_err(|error| error.to_string()),
        Request::SessionInbox { session } => client
            .session_inbox(session)
            .map(|items| Payload::SessionInbox {
                session_id: session.clone(),
                items,
            })
            .map_err(|error| error.to_string()),
        Request::CancelInboxItem { session, item } => client
            .cancel_inbox_item(session, item)
            .map(|()| Payload::InboxUpdated {
                session_id: session.clone(),
            })
            .map_err(|error| error.to_string()),
        Request::UpdateInboxDelivery {
            session,
            item,
            delivery,
        } => client
            .update_inbox_delivery(session, item, *delivery)
            .map(|()| Payload::InboxUpdated {
                session_id: session.clone(),
            })
            .map_err(|error| error.to_string()),
        Request::SessionPermissions { session } => client
            .session_permissions(session)
            .map(|requests| Payload::Permissions {
                session_id: session.clone(),
                requests,
            })
            .map_err(|error| error.to_string()),
        Request::ReplyPermission {
            session,
            request,
            decision,
            message,
        } => client
            .reply_permission(session, request, decision, message.as_deref())
            .map(|()| Payload::PermissionReplied {
                session_id: session.clone(),
                request_id: request.clone(),
            })
            .map_err(|error| error.to_string()),
        Request::SessionForms { session } => client
            .session_forms(session)
            .map(|forms| Payload::Forms {
                session_id: session.clone(),
                forms,
            })
            .map_err(|error| error.to_string()),
        Request::ReplyForm {
            session,
            form,
            answer,
        } => client
            .reply_form(session, form, answer)
            .map(|()| Payload::FormReplied {
                session_id: session.clone(),
                form_id: form.clone(),
            })
            .map_err(|error| error.to_string()),
        Request::CancelForm { session, form } => client
            .cancel_form(session, form)
            .map(|()| Payload::FormReplied {
                session_id: session.clone(),
                form_id: form.clone(),
            })
            .map_err(|error| error.to_string()),
        Request::SessionDiff { session } => client
            .session_diff(session)
            .map(|files| Payload::SessionDiff {
                session_id: session.clone(),
                files,
            })
            .map_err(|error| error.to_string()),
        Request::VcsDiff { directory, mode } => client
            .vcs_diff(directory, *mode)
            .map(|files| Payload::VcsDiff {
                directory: directory.clone(),
                files,
            })
            .map_err(|error| error.to_string()),
        Request::FsList { directory, path } => client
            .list_fs_directory(Some(directory), (!path.is_empty()).then_some(path.as_str()))
            .map(|entries| Payload::FsDirectory {
                directory: directory.clone(),
                path: path.clone(),
                entries,
            })
            .map_err(|error| error.to_string()),
        Request::FsRead { directory, path } => client
            .read_file(path, Some(directory))
            .map(|bytes| Payload::FsFile {
                directory: directory.clone(),
                path: path.clone(),
                bytes,
            })
            .map_err(|error| error.to_string()),
        Request::SearchSessions => client
            .list_all_sessions()
            .map(Payload::SearchSessions)
            .map_err(|error| error.to_string()),
        Request::FindFiles { directory, query } => client
            .find_files(directory.as_deref(), query)
            .map(|entries| Payload::FilesFound {
                query: query.clone(),
                entries,
            })
            .map_err(|error| error.to_string()),
        Request::ReadAttachment { handle, .. } => prepare_attachment(&handle.0),
        Request::ReadMarkdownImage {
            session_id,
            directory,
            src,
        } => {
            let file = resolve_server_file(src, directory)
                .ok_or_else(|| format!("Unsupported markdown image source: {src}"))?;
            client
                .read_file(&file.fetch_path, file.location.as_deref())
                .map(|bytes| Payload::MarkdownImage {
                    session_id: session_id.clone(),
                    directory: directory.clone(),
                    src: src.clone(),
                    bytes,
                })
                .map_err(|error| error.to_string())
        }
        Request::OpenReference { target } => {
            let (name, mime, bytes) = match target {
                OpenTarget::DataUri(uri) => {
                    let (mime, bytes) = decode_data_uri_parts(uri)
                        .ok_or_else(|| "Unsupported data URI".to_owned())?;
                    let name = data_uri_file_name(uri);
                    (name, mime, bytes)
                }
                OpenTarget::ServerFile(file) => {
                    let bytes = client
                        .read_file(&file.fetch_path, file.location.as_deref())
                        .map_err(|error| error.to_string())?;
                    (file.name.clone(), file.mime.clone(), bytes)
                }
            };
            let path = write_open_file(&name, &bytes)?;
            Ok(Payload::FileReady { path, mime })
        }
    }
}

fn attachment_mime(handle: &FileHandle) -> String {
    if let Some(mime) = handle.mime().filter(|mime| !mime.is_empty()) {
        return mime.to_owned();
    }
    let extension = handle.extension().unwrap_or_default().to_ascii_lowercase();
    mime_for_extension(&extension).to_owned()
}

fn attachment_is_image(handle: &FileHandle) -> bool {
    if handle.mime().is_some_and(|mime| mime.starts_with("image/")) {
        return true;
    }
    matches!(
        handle.extension().map(str::to_ascii_lowercase).as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "heic" | "heif")
    )
}

fn prepare_attachment(handle: &FileHandle) -> Result<Payload, String> {
    let name = handle.name().to_owned();
    let is_image = attachment_is_image(handle);
    if handle
        .size()
        .is_some_and(|size| size > MAX_ATTACHMENT_BYTES)
    {
        return Err(format!(
            "Could not attach {name}: file exceeds the 20 MB limit"
        ));
    }
    let bytes = handle
        .read_bytes()
        .map_err(|error| format!("Could not attach {name}: {error}"))?;
    if bytes.len() as u64 > MAX_ATTACHMENT_BYTES {
        return Err(format!(
            "Could not attach {name}: file exceeds the 20 MB limit"
        ));
    }
    use base64::Engine as _;
    let mime = attachment_mime(handle);
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(Payload::AttachmentReady {
        name,
        uri: format!("data:{mime};base64,{encoded}"),
        is_image,
    })
}

fn home_directory() -> Option<PathBuf> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    if let Some(dirs) = rune::dirs::AppDirs::new("dev.echochamber") {
        return Some(dirs.data().to_path_buf());
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
}

fn expand_tilde(path: &str) -> String {
    if path == "~" {
        return home_directory()
            .map(|home| home.display().to_string())
            .unwrap_or_else(|| path.to_owned());
    }
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = home_directory()
    {
        return home.join(rest).display().to_string();
    }
    path.to_owned()
}

fn resolve_export_path(
    session_id: &str,
    directory: &str,
    requested: Option<&str>,
) -> Result<PathBuf, String> {
    if let Some(requested) = requested.map(str::trim).filter(|path| !path.is_empty()) {
        let expanded = expand_tilde(requested);
        let path = PathBuf::from(expanded);
        return Ok(if path.is_absolute() {
            path
        } else {
            Path::new(directory).join(path)
        });
    }
    let file_name = format!("echochamber-{session_id}.json");
    if let Some(home) = home_directory() {
        let downloads = home.join("Downloads");
        if downloads.is_dir() {
            return Ok(downloads.join(file_name));
        }
        return Ok(home.join(file_name));
    }
    Ok(Path::new(directory).join(file_name))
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

fn event_worker(client: EchochamberClient, event_tx: mpsc::Sender<EventMsg>, waker: Waker) {
    let mut backoff = EVENT_BACKOFF_MIN;
    loop {
        let mut connected = false;
        match client.event_stream(EVENT_TYPES) {
            Ok(mut stream) => loop {
                match stream.next_event() {
                    Ok(Some(event)) if event.kind == "server.connected" => {
                        connected = true;
                        backoff = EVENT_BACKOFF_MIN;
                        let stream_id = event
                            .data
                            .get("stream")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        if event_tx
                            .send(EventMsg::Connected { stream: stream_id })
                            .is_err()
                        {
                            return;
                        }
                        waker();
                    }
                    Ok(Some(event)) => {
                        if event_tx.send(EventMsg::Event(event)).is_err() {
                            return;
                        }
                        waker();
                    }
                    Ok(None) => break,
                    Err(_) => break,
                }
            },
            Err(_) => {}
        }
        if event_tx.send(EventMsg::Disconnected).is_err() {
            return;
        }
        waker();
        if !connected {
            backoff = (backoff * 2).min(EVENT_BACKOFF_MAX);
        }
        thread::sleep(backoff);
    }
}

fn start_server_workers(s: &mut State, waker: Waker) {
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
    let event_tx = services.event_tx.clone();
    let client = services.client.clone();
    let event_waker = waker.clone();
    thread::spawn(move || event_worker(client, event_tx, event_waker));
    s.image_cache = Some(ImageCache::new(waker));
    s.request(Request::Running);
    s.request(Request::Projects);
}

fn setup(s: &mut State, waker: Waker) {
    s.runtime_waker = Some(waker.clone());
    share::set_share_waker(waker.clone());
    s.workers_started = true;
    let original = s.active_server;
    for index in 0..s.server_entries.len() {
        if s.active_server != index {
            s.swap_active_view_to(index);
        }
        start_server_workers(s, waker.clone());
    }
    if s.active_server != original {
        s.swap_active_view_to(original);
    }
    if s.open_session.is_none()
        && let Some(active) = tabs::active_session_id(s)
    {
        tabs::restore_active_session(s, active);
    }
    if let Ok(session_id) = std::env::var("ECHOCHAMBER_OPEN_SESSION")
        && !session_id.trim().is_empty()
    {
        open_session(s, session_id);
    }
}

/// Assigns only when the value would render differently, so `poll` can report a change.
fn set_if_changed<T: PartialEq>(slot: &mut T, value: T, changed: &mut bool) {
    if *slot != value {
        *slot = value;
        *changed = true;
    }
}

fn session_revert_message_id(s: &State) -> Option<String> {
    s.session
        .as_ref()?
        .extra
        .get("revert")?
        .get("messageID")?
        .as_str()
        .map(str::to_owned)
}

fn apply_revert_boundary(s: &mut State) {
    let Some(boundary) = session_revert_message_id(s) else {
        return;
    };
    if let Some(index) = s.messages.iter().position(|message| message.id == boundary) {
        s.messages.truncate(index);
        s.sync_read_images();
        ensure_focused_target_valid(s);
    }
}

fn update_session_cache(s: &mut State, updated: &Session) {
    remember_session_meta(s, updated);
    if let Some(session) = s.session.as_mut()
        && session.id == updated.id
    {
        *session = updated.clone();
    }
    for session in &mut s.brainstorm.sessions {
        if session.id == updated.id {
            *session = updated.clone();
        }
    }
    for running in &mut s.running {
        if running.id == updated.id {
            *running = updated.clone();
        }
    }
    for items in s.project_sessions.values_mut() {
        for item in items {
            if item.session.id == updated.id {
                item.session = updated.clone();
            }
        }
    }
    for worktrees in s.project_worktrees.values_mut() {
        for worktree in worktrees {
            for item in &mut worktree.sessions {
                if item.session.id == updated.id {
                    item.session = updated.clone();
                }
            }
        }
    }
}

fn refresh_after_session_change(s: &mut State) {
    s.enqueue(Request::Projects);
    s.enqueue(Request::Running);
    for project_id in s.expanded_projects.iter().cloned().collect::<Vec<_>>() {
        s.request_project_sessions(&project_id);
        s.request_project_worktrees(&project_id);
    }
}

fn resync_visible(s: &mut State) {
    s.request(Request::Running);
    s.request(Request::Projects);
    for project_id in s.expanded_projects.iter().cloned().collect::<Vec<_>>() {
        s.request_project_sessions(&project_id);
        s.request_project_worktrees(&project_id);
    }
    if let Some(session_id) = s.open_session.clone() {
        s.request(Request::Session(session_id.clone()));
        s.request(Request::Messages(session_id.clone()));
        s.request(Request::ContextUsage(session_id));
    }
    if s.brainstorm.open {
        brainstorm::request_brainstorm_refresh(s);
    }
}

fn remember_event(s: &mut State, event: &ServerEvent) -> bool {
    if event.id.is_empty() {
        return true;
    }
    if !s.event_seen_ids.insert(event.id.clone()) {
        return false;
    }
    s.event_seen_order.push_back(event.id.clone());
    while s.event_seen_order.len() > EVENT_SEEN_LIMIT {
        if let Some(old) = s.event_seen_order.pop_front() {
            s.event_seen_ids.remove(&old);
        }
    }
    true
}

fn accept_durable_event(s: &mut State, event: &ServerEvent) -> bool {
    let Some(durable) = &event.durable else {
        return true;
    };
    if let Some(previous) = s.durable_seq.get(&durable.aggregate_id).copied()
        && durable.seq <= previous
    {
        return false;
    }
    s.durable_seq
        .insert(durable.aggregate_id.clone(), durable.seq);
    true
}

fn patch_session<F: FnMut(&mut Session) -> bool>(
    s: &mut State,
    session_id: &str,
    mut update: F,
) -> bool {
    let mut changed = false;
    if let Some(session) = s.session.as_mut()
        && session.id == session_id
        && update(session)
    {
        changed = true;
    }
    for session in &mut s.brainstorm.sessions {
        if session.id == session_id && update(session) {
            changed = true;
        }
    }
    for session in &mut s.running {
        if session.id == session_id && update(session) {
            changed = true;
        }
    }
    for items in s.project_sessions.values_mut() {
        for item in items {
            if item.session.id == session_id && update(&mut item.session) {
                changed = true;
            }
        }
    }
    for worktrees in s.project_worktrees.values_mut() {
        for worktree in worktrees {
            for item in &mut worktree.sessions {
                if item.session.id == session_id && update(&mut item.session) {
                    changed = true;
                }
            }
        }
    }
    changed
}

fn cached_session(s: &State, session_id: &str) -> Option<Session> {
    if let Some(session) = s.session.as_ref()
        && session.id == session_id
    {
        return Some(session.clone());
    }
    if let Some(session) = s
        .brainstorm
        .sessions
        .iter()
        .find(|session| session.id == session_id)
    {
        return Some(session.clone());
    }
    if let Some(session) = s.running.iter().find(|session| session.id == session_id) {
        return Some(session.clone());
    }
    for items in s.project_sessions.values() {
        if let Some(item) = items.iter().find(|item| item.session.id == session_id) {
            return Some(item.session.clone());
        }
    }
    for worktrees in s.project_worktrees.values() {
        for worktree in worktrees {
            if let Some(item) = worktree
                .sessions
                .iter()
                .find(|item| item.session.id == session_id)
            {
                return Some(item.session.clone());
            }
        }
    }
    None
}

fn ensure_running(s: &mut State, session_id: &str) -> bool {
    if s.running.iter().any(|session| session.id == session_id) {
        return false;
    }
    if let Some(session) = cached_session(s, session_id) {
        s.running.push(session);
        return true;
    }
    s.request(Request::Running);
    false
}

fn remove_running(s: &mut State, session_id: &str) -> bool {
    let before = s.running.len();
    s.running.retain(|session| session.id != session_id);
    before != s.running.len()
}

fn remove_session(s: &mut State, session_id: &str) -> bool {
    let mut changed = false;
    s.message_cache.remove(session_id);
    if s.composer_buffers.remove(session_id).is_some() {
        changed = true;
    }
    if s.open_session.as_deref() == Some(session_id) {
        s.open_session = None;
        s.session = None;
        s.composer = TextEdit::default();
        s.composer_mentions.clear();
        s.composer_files.clear();
        s.attachment_loading = 0;
        s.autocomplete.close_popup();
        s.autocomplete.last_text.clear();
        s.autocomplete.last_focus = 0;
        s.autocomplete.last_directory = None;
        s.autocomplete.dismissed = None;
        s.messages.clear();
        s.messages_cursor = None;
        s.context_usage = None;
        s.read_images.clear();
        s.markdown_image_keys.clear();
        s.markdown_image_requested.clear();
        s.image_overlay = None;
        panels::close_panel(s, features::SidePanel::Media);
        clear_inspect(s);
        close_session_dialogs(s);
        changed = true;
    } else if s
        .session
        .as_ref()
        .is_some_and(|session| session.id == session_id)
    {
        s.session = None;
        changed = true;
    }
    if remove_running(s, session_id) {
        changed = true;
    }
    let focus_parent = if s.brainstorm.focus.as_deref() == Some(session_id) {
        s.brainstorm
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .and_then(|session| session.fork.as_ref())
            .map(|fork| fork.session_id.clone())
    } else {
        None
    };
    let brainstorm_before = s.brainstorm.sessions.len();
    s.brainstorm
        .sessions
        .retain(|session| session.id != session_id);
    if brainstorm_before != s.brainstorm.sessions.len() {
        changed = true;
    }
    if s.brainstorm.focus.as_deref() == Some(session_id) {
        s.brainstorm.focus = focus_parent.filter(|parent| {
            s.brainstorm
                .sessions
                .iter()
                .any(|session| session.id == *parent)
        });
        changed = true;
    }
    if s.brainstorm
        .drag
        .as_ref()
        .is_some_and(|drag| drag.source == session_id)
    {
        s.brainstorm.drag = None;
        changed = true;
    }
    s.brainstorm.usage.remove(session_id);
    for items in s.project_sessions.values_mut() {
        let before = items.len();
        items.retain(|item| item.session.id != session_id);
        if before != items.len() {
            changed = true;
        }
    }
    for worktrees in s.project_worktrees.values_mut() {
        for worktree in worktrees {
            let before = worktree.sessions.len();
            worktree
                .sessions
                .retain(|item| item.session.id != session_id);
            if before != worktree.sessions.len() {
                changed = true;
            }
        }
    }
    s.durable_seq.remove(session_id);
    if s.session_meta.remove(session_id).is_some() {
        changed = true;
    }
    if rebuild_unread_projects(s) {
        changed = true;
    }
    changed
}

fn invalidate_catalogs(s: &mut State) -> bool {
    let mut changed = false;
    if s.autocomplete.catalog_key.take().is_some()
        || !s.autocomplete.commands.is_empty()
        || !s.autocomplete.agents.is_empty()
        || !s.autocomplete.skills.is_empty()
        || !s.autocomplete.references.is_empty()
    {
        s.autocomplete.commands.clear();
        s.autocomplete.agents.clear();
        s.autocomplete.skills.clear();
        s.autocomplete.references.clear();
        changed = true;
    }
    s.autocomplete.catalog_attempted_key = None;
    if s.session_options.key.take().is_some()
        || !s.session_options.agents.is_empty()
        || !s.session_options.models.is_empty()
        || s.session_options.default_model.is_some()
        || !s.session_options.providers.is_empty()
    {
        s.session_options.agents.clear();
        s.session_options.models.clear();
        s.session_options.default_model = None;
        s.session_options.providers.clear();
        s.session_options.popup = None;
        changed = true;
    }
    s.session_options.attempted_key = None;
    changed
}

fn event_session_id(event: &ServerEvent) -> Option<&str> {
    event.data.get("sessionID").and_then(Value::as_str)
}

fn event_assistant_message_id(event: &ServerEvent) -> Option<&str> {
    event.data.get("assistantMessageID").and_then(Value::as_str)
}

fn assistant_message_mut<'a>(
    s: &'a mut State,
    event: &ServerEvent,
    message_id: &str,
) -> Option<&'a mut SessionMessage> {
    let session_id = event_session_id(event)?;
    if s.open_session.as_deref() != Some(session_id) {
        return None;
    }
    if let Some(index) = s
        .messages
        .iter()
        .position(|message| message.id == message_id)
    {
        return s.messages.get_mut(index);
    }
    let mut time = MessageTime::default();
    time.created = event.created.unwrap_or(0.0);
    s.messages.push(SessionMessage {
        id: message_id.to_owned(),
        time,
        kind: MessageKind::Assistant,
        text: None,
        content: Vec::new(),
        extra: serde_json::Map::new(),
    });
    s.messages.last_mut()
}

fn part_index(message: &SessionMessage, kind: ContentKind, ordinal: usize) -> Option<usize> {
    if ordinal < message.content.len() && message.content[ordinal].kind == kind {
        return Some(ordinal);
    }
    message.content.iter().rposition(|part| part.kind == kind)
}

fn apply_part_delta(s: &mut State, event: &ServerEvent, kind: ContentKind, field: &str) -> bool {
    let Some(message_id) = event_assistant_message_id(event) else {
        return false;
    };
    let Some(delta) = event.data.get(field).and_then(Value::as_str) else {
        return false;
    };
    let ordinal = event
        .data
        .get("ordinal")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let Some(message) = assistant_message_mut(s, event, message_id) else {
        return false;
    };
    let index = part_index(message, kind, ordinal).unwrap_or_else(|| {
        message.content.push(MessageContent {
            kind,
            text: Some(String::new()),
            extra: serde_json::Map::new(),
        });
        message.content.len() - 1
    });
    message.content[index]
        .text
        .get_or_insert_with(String::new)
        .push_str(delta);
    true
}

fn apply_part_text(s: &mut State, event: &ServerEvent, kind: ContentKind, field: &str) -> bool {
    let Some(message_id) = event_assistant_message_id(event) else {
        return false;
    };
    let Some(text) = event.data.get(field).and_then(Value::as_str) else {
        return false;
    };
    let ordinal = event
        .data
        .get("ordinal")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let Some(message) = assistant_message_mut(s, event, message_id) else {
        return false;
    };
    let index = part_index(message, kind, ordinal).unwrap_or_else(|| {
        message.content.push(MessageContent {
            kind,
            text: Some(String::new()),
            extra: serde_json::Map::new(),
        });
        message.content.len() - 1
    });
    message.content[index].text = Some(text.to_owned());
    true
}

fn request_message_refresh(s: &mut State, event: &ServerEvent) -> bool {
    let Some(session_id) = event_session_id(event) else {
        return false;
    };
    let Some(message_id) = event_assistant_message_id(event) else {
        return false;
    };
    if s.open_session.as_deref() != Some(session_id) {
        return false;
    }
    s.request(Request::Message {
        session: session_id.to_owned(),
        message: message_id.to_owned(),
    });
    false
}

fn request_open_session_refresh(s: &mut State, event: &ServerEvent, messages: bool) -> bool {
    let Some(session_id) = event_session_id(event) else {
        return false;
    };
    if s.open_session.as_deref() != Some(session_id) {
        return false;
    }
    s.request(Request::Session(session_id.to_owned()));
    if messages {
        s.request(Request::Messages(session_id.to_owned()));
    }
    s.request(Request::ContextUsage(session_id.to_owned()));
    false
}

fn apply_event(s: &mut State, event: &ServerEvent) -> bool {
    if event.kind == "server.connected" {
        return false;
    }
    if !remember_event(s, event) || !accept_durable_event(s, event) {
        return false;
    }
    if let Some(session_id) = event_session_id(event)
        && s.open_session.as_deref() != Some(session_id)
        && matches!(
            event.kind.as_str(),
            "session.message.content.updated"
                | "session.text.delta"
                | "session.reasoning.delta"
                | "session.text.ended"
                | "session.reasoning.ended"
                | "session.tool.called"
                | "session.tool.success"
                | "session.tool.failed"
                | "session.step.ended"
                | "session.step.failed"
                | "session.synthetic"
                | "session.skill.activated"
                | "session.shell.started"
                | "session.shell.ended"
                | "session.compaction.started"
                | "session.compaction.ended"
                | "session.compaction.failed"
                | "session.revert.staged"
                | "session.revert.cleared"
                | "session.revert.committed"
                | "session.inbox.delivered"
                | "session.inbox.enqueued"
                | "session.inbox.cancelled"
                | "session.inbox.delivery.changed"
                | "session.deleted"
                | "session.execution.started"
                | "session.execution.succeeded"
                | "session.execution.failed"
                | "session.execution.interrupted"
        )
    {
        s.message_cache.remove(session_id);
    }
    match event.kind.as_str() {
        "location.shutdown" => {
            resync_visible(s);
            false
        }
        "models-dev.refreshed" => invalidate_catalogs(s),
        "session.created" | "session.forked" => {
            let Some(session_id) = event_session_id(event).map(str::to_owned) else {
                return false;
            };
            let project_id = event
                .data
                .get("projectID")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let mut changed = false;
            if let Some(project_id) = project_id {
                if unarchive_project(s, &project_id) {
                    changed = true;
                }
                if !s.projects.iter().any(|project| project.id == project_id) {
                    s.request(Request::Projects);
                }
                if s.expanded_projects.contains(&project_id) {
                    s.request_project_sessions(&project_id);
                }
            }
            if s.open_session.as_deref() == Some(session_id.as_str()) {
                s.request(Request::Session(session_id));
            }
            if s.brainstorm.open {
                s.request(Request::BrainstormSessions);
            }
            changed
        }
        "session.renamed" => {
            let Some(session_id) = event_session_id(event) else {
                return false;
            };
            let Some(title) = event.data.get("title").and_then(Value::as_str) else {
                return false;
            };
            let mut changed = patch_session(s, session_id, |session| {
                if session.title.as_deref() == Some(title) {
                    return false;
                }
                session.title = Some(title.to_owned());
                true
            });
            if let Some(meta) = s.session_meta.get_mut(session_id)
                && meta.title.as_deref() != Some(title)
            {
                meta.title = Some(title.to_owned());
                changed = true;
            }
            changed
        }
        "session.agent.selected" => {
            let Some(session_id) = event_session_id(event) else {
                return false;
            };
            let Some(agent) = event.data.get("agent").and_then(Value::as_str) else {
                return false;
            };
            patch_session(s, session_id, |session| {
                if session.agent.as_deref() == Some(agent) {
                    return false;
                }
                session.agent = Some(agent.to_owned());
                true
            })
        }
        "session.model.selected" => {
            let Some(session_id) = event_session_id(event) else {
                return false;
            };
            let Some(model) = event
                .data
                .get("model")
                .cloned()
                .and_then(|value| serde_json::from_value::<ModelRef>(value).ok())
            else {
                return false;
            };
            patch_session(s, session_id, |session| {
                if session.model.as_ref() == Some(&model) {
                    return false;
                }
                session.model = Some(model.clone());
                true
            })
        }
        "session.moved" => {
            let Some(session_id) = event_session_id(event) else {
                return false;
            };
            let location = event
                .data
                .get("location")
                .cloned()
                .and_then(|value| serde_json::from_value::<SessionLocation>(value).ok());
            let project_id = event
                .data
                .get("projectID")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let subpath = event
                .data
                .get("subpath")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let mut changed = patch_session(s, session_id, |session| {
                let mut updated = false;
                if let Some(location) = &location
                    && session.location != *location
                {
                    session.location = location.clone();
                    updated = true;
                }
                if let Some(project_id) = &project_id
                    && session.project_id != *project_id
                {
                    session.project_id = project_id.clone();
                    updated = true;
                }
                if session.subpath != subpath {
                    session.subpath = subpath.clone();
                    updated = true;
                }
                updated
            });
            if s.open_session.as_deref() == Some(session_id) && invalidate_catalogs(s) {
                changed = true;
            }
            let mut meta_changed = false;
            if let Some(meta) = s.session_meta.get_mut(session_id) {
                if let Some(project_id) = &project_id
                    && meta.project_id != *project_id
                {
                    meta.project_id = project_id.clone();
                    meta_changed = true;
                }
            } else if let Some(session) = cached_session(s, session_id) {
                s.session_meta.insert(
                    session_id.to_owned(),
                    SessionMeta {
                        is_subagent: session.parent_id.is_some(),
                        project_id: session.project_id,
                        title: session.title.clone(),
                        idle: session.time.idle,
                        viewed: session.time.viewed,
                        archived: session.time.archived.is_some(),
                    },
                );
                meta_changed = true;
            }
            if meta_changed {
                changed = true;
            }
            if rebuild_unread_projects(s) {
                changed = true;
            }
            if let Some(project_id) = project_id
                && s.expanded_projects.contains(&project_id)
            {
                s.request_project_sessions(&project_id);
            }
            changed
        }
        "session.metadata.updated" => {
            let Some(session_id) = event_session_id(event) else {
                return false;
            };
            let metadata = event.data.get("metadata").cloned().unwrap_or(Value::Null);
            patch_session(s, session_id, |session| {
                if session.extra.get("metadata") == Some(&metadata) {
                    return false;
                }
                session
                    .extra
                    .insert("metadata".to_owned(), metadata.clone());
                true
            })
        }
        "permission.asked" => features::on_permission_asked(s, event),
        "permission.replied" => features::on_permission_replied(s, event),
        "form.replied" | "form.cancelled" => features::on_form_settled(s, event),
        "session.permissions" => {
            let Some(session_id) = event_session_id(event) else {
                return false;
            };
            let permissions = event
                .data
                .get("permissions")
                .cloned()
                .unwrap_or(Value::Null);
            patch_session(s, session_id, |session| {
                if session.extra.get("permissions") == Some(&permissions) {
                    return false;
                }
                session
                    .extra
                    .insert("permissions".to_owned(), permissions.clone());
                true
            })
        }
        "session.viewed" => {
            let Some(session_id) = event_session_id(event) else {
                return false;
            };
            let Some(idle) = event.data.get("idle").and_then(Value::as_f64) else {
                return false;
            };
            let mut changed = patch_session(s, session_id, |session| {
                if session.time.viewed == Some(idle) {
                    return false;
                }
                session.time.viewed = Some(idle);
                true
            });
            if update_session_meta_viewed(s, session_id, idle) {
                changed = true;
            }
            if rebuild_unread_projects(s) {
                changed = true;
            }
            changed
        }
        "session.archived" => {
            let Some(session_id) = event_session_id(event) else {
                return false;
            };
            let archived = event.created.unwrap_or(0.0);
            apply_session_archived_at(s, session_id, Some(archived))
        }
        "session.unarchived" => {
            let Some(session_id) = event_session_id(event) else {
                return false;
            };
            apply_session_archived_at(s, session_id, None)
        }
        "session.usage.updated" => {
            let Some(session_id) = event_session_id(event) else {
                return false;
            };
            let cost = event.data.get("cost").and_then(Value::as_f64);
            let tokens = event
                .data
                .get("tokens")
                .cloned()
                .and_then(|value| serde_json::from_value::<TokenUsage>(value).ok());
            patch_session(s, session_id, |session| {
                let mut updated = false;
                if let Some(cost) = cost
                    && session.cost != cost
                {
                    session.cost = cost;
                    updated = true;
                }
                if let Some(tokens) = &tokens
                    && session.tokens != *tokens
                {
                    session.tokens = tokens.clone();
                    updated = true;
                }
                updated
            })
        }
        "session.deleted" => {
            let Some(session_id) = event_session_id(event) else {
                return false;
            };
            remove_session(s, session_id)
        }
        "session.status" => {
            let Some(session_id) = event_session_id(event) else {
                return false;
            };
            let kind = event
                .data
                .get("status")
                .and_then(|status| status.get("type"))
                .and_then(Value::as_str);
            match kind {
                Some("busy" | "retry") => ensure_running(s, session_id),
                Some("idle") => {
                    let mut changed = remove_running(s, session_id);
                    if let Some(idle) = event.created
                        && mark_session_idle(s, session_id, idle)
                    {
                        changed = true;
                    }
                    changed
                }
                _ => false,
            }
        }
        "session.idle" => {
            let Some(session_id) = event_session_id(event).map(str::to_owned) else {
                return false;
            };
            let idle = event.created.unwrap_or(0.0);
            let mut changed = remove_running(s, &session_id);
            if mark_session_idle(s, &session_id, idle) {
                changed = true;
            }
            let unread_idle = s
                .session
                .as_ref()
                .filter(|session| session.id == session_id && session_is_unread(session))
                .and_then(|session| session.time.idle);
            if let Some(idle) = unread_idle {
                s.request(Request::ViewSession {
                    session: session_id,
                    idle,
                });
            }
            changed
        }
        "session.execution.started" => {
            let Some(session_id) = event_session_id(event) else {
                return false;
            };
            ensure_running(s, session_id)
        }
        "session.execution.succeeded"
        | "session.execution.failed"
        | "session.execution.interrupted" => {
            let Some(session_id) = event_session_id(event).map(str::to_owned) else {
                return false;
            };
            let outcome = match event.kind.as_str() {
                "session.execution.succeeded" => SessionOutcome::Succeeded,
                "session.execution.failed" => SessionOutcome::Failed,
                _ => SessionOutcome::Interrupted,
            };
            let session_label = session_notification_label(s, &session_id);
            let mut changed = remove_running(s, &session_id);
            if tabs::reveal_hidden_until_reply(s, &session_id) {
                changed = true;
            }
            if patch_session(s, &session_id, |session| {
                if session.outcome == Some(outcome) {
                    return false;
                }
                session.outcome = Some(outcome);
                true
            }) {
                changed = true;
            }
            let shutdown = outcome == SessionOutcome::Interrupted
                && event.data.get("reason").and_then(Value::as_str) == Some("shutdown");
            if !shutdown {
                if let Some(idle) = event.created {
                    if mark_session_idle(s, &session_id, idle) {
                        changed = true;
                    }
                } else {
                    s.request(Request::Projects);
                }
            }
            match outcome {
                SessionOutcome::Succeeded => {
                    notify_user("Turn finished", &session_label);
                }
                SessionOutcome::Failed => {
                    let mut body = session_label;
                    if let Some(error) = notification_error_text(event.data.get("error")) {
                        body = format!("{body}: {error}");
                    }
                    notify_user("Turn failed", &body);
                }
                SessionOutcome::Interrupted => {}
            }
            if s.open_session.as_deref() == Some(session_id.as_str()) {
                s.request(Request::Session(session_id.clone()));
                s.request(Request::ContextUsage(session_id));
            }
            if matches!(outcome, SessionOutcome::Succeeded) && s.features.review.open {
                review::refresh(s);
                changed = true;
            }
            s.refresh_worktree_statuses();
            changed
        }
        "filesystem.changed" => {
            let mut changed = false;
            if s.features.files.open {
                files::refresh(s);
                changed = true;
            }
            if s.features.review.open {
                review::refresh(s);
                changed = true;
            }
            changed
        }
        "form.created" => {
            let form = event.data.get("form").unwrap_or(&event.data);
            let question = form
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|title| !title.is_empty())
                .unwrap_or("Waiting for your answer");
            let session_id = form
                .get("sessionID")
                .and_then(Value::as_str)
                .or_else(|| event.data.get("sessionID").and_then(Value::as_str));
            let body = match session_id {
                Some(session_id) => {
                    format!("{}: {question}", session_notification_label(s, session_id))
                }
                None => question.to_owned(),
            };
            notify_user("Agent question", &body);
            features::on_form_created(s, event)
        }
        "session.message.content.updated" => {
            let Some(session_id) = event_session_id(event) else {
                return false;
            };
            let Some(message_id) = event.data.get("messageID").and_then(Value::as_str) else {
                return false;
            };
            let content = event
                .data
                .get("content")
                .cloned()
                .and_then(|value| serde_json::from_value::<Vec<MessageContent>>(value).ok());
            let Some(content) = content else {
                return false;
            };
            if s.open_session.as_deref() != Some(session_id) {
                return false;
            }
            let mut changed = false;
            if let Some(message) = s
                .messages
                .iter_mut()
                .find(|message| message.id == message_id)
            {
                if message.content != content {
                    message.content = content;
                    changed = true;
                }
            } else {
                let mut time = MessageTime::default();
                time.created = event.created.unwrap_or(0.0);
                s.messages.push(SessionMessage {
                    id: message_id.to_owned(),
                    time,
                    kind: MessageKind::Assistant,
                    text: None,
                    content,
                    extra: serde_json::Map::new(),
                });
                changed = true;
            }
            if changed {
                s.sync_read_images();
                ensure_focused_target_valid(s);
            }
            changed
        }
        "session.text.delta" => apply_part_delta(s, event, ContentKind::Text, "delta"),
        "session.reasoning.delta" => apply_part_delta(s, event, ContentKind::Reasoning, "delta"),
        "session.text.ended" => apply_part_text(s, event, ContentKind::Text, "text"),
        "session.reasoning.ended" => apply_part_text(s, event, ContentKind::Reasoning, "text"),
        "session.tool.called"
        | "session.tool.success"
        | "session.tool.failed"
        | "session.step.ended"
        | "session.step.failed" => request_message_refresh(s, event),
        "session.synthetic"
        | "session.skill.activated"
        | "session.shell.started"
        | "session.shell.ended"
        | "session.compaction.started" => {
            let Some(session_id) = event_session_id(event) else {
                return false;
            };
            if s.open_session.as_deref() == Some(session_id) {
                s.request(Request::Messages(session_id.to_owned()));
            }
            false
        }
        "session.inbox.delivered"
        | "session.inbox.enqueued"
        | "session.inbox.cancelled"
        | "session.inbox.delivery.changed" => {
            let Some(session_id) = event_session_id(event) else {
                return false;
            };
            if s.open_session.as_deref() == Some(session_id) {
                s.request(Request::Messages(session_id.to_owned()));
                features::request_session_inbox(s, session_id);
            }
            false
        }
        "session.compaction.ended"
        | "session.compaction.failed"
        | "session.revert.staged"
        | "session.revert.cleared"
        | "session.revert.committed" => request_open_session_refresh(s, event, true),
        "project.updated" => {
            if let Ok(project) = serde_json::from_value::<Project>(event.data.clone()) {
                if let Some(existing) = s.projects.iter_mut().find(|item| item.id == project.id) {
                    if *existing == project {
                        return false;
                    }
                    *existing = project;
                    return true;
                }
                s.projects.push(project);
                true
            } else {
                s.request(Request::Projects);
                false
            }
        }
        "worktree.updated" | "worktree.resolved" => {
            let Some(project_id) = event
                .data
                .get("projectID")
                .and_then(Value::as_str)
                .map(str::to_owned)
            else {
                return false;
            };
            if s.expanded_projects.contains(&project_id) {
                s.request_project_worktrees(&project_id);
                s.request_project_sessions(&project_id);
            }
            false
        }
        "config.updated" | "agent.updated" | "model.updated" | "provider.updated"
        | "command.updated" | "skill.updated" | "reference.updated" => invalidate_catalogs(s),
        _ => false,
    }
}

fn process_event_messages(s: &mut State) -> bool {
    let mut changed = false;
    while let Ok(message) = s.event_rx.try_recv() {
        match message {
            EventMsg::Connected { stream } => {
                let was_connected = s.event_status == EventStatus::Connected;
                s.event_status = EventStatus::Connected;
                s.event_connected_once = true;
                s.event_stream_id = stream;
                resync_visible(s);
                if !was_connected {
                    changed = true;
                }
            }
            EventMsg::Disconnected => {
                if s.event_status != EventStatus::Disconnected {
                    s.event_status = EventStatus::Disconnected;
                    changed = true;
                }
            }
            EventMsg::Event(event) => {
                if apply_event(s, &event) {
                    changed = true;
                }
            }
        }
    }
    changed
}

fn poll(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    if !s.runtime_style_applied {
        s.runtime_style_applied = true;
        apply_font_families(&s.settings, tx);
        tx.set_color_scheme(s.settings.theme_mode.color_scheme());
    }
    let original = s.active_server;
    let drawer_open = s.mobile_drawer_open;
    let show_settings = s.show_settings;
    let show_pair = s.show_pair;
    let show_servers = s.show_servers;
    let server_form_open = s.server_form_open;
    for index in 0..s.server_entries.len() {
        if index == original {
            continue;
        }
        s.swap_active_view_to(index);
        // Keep inactive connections fed so their views and notifications stay current. Only the
        // active connection's changes drive a repaint, and background work must not yank shared
        // shell overlays away from the user.
        let _ = poll_connection(s, _now, tx);
    }
    if s.active_server != original {
        s.swap_active_view_to(original);
    }
    s.mobile_drawer_open = drawer_open;
    s.show_settings = show_settings;
    s.show_pair = show_pair;
    s.show_servers = show_servers;
    s.server_form_open = server_form_open;
    let mut changed = poll_connection(s, _now, tx);
    if share::poll_share_results(s) {
        changed = true;
    }
    changed
}

fn poll_connection(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    let was_syncing = is_syncing(s);
    while let Ok(Res { cmd, result }) = s.res_rx.try_recv() {
        s.pending.remove(&cmd.id);
        let ok = result.is_ok();
        match result {
            Ok(Payload::Running(running)) => set_if_changed(&mut s.running, running, &mut changed),
            Ok(Payload::Projects {
                projects,
                latest_finished,
                session_meta,
            }) => {
                set_if_changed(&mut s.projects, projects, &mut changed);
                set_if_changed(
                    &mut s.project_latest_finished,
                    latest_finished,
                    &mut changed,
                );
                set_if_changed(&mut s.session_meta, session_meta, &mut changed);
                if rebuild_unread_projects(s) {
                    changed = true;
                }
                let valid: HashSet<String> = s
                    .projects
                    .iter()
                    .map(|project| project.id.clone())
                    .collect();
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
                let worktrees = s.project_worktrees.len();
                s.project_worktrees
                    .retain(|project_id, _| valid.contains(project_id));
                if s.project_worktrees.len() != worktrees {
                    changed = true;
                }
                if share::prepare_share_target(s) {
                    changed = true;
                }
            }
            Ok(Payload::ProjectSessions {
                project_id,
                sessions,
            }) => {
                if s.expanded_projects.contains(&project_id)
                    || (s.share.target_open
                        && s.share.selected_project.as_deref() == Some(project_id.as_str()))
                {
                    let entry = s.project_sessions.entry(project_id).or_default();
                    if *entry != sessions {
                        *entry = sessions;
                        changed = true;
                    }
                }
            }
            Ok(Payload::ProjectWorktrees {
                project_id,
                worktrees,
            }) => {
                if s.expanded_projects.contains(&project_id)
                    || (s.share.target_open
                        && s.share.selected_project.as_deref() == Some(project_id.as_str()))
                {
                    let entry = s.project_worktrees.entry(project_id.clone()).or_default();
                    if *entry != worktrees {
                        *entry = worktrees;
                        changed = true;
                    }
                }
                if s.expanded_projects.contains(&project_id) {
                    s.request_project_worktree_statuses(&project_id);
                }
            }
            Ok(Payload::WorktreeStatuses { statuses }) => {
                for (directory, status) in statuses {
                    if s.worktree_statuses.get(&directory) != Some(&status) {
                        s.worktree_statuses.insert(directory, status);
                        changed = true;
                    }
                }
            }
            Ok(Payload::WorktreeMerged {
                project_id,
                directory,
                base,
            }) => {
                if let Some(worktrees) = s.project_worktrees.get_mut(&project_id) {
                    worktrees.retain(|item| item.worktree.directory != directory);
                }
                s.worktree_statuses.remove(&directory);
                s.collapsed_worktree_sessions.remove(&directory);
                let name = Path::new(&directory)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| directory.clone());
                s.notice = Some(format!("Merged {name} into {base} and removed worktree"));
                refresh_after_session_change(s);
                changed = true;
            }
            Ok(Payload::Session(session)) => {
                remember_session_meta(s, &session);
                if s.open_session.as_deref() == Some(session.id.as_str()) {
                    let session_id = session.id.clone();
                    let unread_idle = session_is_unread(&session)
                        .then_some(session.time.idle)
                        .flatten();
                    set_if_changed(&mut s.session, Some(*session), &mut changed);
                    s.sync_read_images();
                    apply_revert_boundary(s);
                    if let Some(idle) = unread_idle {
                        s.request(Request::ViewSession {
                            session: session_id,
                            idle,
                        });
                    }
                }
            }
            Ok(Payload::BrainstormSessions(sessions)) => {
                if brainstorm::receive_brainstorm_sessions(s, sessions) {
                    changed = true;
                }
            }
            Ok(Payload::Messages {
                session_id,
                messages,
                next_cursor,
            }) => {
                if s.open_session.as_deref() == Some(session_id.as_str()) {
                    let older = match &cmd.request {
                        Request::OlderMessages { session, cursor, .. } => Some((session, cursor)),
                        _ => None,
                    };
                    let accepted = match older {
                        Some((session, cursor)) => {
                            if session == &session_id
                                && s.messages_cursor.as_deref() == Some(cursor.as_str())
                            {
                                let mut older_messages = messages;
                                older_messages.retain(|message| {
                                    !s.messages.iter().any(|existing| existing.id == message.id)
                                });
                                older_messages.append(&mut s.messages);
                                s.messages = older_messages;
                                s.messages_cursor = next_cursor.clone();
                                s.sync_read_images();
                                apply_revert_boundary(s);
                                ensure_focused_target_valid(s);
                                changed = true;
                                true
                            } else {
                                false
                            }
                        }
                        None => {
                            let anchor = messages.iter().find_map(|message| {
                                s.messages
                                    .iter()
                                    .position(|existing| existing.id == message.id)
                            });
                            if let Some(index) = anchor {
                                let mut combined = s.messages[..index].to_vec();
                                combined.extend(messages);
                                if s.messages != combined {
                                    s.messages = combined;
                                    s.sync_read_images();
                                    apply_revert_boundary(s);
                                    ensure_focused_target_valid(s);
                                    changed = true;
                                }
                            } else {
                                if s.messages != messages {
                                    s.messages = messages;
                                    s.sync_read_images();
                                    apply_revert_boundary(s);
                                    ensure_focused_target_valid(s);
                                    changed = true;
                                }
                                s.messages_cursor = next_cursor;
                            }
                            true
                        }
                    };
                    if accepted && let Some(cursor) = s.messages_cursor.clone() {
                        s.request(Request::OlderMessages {
                            session: session_id,
                            cursor,
                            attempt: 0,
                        });
                    }
                } else if s.fork_dialog_open
                    && s.fork_dialog_session.as_deref() == Some(session_id.as_str())
                    && matches!(cmd.request, Request::Messages(_))
                    && s.fork_dialog_messages != messages
                {
                    s.fork_dialog_messages = messages;
                    changed = true;
                }
            }
            Ok(Payload::Message {
                session_id,
                message,
            }) => {
                if s.open_session.as_deref() == Some(session_id.as_str()) {
                    let message = *message;
                    let mut updated = false;
                    if let Some(existing) = s
                        .messages
                        .iter_mut()
                        .find(|existing| existing.id == message.id)
                    {
                        if *existing != message {
                            *existing = message;
                            updated = true;
                        }
                    } else {
                        s.messages.push(message);
                        updated = true;
                    }
                    if updated {
                        s.sync_read_images();
                        ensure_focused_target_valid(s);
                        changed = true;
                    }
                }
            }
            Ok(Payload::ContextUsage { session_id, usage }) => {
                if brainstorm::set_brainstorm_usage(s, &session_id, &usage) {
                    changed = true;
                }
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
                if let Request::Prompt { session, .. }
                | Request::Command { session, .. }
                | Request::RevertThenPrompt { session, .. }
                | Request::RevertThenCommand { session, .. } = &cmd.request
                {
                    if let Some(open) = s.session.as_mut()
                        && open.id == *session
                    {
                        open.extra.remove("revert");
                    }
                    s.enqueue(Request::Session(session.clone()));
                    s.enqueue(Request::Messages(session.clone()));
                    s.enqueue(Request::ContextUsage(session.clone()));
                }
                for project_id in s.expanded_projects.iter().cloned().collect::<Vec<_>>() {
                    s.request_project_sessions(&project_id);
                    s.request_project_worktrees(&project_id);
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
            Ok(Payload::SessionCreated(session)) => {
                let session_id = session.id.clone();
                unarchive_project(s, &session.project_id);
                remember_session_meta(s, &session);
                open_session(s, session_id);
                s.notice = Some("New session created".to_owned());
                refresh_after_session_change(s);
                changed = true;
            }
            Ok(Payload::ProjectCreated(session)) => {
                let session = *session;
                let session_id = session.id.clone();
                let directory = session.location.directory.clone();
                unarchive_project(s, &session.project_id);
                let name = directory_name(&directory);
                remember_session_meta(s, &session);
                open_session(s, session_id);
                s.notice = Some(format!("Project ready · new session opened in {name}"));
                refresh_after_session_change(s);
                changed = true;
            }
            Ok(Payload::DirectoryListed {
                path,
                directory,
                entries,
            }) => {
                if s.project_create_open
                    && s.project_create_loading_path.as_deref() == Some(path.as_str())
                {
                    let mut entries: Vec<FileSystemEntry> = entries
                        .into_iter()
                        .filter(|entry| entry.kind == FileSystemKind::Directory)
                        .collect();
                    entries.sort_by(|a, b| {
                        directory_name(&a.path)
                            .to_lowercase()
                            .cmp(&directory_name(&b.path).to_lowercase())
                            .then_with(|| a.path.cmp(&b.path))
                    });
                    s.project_create_loading_path = None;
                    s.project_create_browse_path = directory.clone();
                    s.project_create_path = TextEdit::new(directory);
                    s.project_create_entries = entries;
                    s.project_create_error = None;
                    changed = true;
                }
            }
            Ok(Payload::WorktreeCreated {
                project_id,
                worktree,
                session,
            }) => {
                unarchive_project(s, &project_id);
                s.worktree_create_open = false;
                s.worktree_create_error = None;
                s.expanded_projects.insert(project_id);
                let session_id = session.id.clone();
                open_session(s, session_id);
                s.notice = Some(format!(
                    "Worktree ready · new session opened in {}",
                    worktree_label(&worktree)
                ));
                refresh_after_session_change(s);
                changed = true;
            }
            Ok(Payload::WorktreeRemoved {
                project_id,
                directory,
            }) => {
                if let Some(worktrees) = s.project_worktrees.get_mut(&project_id) {
                    worktrees.retain(|item| item.worktree.directory != directory);
                }
                s.worktree_statuses.remove(&directory);
                s.collapsed_worktree_sessions.remove(&directory);
                s.worktree_remove_open = false;
                s.worktree_remove_project = None;
                s.worktree_remove_directory = None;
                s.worktree_remove_force = false;
                s.worktree_remove_error = None;
                s.notice = Some("Worktree removed".to_owned());
                refresh_after_session_change(s);
                changed = true;
            }
            Ok(Payload::WorktreeRemoveNeedsForce {
                project_id,
                directory,
                message,
            }) => {
                s.worktree_remove_open = true;
                s.worktree_remove_project = Some(project_id);
                s.worktree_remove_directory = Some(directory);
                s.worktree_remove_force = true;
                s.worktree_remove_error = Some(message);
                changed = true;
            }
            Ok(Payload::SessionForked(session)) => {
                let session = *session;
                let session_id = session.id.clone();
                remember_session_meta(s, &session);
                if s.brainstorm.loaded
                    && session.fork.as_ref().is_some_and(|fork| {
                        s.brainstorm
                            .sessions
                            .iter()
                            .any(|item| item.id == fork.session_id)
                    })
                    && !s
                        .brainstorm
                        .sessions
                        .iter()
                        .any(|item| item.id == session_id)
                {
                    s.brainstorm.sessions.push(session.clone());
                }
                open_session(s, session_id);
                s.notice = Some("Forked session".to_owned());
                refresh_after_session_change(s);
                changed = true;
            }
            Ok(Payload::SessionDeleted { session_id }) => {
                remove_session(s, &session_id);
                s.notice = Some("Session deleted".to_owned());
                refresh_after_session_change(s);
                if s.brainstorm.open {
                    brainstorm::request_brainstorm_refresh(s);
                }
                changed = true;
            }
            Ok(Payload::SessionArchiveUpdated {
                session_id,
                archived,
            }) => {
                apply_session_archived(s, &session_id, archived);
                s.notice = Some(
                    if archived {
                        "Session archived"
                    } else {
                        "Session unarchived"
                    }
                    .to_owned(),
                );
                changed = true;
            }
            Ok(Payload::SessionRenamed(session)) => {
                update_session_cache(s, &session);
                s.notice = Some("Session renamed".to_owned());
                refresh_after_session_change(s);
                changed = true;
            }
            Ok(Payload::SessionMovedToWorktree { worktree, session }) => {
                if let Some(session) = session {
                    update_session_cache(s, &session);
                }
                s.notice = Some(format!(
                    "Moved session to worktree {}",
                    worktree_label(&worktree)
                ));
                refresh_after_session_change(s);
                changed = true;
            }
            Ok(Payload::SessionInterrupted {
                session_id,
                interrupted,
                restored,
            }) => {
                if interrupted {
                    remove_running(s, &session_id);
                    s.notice = Some("Session interrupted".to_owned());
                } else {
                    s.notice = Some("Session was not running".to_owned());
                }
                if let Some(restored) = restored {
                    let message_id = restored
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let active = s.open_session.as_deref() == Some(session_id.as_str());
                    if active {
                        if let Some(message_id) = message_id.as_deref()
                            && let Some(index) = s
                                .messages
                                .iter()
                                .position(|message| message.id == message_id)
                        {
                            s.messages.truncate(index);
                            s.sync_read_images();
                            ensure_focused_target_valid(s);
                        }
                        if let Some(session) = s.session.as_mut()
                            && session.id == session_id
                        {
                            session.extra.remove("revert");
                        }
                        s.features.dismissed_revert_banner = None;
                    }
                    s.message_cache.remove(&session_id);
                    features::restore_prompt_payload_for_session(s, &session_id, &restored);
                    if active {
                        tx.focus("composer", true);
                        s.request(Request::Session(session_id.clone()));
                        s.request(Request::Messages(session_id.clone()));
                        s.request(Request::ContextUsage(session_id.clone()));
                    }
                    s.notice = Some("Prompt restored".to_owned());
                    refresh_after_session_change(s);
                }
                changed = true;
            }
            Ok(Payload::RevertStaged { session_id, revert }) => {
                s.features.dismissed_revert_banner = None;
                if s.open_session.as_deref() == Some(session_id.as_str())
                    && let Some(session) = s.session.as_mut()
                    && session.id == session_id
                {
                    if let Ok(value) = serde_json::to_value(&revert) {
                        session.extra.insert("revert".to_owned(), value);
                    }
                    apply_revert_boundary(s);
                    changed = true;
                }
                if s.open_session.as_deref() == Some(session_id.as_str()) {
                    s.notice = Some("Undo staged · /redo restores messages".to_owned());
                    s.enqueue(Request::Session(session_id.clone()));
                    s.enqueue(Request::Messages(session_id.clone()));
                    s.enqueue(Request::ContextUsage(session_id));
                }
                refresh_after_session_change(s);
            }
            Ok(Payload::RevertCleared { session_id }) => {
                s.features.dismissed_revert_banner = None;
                if s.open_session.as_deref() == Some(session_id.as_str()) {
                    if let Some(session) = s.session.as_mut()
                        && session.id == session_id
                    {
                        session.extra.remove("revert");
                    }
                    s.notice = Some("Redo applied".to_owned());
                    s.enqueue(Request::Session(session_id.clone()));
                    s.enqueue(Request::Messages(session_id.clone()));
                    s.enqueue(Request::ContextUsage(session_id));
                    changed = true;
                }
                refresh_after_session_change(s);
            }
            Ok(Payload::SessionCompacted { session_id }) => {
                if s.open_session.as_deref() == Some(session_id.as_str()) {
                    s.notice = Some("Compaction queued".to_owned());
                    s.enqueue(Request::Session(session_id.clone()));
                    s.enqueue(Request::Messages(session_id.clone()));
                    s.enqueue(Request::ContextUsage(session_id));
                    changed = true;
                }
                refresh_after_session_change(s);
            }
            Ok(Payload::SessionExported { session_id, path }) => {
                if s.open_session.as_deref() == Some(session_id.as_str())
                    || s.open_session.is_none()
                {
                    s.notice = Some(format!("Exported to {path}"));
                    changed = true;
                }
            }
            Ok(Payload::SessionStats { stats }) => {
                s.stats = Some(stats);
                s.stats_loading = false;
                s.stats_error = None;
                changed = true;
            }
            Ok(Payload::UsageLimits { limits }) => {
                s.usage_limits = limits;
                s.usage_limits_loading = false;
                s.usage_limits_error = None;
                changed = true;
            }
            Ok(Payload::McpServers { servers }) => {
                s.mcp_servers = Some(servers);
                s.mcps_loading = false;
                s.mcps_error = None;
                changed = true;
            }
            Ok(Payload::SessionInbox { session_id, items }) => {
                features::handle_inbox_payload(s, session_id, items);
                changed = true;
            }
            Ok(Payload::InboxUpdated { session_id }) => {
                features::request_session_inbox(s, &session_id);
                changed = true;
            }
            Ok(Payload::Permissions {
                session_id,
                requests,
            }) => {
                features::handle_permissions(s, session_id, requests);
                changed = true;
            }
            Ok(Payload::Forms { session_id, forms }) => {
                features::handle_forms(s, session_id, forms);
                changed = true;
            }
            Ok(Payload::PermissionReplied {
                session_id,
                request_id,
            }) => {
                changed |= features::on_permission_payload(s, &session_id, &request_id);
            }
            Ok(Payload::FormReplied {
                session_id,
                form_id,
            }) => {
                changed |= features::on_form_payload(s, &session_id, &form_id);
            }
            Ok(Payload::SessionDiff { session_id, files }) => {
                changed |= review::handle_session_diff(s, session_id, files);
            }
            Ok(Payload::VcsDiff { directory, files }) => {
                changed |= review::handle_vcs_diff(s, directory, files);
            }
            Ok(Payload::FsDirectory {
                directory,
                path,
                entries,
            }) => {
                changed |= files::handle_directory(s, directory, path, entries);
            }
            Ok(Payload::FsFile {
                directory,
                path,
                bytes,
            }) => {
                changed |= files::handle_file(s, directory, path, bytes);
            }
            Ok(Payload::SearchSessions(sessions)) => {
                changed |= search::handle_sessions(s, sessions);
            }
            Ok(Payload::FilesFound { query, entries }) => {
                changed |= search::handle_files(s, query, entries);
            }
            Ok(Payload::AttachmentReady {
                name,
                uri,
                is_image,
            }) => {
                let session = match &cmd.request {
                    Request::ReadAttachment { session, .. } => session.as_deref(),
                    _ => None,
                };
                if finish_attachment_loading(s, session) {
                    changed = true;
                }
                if add_attachment_for_session(
                    s,
                    session,
                    ComposerAttachment {
                        file: PromptFileAttachment {
                            uri,
                            name: Some(name),
                            mention: None,
                        },
                        is_image,
                    },
                ) {
                    changed = true;
                }
            }
            Ok(Payload::MarkdownImage {
                session_id,
                directory,
                src,
                bytes,
            }) => {
                let key = markdown_image_key(&directory, &src);
                let current_directory = s
                    .session
                    .as_ref()
                    .map(|session| session.location.directory.as_str());
                if s.open_session.as_deref() == Some(session_id.as_str())
                    && current_directory == Some(directory.as_str())
                    && s.markdown_image_keys
                        .get(&src)
                        .is_some_and(|current| *current == key)
                    && s.insert_markdown_image(key, &src, bytes)
                {
                    changed = true;
                }
            }
            Ok(Payload::FileReady { path, mime }) => {
                open_local_file(s, tx, &path, &mime);
                changed = true;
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
                Request::OlderMessages {
                    session,
                    cursor,
                    attempt,
                } => {
                    const MAX_MESSAGE_PAGE_RETRIES: u8 = 2;
                    if s.open_session.as_deref() == Some(session.as_str())
                        && s.messages_cursor.as_deref() == Some(cursor.as_str())
                        && *attempt < MAX_MESSAGE_PAGE_RETRIES
                    {
                        s.enqueue(Request::OlderMessages {
                            session: session.clone(),
                            cursor: cursor.clone(),
                            attempt: attempt + 1,
                        });
                    } else if s.open_session.as_deref() == Some(session.as_str())
                        && s.messages_cursor.as_deref() == Some(cursor.as_str())
                        && s.error.as_deref() != Some(error.as_str())
                    {
                        s.error = Some(error.clone());
                        changed = true;
                    }
                }
                Request::ContextUsage(_)
                | Request::ViewSession { .. }
                | Request::Message { .. }
                | Request::ReadMarkdownImage { .. } => {}
                Request::OpenReference { target } => {
                    s.notice = Some(format!("Could not open {}: {error}", target.display_name()));
                    changed = true;
                }
                Request::SessionStats { .. } => {
                    s.stats_loading = false;
                    if s.stats_error.as_deref() != Some(error.as_str()) {
                        s.stats_error = Some(error.clone());
                        changed = true;
                    }
                }
                Request::UsageLimits { .. } => {
                    s.usage_limits_loading = false;
                    if s.usage_limits_error.as_deref() != Some(error.as_str()) {
                        s.usage_limits_error = Some(error.clone());
                        changed = true;
                    }
                }
                Request::McpServers { .. } => {
                    s.mcps_loading = false;
                    if s.mcps_error.as_deref() != Some(error.as_str()) {
                        s.mcps_error = Some(error.clone());
                        changed = true;
                    }
                }
                Request::ExportSession { .. } => {
                    s.notice = Some(format!("Export failed: {error}"));
                    changed = true;
                }
                Request::ReadAttachment { session, .. } => {
                    finish_attachment_loading(s, session.as_deref());
                    s.notice = Some(error.clone());
                    changed = true;
                }
                Request::ListDirectory { path } => {
                    if s.project_create_open
                        && s.project_create_loading_path.as_deref() == Some(path.as_str())
                    {
                        s.project_create_loading_path = None;
                        s.project_create_path =
                            TextEdit::new(s.project_create_browse_path.clone());
                        if s.project_create_error.as_deref() != Some(error.as_str()) {
                            s.project_create_error = Some(error.clone());
                        }
                        changed = true;
                    }
                }
                Request::SessionInbox { .. } => {
                    s.features.inbox_loading = false;
                    changed = true;
                }
                Request::ReplyForm { session, form, .. } => {
                    if s.open_session.as_deref() == Some(session.as_str())
                        && let Some(draft) = s.features.form_drafts.get_mut(form)
                    {
                        draft.error = Some(error.clone());
                        changed = true;
                    } else {
                        s.notice = Some(error.clone());
                        changed = true;
                    }
                }
                Request::CancelInboxItem { .. }
                | Request::UpdateInboxDelivery { .. }
                | Request::ReplyPermission { .. }
                | Request::CancelForm { .. } => {
                    s.notice = Some(error.clone());
                    changed = true;
                }
                Request::SessionPermissions { .. } | Request::SessionForms { .. } => {}
                Request::SessionDiff { .. } | Request::VcsDiff { .. } => {
                    changed |= review::handle_error(s, error.clone());
                }
                Request::FsList { path, .. } => {
                    changed |= files::handle_dir_error(s, path.clone(), error.clone());
                }
                Request::FsRead { path, .. } => {
                    changed |= files::handle_file_error(s, path.clone(), error.clone());
                }
                Request::SearchSessions => {
                    changed |= search::handle_error(s, error.clone());
                }
                Request::FindFiles { .. } => {
                    changed |= search::handle_files_error(s, error.clone());
                }
                Request::CreateProject { .. } => {
                    if s.project_create_open
                        && s.project_create_error.as_deref() != Some(error.as_str())
                    {
                        s.project_create_error = Some(error.clone());
                    }
                    s.notice = Some(format!("Project creation failed: {error}"));
                    changed = true;
                }
                Request::CreateWorktree { .. } => {
                    s.worktree_create_error = Some(error.clone());
                    s.notice = Some(format!("Worktree creation failed: {error}"));
                    changed = true;
                }
                Request::RemoveWorktree { .. } => {
                    s.worktree_remove_error = Some(error.clone());
                    s.notice = Some(format!("Worktree removal failed: {error}"));
                    changed = true;
                }
                Request::BrainstormSessions => {
                    s.brainstorm.loading = false;
                    if s.brainstorm.error.as_deref() != Some(error.as_str()) {
                        s.brainstorm.error = Some(error.clone());
                        changed = true;
                    }
                }
                Request::ForkSession { .. } => {
                    s.notice = Some(error.clone());
                    changed = true;
                }
                Request::MergeWorktree { .. } => {
                    s.notice = Some(error.clone());
                    refresh_after_session_change(s);
                    changed = true;
                }
                Request::DeleteSession { .. } => {
                    s.notice = Some(format!("Delete failed: {error}"));
                    changed = true;
                }
                Request::SetSessionArchived { .. } => {
                    s.notice = Some(format!("Archive failed: {error}"));
                    changed = true;
                }
                Request::MoveSessionToWorktree { .. } => {
                    s.notice = Some(format!("Move to worktree failed: {error}"));
                    changed = true;
                }
                Request::InterruptSession { .. } => {
                    s.notice = Some(format!("Interrupt failed: {error}"));
                    changed = true;
                }
                Request::Prompt { session, input } => {
                    features::push_outbox_prompt(s, session.clone(), input.clone(), error.clone());
                    changed = true;
                }
                Request::Command { session, input } => {
                    features::push_outbox_command(s, session.clone(), input.clone(), error.clone());
                    changed = true;
                }
                Request::RevertThenPrompt { session, input } => {
                    features::push_outbox_prompt(s, session.clone(), input.clone(), error.clone());
                    changed = true;
                }
                Request::RevertThenCommand { session, input } => {
                    features::push_outbox_command(s, session.clone(), input.clone(), error.clone());
                    changed = true;
                }
                Request::CreateSession { .. }
                | Request::RenameSession { .. }
                | Request::StageRevert { .. }
                | Request::ClearRevert { .. }
                | Request::CompactSession { .. } => {
                    s.notice = Some(error.clone());
                    changed = true;
                }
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
    if is_syncing(s) != was_syncing {
        changed = true;
    }

    if process_event_messages(s) {
        changed = true;
    }

    if sync_autocomplete(s) {
        changed = true;
    }
    if sync_session_options(s) {
        changed = true;
    }

    changed
}

fn reset_shortcut_state(s: &mut State) {
    s.compiled_shortcuts = compile_shortcuts(&s.settings.shortcuts);
    s.shortcut_capture = None;
    clear_chord_pending(s);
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

fn open_settings(s: &mut State) {
    s.mobile_drawer_open = false;
    s.show_settings = true;
    clear_chord_pending(s);
    if panels::placement(s, features::SidePanel::Media) == panels::PanelPlacement::Overlay {
        panels::close_panel(s, features::SidePanel::Media);
    }
    s.autocomplete.close_popup();
    s.session_options.close_popup();
    s.attachment_menu_open = false;
    clear_inspect(s);
    s.focused_target = None;
    reset_shortcut_state(s);
    s.pickers.theme.close();
    s.ensure_font_options();
    s.theme_files = discover_theme_files();
}

fn apply_settings_changes(s: &mut State, tx: &mut Tx) {
    s.settings.dark = s.resolved_dark();
    s.styles = Styles::from_settings(&s.settings);
    let (app_themes, theme_error) = load_app_themes(&s.settings);
    s.app_themes = app_themes;
    s.compiled_shortcuts = compile_shortcuts(&s.settings.shortcuts);
    let save_error = save_settings(&s.settings).err();
    s.settings_error = theme_error.or(save_error);
    apply_font_families(&s.settings, tx);
    tx.set_color_scheme(s.settings.theme_mode.color_scheme());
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
    reset_shortcut_state(s);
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

fn save_composer_buffer(s: &mut State, session_id: &str) {
    let buffer = ComposerBuffer {
        edit: std::mem::take(&mut s.composer),
        mentions: std::mem::take(&mut s.composer_mentions),
        files: std::mem::take(&mut s.composer_files),
        comments: std::mem::take(&mut s.features.comments),
        loading: std::mem::take(&mut s.attachment_loading),
    };
    if buffer.is_empty() {
        s.composer_buffers.remove(session_id);
    } else {
        s.composer_buffers.insert(session_id.to_owned(), buffer);
    }
}

fn load_composer_buffer(s: &mut State, session_id: &str) {
    let buffer = s.composer_buffers.remove(session_id).unwrap_or_default();
    s.composer = buffer.edit;
    s.composer_mentions = buffer.mentions;
    s.composer_files = buffer.files;
    s.features.comments = buffer.comments;
    s.attachment_loading = buffer.loading;
}

fn share_draft_pending(s: &State) -> bool {
    !s.share.texts.is_empty() || !s.share.attachments.is_empty() || s.share.loading > 0
}

fn open_session(s: &mut State, session_id: String) {
    let carry_share = share_draft_pending(s);
    let open_directory = cached_session(s, &session_id)
        .map(|session| session.location.directory.clone())
        .or_else(|| current_session_directory(s));
    let previous = s.open_session.take();
    if let Some(previous) = &previous {
        if !s.messages.is_empty() {
            s.message_cache.insert(
                previous.clone(),
                CachedMessages {
                    messages: std::mem::take(&mut s.messages),
                    cursor: s.messages_cursor.take(),
                },
            );
        }
        if !carry_share {
            save_composer_buffer(s, previous);
        }
    }
    if previous.is_none() || carry_share {
        // Keep the active composer for the new target (share intake or a brand-new session).
        s.composer_buffers.remove(&session_id);
    } else {
        load_composer_buffer(s, &session_id);
    }
    s.mobile_drawer_open = false;
    s.show_settings = false;
    brainstorm::close_brainstorm(s);
    s.autocomplete.close_popup();
    s.session_options.close_popup();
    s.attachment_menu_open = false;
    s.autocomplete.dismissed = None;
    s.autocomplete.last_text = s.composer.text.clone();
    s.autocomplete.last_focus = s.composer.focus;
    s.autocomplete.last_directory = None;
    close_session_dialogs(s);
    s.notice = None;
    s.open_session = Some(session_id.clone());
    s.session = None;
    s.messages.clear();
    s.messages_cursor = None;
    if let Some(cached) = s.message_cache.remove(&session_id) {
        s.messages = cached.messages;
        s.messages_cursor = cached.cursor;
    }
    s.context_usage = None;
    s.read_images.clear();
    s.markdown_image_keys.clear();
    s.markdown_image_requested.clear();
    s.image_overlay = None;
    if panels::placement(s, features::SidePanel::Media) != panels::PanelPlacement::Tab {
        panels::close_panel(s, features::SidePanel::Media);
    }
    clear_inspect(s);
    s.focused_target = None;
    if !s.messages.is_empty() {
        s.sync_read_images();
    }
    features::on_session_opened(s, &session_id, open_directory);
    s.request(Request::Session(session_id.clone()));
    s.request(Request::Messages(session_id.clone()));
    s.request(Request::ContextUsage(session_id.clone()));
    features::request_session_inbox(s, &session_id);
    features::request_session_prompts(s, &session_id);
}

fn toggle_project(s: &mut State, project_id: String) {
    if s.expanded_projects.remove(&project_id) {
        // Keep loaded sessions cached so project status markers stay available while collapsed.
    } else {
        s.expanded_projects.insert(project_id.clone());
        s.request_project_sessions(&project_id);
        s.request_project_worktrees(&project_id);
    }
}

fn close_session_dialogs(s: &mut State) {
    search::close_search(s);
    s.command_palette_open = false;
    s.command_palette_selected = 0;
    s.command_palette_search = TextEdit::default();
    s.session_menu_open = false;
    s.fork_dialog_open = false;
    s.fork_dialog_session = None;
    s.fork_dialog_messages.clear();
    for kind in features::SidePanel::ALL {
        if panels::is_open(s, kind)
            && panels::placement(s, kind) == panels::PanelPlacement::Overlay
        {
            panels::close_panel(s, kind);
        }
    }
    s.rename_open = false;
    s.rename_target = None;
    s.show_stats = false;
    s.show_usage_limits = false;
    s.show_mcps = false;
    s.show_pair = false;
    close_project_create_dialog(s);
    s.worktree_create_open = false;
    s.worktree_create_error = None;
    s.worktree_remove_open = false;
    s.worktree_remove_project = None;
    s.worktree_remove_directory = None;
    s.worktree_remove_force = false;
    s.worktree_remove_error = None;
    s.show_servers = false;
    s.server_form_open = false;
    s.server_form_editing = None;
    s.mobile_connect_error = None;
    s.share.target_open = false;
}

fn session_modal_open(s: &State) -> bool {
    s.features.search.open
        || s.command_palette_open
        || s.session_menu_open
        || s.fork_dialog_open
        || features::SidePanel::ALL.iter().any(|kind| {
            panels::is_open(s, *kind)
                && panels::placement(s, *kind) == panels::PanelPlacement::Overlay
        })
        || s.rename_open
        || s.show_stats
        || s.show_usage_limits
        || s.show_mcps
        || s.show_pair
        || s.show_servers
        || s.share.target_open
}

fn project_dialog_open(s: &State) -> bool {
    s.project_create_open || s.worktree_create_open || s.worktree_remove_open
}

fn current_session_directory(s: &State) -> Option<String> {
    s.session
        .as_ref()
        .map(|session| session.location.directory.clone())
}

fn project_matches(project: &Project, arg: &str) -> bool {
    let arg = arg.trim();
    !arg.is_empty()
        && (project.id == arg
            || project.canonical == arg
            || project
                .name
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(arg))
            || project_label(project).eq_ignore_ascii_case(arg))
}

fn find_project_by_arg(s: &State, arg: &str) -> Option<Project> {
    s.projects
        .iter()
        .find(|project| project_matches(project, arg))
        .cloned()
}

fn new_session(s: &mut State, arg: &str) {
    s.features.pending_draft = true;
    let arg = arg.trim();
    let directory = if arg.is_empty() {
        current_session_directory(s).or_else(|| {
            ordered_projects(s)
                .first()
                .map(|project| project.canonical.clone())
        })
    } else if let Some(project) = find_project_by_arg(s, arg) {
        Some(project.canonical)
    } else {
        let base = current_session_directory(s);
        let expanded = expand_tilde(arg);
        let path = PathBuf::from(&expanded);
        if path.is_absolute() {
            Some(expanded)
        } else if let Some(base) = base {
            Some(Path::new(&base).join(path).display().to_string())
        } else {
            Some(expanded)
        }
    };
    let Some(directory) = directory else {
        s.notice = Some("No project or directory available for a new session".to_owned());
        return;
    };
    s.notice = Some("Creating session…".to_owned());
    s.enqueue(Request::CreateSession {
        directory: Some(directory),
    });
}

fn fork_session(s: &mut State, session_id: String, before: Option<String>) {
    if s.pending.values().any(|request| {
        matches!(request, Request::ForkSession { session, .. } if session == &session_id)
    }) {
        return;
    }
    s.notice = Some("Forking session…".to_owned());
    s.enqueue(Request::ForkSession {
        session: session_id,
        before,
    });
}

fn fork_current_session(s: &mut State, before: Option<String>) {
    let Some(session_id) = s.open_session.clone() else {
        return;
    };
    fork_session(s, session_id, before);
}

fn focused_target_message_id(s: &State) -> Option<String> {
    let target = s.focused_target.as_deref()?;
    let target = target.split("/step-").next().unwrap_or(target);
    for descriptor in conversation_descriptors(&s.messages) {
        if descriptor.key != target {
            continue;
        }
        let message_index = match &descriptor.kind {
            ConversationRowKind::User { message }
            | ConversationRowKind::AssistantText { message, .. }
            | ConversationRowKind::AssistantOther { message, .. }
            | ConversationRowKind::Step { message, .. }
            | ConversationRowKind::Synthetic { message }
            | ConversationRowKind::Subagent { message }
            | ConversationRowKind::System { message }
            | ConversationRowKind::Skill { message }
            | ConversationRowKind::Shell { message }
            | ConversationRowKind::AgentSwitched { message }
            | ConversationRowKind::ModelSwitched { message }
            | ConversationRowKind::LocationSwitched { message }
            | ConversationRowKind::Compaction { message }
            | ConversationRowKind::Idle { message }
            | ConversationRowKind::Other { message } => Some(*message),
            ConversationRowKind::Group { parts, .. } => parts.first().map(|part| part.message),
            ConversationRowKind::Images { .. } => None,
        };
        return message_index
            .and_then(|index| s.messages.get(index).map(|message| message.id.clone()));
    }
    None
}

fn fork_focused_or_session(s: &mut State) {
    let before = focused_target_message_id(s);
    fork_current_session(s, before);
}

fn open_fork_dialog(s: &mut State) {
    let target = s.open_session.clone();
    open_fork_dialog_for(s, target);
}

pub(crate) fn open_fork_dialog_for(s: &mut State, session_id: Option<String>) {
    close_session_dialogs(s);
    s.fork_dialog_open = true;
    s.fork_dialog_session = session_id.clone();
    let Some(session_id) = session_id else {
        return;
    };
    if s.open_session.as_deref() == Some(session_id.as_str()) {
        return;
    }
    if let Some(cached) = s.message_cache.get(&session_id) {
        s.fork_dialog_messages = cached.messages.clone();
        return;
    }
    s.request(Request::Messages(session_id));
}

fn last_user_message_id(s: &State) -> Option<String> {
    s.messages
        .iter()
        .rev()
        .find(|message| {
            message.kind == MessageKind::User
                && message
                    .text
                    .as_deref()
                    .is_some_and(|text| !text.trim().is_empty())
        })
        .map(|message| message.id.clone())
}

fn stage_undo(s: &mut State) {
    let Some(session) = s.open_session.clone() else {
        return;
    };
    let Some(message) = last_user_message_id(s) else {
        s.notice = Some("Nothing to undo".to_owned());
        return;
    };
    s.notice = Some("Staging undo…".to_owned());
    s.enqueue(Request::StageRevert { session, message });
}

fn clear_redo(s: &mut State) {
    let Some(session) = s.open_session.clone() else {
        return;
    };
    if session_revert_message_id(s).is_none() {
        s.notice = Some("Nothing to redo".to_owned());
        return;
    }
    s.notice = Some("Applying redo…".to_owned());
    s.enqueue(Request::ClearRevert { session });
}

fn compact_current(s: &mut State) {
    let Some(session) = s.open_session.clone() else {
        return;
    };
    s.notice = Some("Queueing compaction…".to_owned());
    s.enqueue(Request::CompactSession { session });
}

fn rename_current_session(s: &mut State, title: &str) {
    let Some(session) = s.open_session.clone() else {
        return;
    };
    let title = title.trim().to_owned();
    if title.is_empty() {
        s.notice = Some("Session title is required".to_owned());
        return;
    }
    s.notice = Some("Renaming session…".to_owned());
    s.enqueue(Request::RenameSession { session, title });
}

fn open_rename_dialog_for(s: &mut State, tx: &mut Tx, session_id: String, title: String) {
    close_session_dialogs(s);
    s.mobile_drawer_open = false;
    let end = title.len();
    s.rename_edit = TextEdit::new(title);
    s.rename_edit.set_caret(end);
    s.rename_target = Some(session_id);
    s.rename_open = true;
    tx.focus_when_shown("session-rename-input", false);
}

fn open_rename_dialog(s: &mut State, tx: &mut Tx) {
    let Some(session_id) = s.open_session.clone() else {
        return;
    };
    let title = s
        .session
        .as_ref()
        .and_then(|session| session.title.clone())
        .unwrap_or_default();
    open_rename_dialog_for(s, tx, session_id, title);
}

fn confirm_rename(s: &mut State, _tx: &mut Tx) {
    let title = s.rename_edit.text.trim().to_owned();
    if title.is_empty() {
        s.notice = Some("Session title is required".to_owned());
        return;
    }
    let Some(session) = s.rename_target.clone().or_else(|| s.open_session.clone()) else {
        return;
    };
    s.rename_open = false;
    s.rename_target = None;
    s.notice = Some("Renaming session…".to_owned());
    s.enqueue(Request::RenameSession { session, title });
}

fn export_current(s: &mut State, path: Option<&str>) {
    let Some(session) = s.open_session.clone() else {
        return;
    };
    let path = path
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(str::to_owned);
    s.notice = Some("Exporting session…".to_owned());
    s.enqueue(Request::ExportSession { session, path });
}

fn open_find_dialog(s: &mut State, query: &str, tx: &mut Tx) {
    close_session_dialogs(s);
    let query = query.trim().to_owned();
    let end = query.len();
    s.find_edit = TextEdit::new(query);
    s.find_edit.set_caret(end);
    panels::open_panel_default(s, features::SidePanel::Find);
    tx.focus_when_shown("session-find-input", false);
}

fn open_timeline(s: &mut State) {
    close_session_dialogs(s);
    panels::open_panel_default(s, features::SidePanel::Timeline);
}

fn open_session_menu(s: &mut State) {
    close_session_dialogs(s);
    s.session_menu_open = true;
}

fn open_stats(s: &mut State, arg: &str) {
    let arg = arg.trim();
    let project = if arg.is_empty() {
        s.session.as_ref().map(|session| session.project_id.clone())
    } else if arg.eq_ignore_ascii_case("all") {
        None
    } else if let Some(project) = find_project_by_arg(s, arg) {
        Some(project.id)
    } else {
        s.notice = Some(format!("Unknown project: {arg}"));
        return;
    };
    close_session_dialogs(s);
    s.show_stats = true;
    s.stats = None;
    s.stats_error = None;
    s.stats_loading = true;
    s.stats_scope = project.clone();
    s.enqueue(Request::SessionStats { project });
}

fn open_usage_limits(s: &mut State) {
    close_session_dialogs(s);
    s.show_usage_limits = true;
    s.usage_limits = None;
    s.usage_limits_error = None;
    s.usage_limits_loading = true;
    let directory = current_session_directory(s);
    s.enqueue(Request::UsageLimits { directory });
}

fn open_mcps(s: &mut State) {
    close_session_dialogs(s);
    s.show_mcps = true;
    s.mcp_servers = None;
    s.mcps_error = None;
    s.mcps_loading = true;
    let directory = current_session_directory(s);
    s.enqueue(Request::McpServers { directory });
}

fn execute_builtin_command(s: &mut State, name: &str, args: &str, tx: &mut Tx) {
    match name {
        "fork" => {
            let arg = args.trim();
            if arg.is_empty() {
                open_fork_dialog(s);
            } else {
                fork_current_session(s, Some(arg.to_owned()));
            }
        }
        "new" => new_session(s, args),
        "undo" => stage_undo(s),
        "redo" => clear_redo(s),
        "timeline" => open_timeline(s),
        "stats" => open_stats(s, args),
        "rename" => {
            if args.trim().is_empty() {
                open_rename_dialog(s, tx);
            } else {
                rename_current_session(s, args);
            }
        }
        "compact" => compact_current(s),
        "export" => export_current(s, (!args.trim().is_empty()).then_some(args)),
        "find" => open_find_dialog(s, args, tx),
        "mcps" => open_mcps(s),
        "brainstorm" => brainstorm::open_brainstorm(s),
        _ => {}
    }
}

fn send_prompt(s: &mut State, tx: &mut Tx) {
    let Some(session_id) = s.open_session.clone() else {
        return;
    };
    let raw = s.composer.text.clone();
    let trimmed = raw.trim();
    if trimmed.is_empty() && s.composer_files.is_empty() {
        return;
    }
    let trim_start = raw.len() - raw.trim_start().len();
    let trim_end = trim_start + trimmed.len();
    let mut attachments = composer_attachments(&s.composer_mentions, &raw, trim_start, trim_end);
    for attachment in &s.composer_files {
        if !attachments
            .files
            .iter()
            .any(|existing| existing.uri == attachment.file.uri)
        {
            attachments.files.push(attachment.file.clone());
        }
    }
    let slash = parse_slash_head(trimmed);
    if let Some((name, arguments)) = slash.clone()
        && builtin_command(&name).is_some()
    {
        s.composer.clear();
        s.composer_mentions.clear();
        s.composer_files.clear();
        s.composer_buffers.remove(&session_id);
        share::clear_after_send(s);
        s.attachment_menu_open = false;
        s.autocomplete.last_text = s.composer.text.clone();
        s.autocomplete.last_focus = s.composer.focus;
        s.autocomplete.close_popup();
        s.autocomplete.dismissed = None;
        execute_builtin_command(s, &name, arguments.trim(), tx);
        return;
    }
    let command = slash.filter(|(name, _)| {
        let directory = composer_directory(s);
        let key = directory_key(&directory);
        s.autocomplete.catalog_key.as_deref() == Some(key.as_str())
            && s.autocomplete
                .commands
                .iter()
                .any(|command| command.name == *name)
    });
    let pending_comments = if command.is_none() {
        std::mem::take(&mut s.features.comments)
    } else {
        Vec::new()
    };
    let metadata = (!pending_comments.is_empty()).then(|| {
        serde_json::json!({
            "displayText": trimmed,
            "comments": pending_comments
                .iter()
                .map(quote::PendingComment::json)
                .collect::<Vec<_>>(),
        })
    });
    let text = if pending_comments.is_empty() {
        trimmed.to_owned()
    } else {
        quote::model_text(trimmed, &pending_comments)
    };
    s.composer.clear();
    s.composer_mentions.clear();
    s.composer_files.clear();
    s.composer_buffers.remove(&session_id);
    share::clear_after_send(s);
    s.attachment_menu_open = false;
    s.autocomplete.last_text = s.composer.text.clone();
    s.autocomplete.last_focus = s.composer.focus;
    s.autocomplete.close_popup();
    s.autocomplete.dismissed = None;
    let commit_revert = session_revert_message_id(s).is_some();
    if let Some((name, arguments)) = command {
        let input = SessionCommandInput {
            name,
            text: arguments,
            files: attachments.files,
            agents: attachments.agents,
            skills: attachments.skills,
        };
        if commit_revert {
            s.enqueue(Request::RevertThenCommand {
                session: session_id,
                input,
            });
        } else {
            s.enqueue(Request::Command {
                session: session_id,
                input,
            });
        }
    } else {
        let input = SessionPromptInput {
            text,
            files: attachments.files,
            agents: attachments.agents,
            skills: attachments.skills,
            delivery: (s.features.composer_delivery == InboxDelivery::Queue)
                .then_some(InboxDelivery::Queue),
            metadata,
        };
        if commit_revert {
            s.enqueue(Request::RevertThenPrompt {
                session: session_id,
                input,
            });
        } else {
            s.enqueue(Request::Prompt {
                session: session_id,
                input,
            });
        }
        features::on_session_prompt_sent(s);
    }
}

fn heading(label: &str, l: Look) -> El {
    let t = l.theme.t;
    row()
        .min_h(28.0)
        .px(10.0)
        .center_y()
        .child(
            text(label)
                .text_case(TextCase::Uppercase)
                .font(l.styles.ui_section.tracking(0.5))
                .color(t.text_secondary),
        )
}

fn session_tree_layout(
    sessions: &[&Session],
    collapsed: &HashSet<String>,
) -> (Vec<(usize, usize)>, Vec<bool>) {
    fn visit(
        index: usize,
        depth: usize,
        visible: bool,
        children: &HashMap<usize, Vec<usize>>,
        sessions: &[&Session],
        collapsed: &HashSet<String>,
        visited: &mut HashSet<usize>,
        order: &mut Vec<(usize, usize)>,
    ) {
        if !visited.insert(index) {
            return;
        }
        if visible {
            order.push((index, depth));
        }
        let children_visible = visible && !collapsed.contains(&sessions[index].id);
        if let Some(kids) = children.get(&index) {
            for &child in kids {
                visit(
                    child,
                    depth + 1,
                    children_visible,
                    children,
                    sessions,
                    collapsed,
                    visited,
                    order,
                );
            }
        }
    }

    let by_id: HashMap<&str, usize> = sessions
        .iter()
        .enumerate()
        .map(|(index, session)| (session.id.as_str(), index))
        .collect();
    let mut children: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut has_children = vec![false; sessions.len()];
    let mut roots = Vec::new();
    for (index, session) in sessions.iter().enumerate() {
        let parent = session
            .parent_id
            .as_deref()
            .and_then(|parent_id| by_id.get(parent_id).copied())
            .filter(|&parent| parent != index);
        if let Some(parent) = parent {
            children.entry(parent).or_default().push(index);
            has_children[parent] = true;
        } else {
            roots.push(index);
        }
    }
    let mut visited = HashSet::new();
    let mut order = Vec::with_capacity(sessions.len());
    for root in roots {
        visit(
            root,
            0,
            true,
            &children,
            sessions,
            collapsed,
            &mut visited,
            &mut order,
        );
    }
    // Defensive: cyclic parent links still render once as roots.
    for index in 0..sessions.len() {
        visit(
            index,
            0,
            true,
            &children,
            sessions,
            collapsed,
            &mut visited,
            &mut order,
        );
    }
    (order, has_children)
}

fn toggle_collapsed_session(s: &mut State, session_id: &str) {
    if !s.collapsed_session_children.remove(session_id) {
        s.collapsed_session_children.insert(session_id.to_owned());
    }
}

fn toggle_collapsed_worktree(s: &mut State, directory: &str) {
    if !s.collapsed_worktree_sessions.remove(directory) {
        s.collapsed_worktree_sessions.insert(directory.to_owned());
    }
}

fn fold_button(key: String, expanded: bool, label: String, l: Look) -> El {
    let t = l.theme.t;
    el().key(key)
        .role("button")
        .label(label)
        .size(18.0, 22.0)
        .center()
        .radius(4.0)
        .hover(t.hover)
        .press(t.press)
        .focusable(true)
        .child(
            text(if expanded { "▾" } else { "▸" })
                .font(l.styles.ui_label)
                .color(t.text_secondary),
        )
}

fn fold_spacer() -> El {
    el().size(18.0, 22.0).a11y_hidden()
}

fn running_sessions(s: &State, running: &[Session], collapsed: &HashSet<String>, l: Look) -> El {
    let t = l.theme.t;
    let mut root = col().key("running-sessions").pt(12.0);
    root = root.child(heading("Running", l).key("running-heading"));
    if running.is_empty() {
        root = root.child(note("No running sessions", l).key("running-empty"));
    }
    let sessions: Vec<&Session> = running.iter().collect();
    let (order, has_children) = session_tree_layout(&sessions, collapsed);
    for (index, depth) in order {
        let session = sessions[index];
        let label = session.title.clone().unwrap_or_else(|| session.id.clone());
        let id = session.id.clone();
        let toggle_id = session.id.clone();
        let menu_id = session.id.clone();
        let menu_title = session.title.clone().unwrap_or_default();
        let menu_archived = session_is_archived(session);
        let menu_pinned = tabs::is_pinned(s, &session.id);
        let menu_hidden = tabs::is_hidden(s, &session.id);
        let row_key = format!("session-{}", session.id);
        let expanded = !collapsed.contains(&session.id);
        let mut row_el = row()
            .key(row_key.clone())
            .min_h(32.0)
            .px(10.0)
            .gap(4.0)
            .center_y()
            .radius(6.0);
        if has_children[index] {
            row_el = row_el.child(
                fold_button(
                    format!("{row_key}-toggle"),
                    expanded,
                    "Toggle subagent sessions".to_owned(),
                    l,
                )
                .on_press(move |s: &mut State| toggle_collapsed_session(s, &toggle_id)),
            );
        } else {
            row_el = row_el.child(fold_spacer());
        }
        let mut row_el = row_el
            .child(
                text(label)
                    .font(l.styles.ui_body)
                    .color(t.text)
                    .grow(1.0)
                    .min_w(0.0)
                    .max_lines(1),
            )
            .on_press(move |s: &mut State| open_session(s, id.clone()))
            .on_secondary_press(move |_s: &mut State, press: PointerPress, tx: &mut Tx| {
                open_session_context_menu(
                    tx,
                    menu_id.clone(),
                    menu_title.clone(),
                    menu_archived,
                    menu_pinned,
                    menu_hidden,
                    press,
                );
            });
        if depth > 0 {
            row_el = row_el.ml(depth as f32 * 24.0);
        }
        root = root.child(row_el);
    }
    root
}

fn catch_up_sessions(s: &State, l: Look) -> El {
    let t = l.theme.t;
    let mut root = col().key("catch-up-sessions").pt(12.0);
    root = root.child(heading("Catch up", l).key("catch-up-heading"));
    let is_running = |id: &str| s.running.iter().any(|session| session.id == id);
    let mut sessions: Vec<(&String, &SessionMeta)> = s
        .session_meta
        .iter()
        .filter(|(id, meta)| {
            meta.is_unread()
                && !meta.archived
                && !meta.is_subagent
                && !is_running(id)
                && !project_is_archived(s, &meta.project_id)
                && !tabs::is_hidden(s, id)
        })
        .collect();
    sessions.sort_by(|a, b| {
        b.1.idle
            .unwrap_or(f64::NEG_INFINITY)
            .total_cmp(&a.1.idle.unwrap_or(f64::NEG_INFINITY))
            .then_with(|| a.0.cmp(b.0))
    });
    if sessions.is_empty() {
        root = root.child(note("No unread sessions", l).key("catch-up-empty"));
    }
    for (id, meta) in sessions {
        let label = meta
            .title
            .clone()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| id.clone());
        let open_id = id.clone();
        let row_key = format!("catch-up-session-{id}");
        root = root.child(
            row()
                .key(row_key.clone())
                .min_h(32.0)
                .px(10.0)
                .gap(4.0)
                .center_y()
                .radius(6.0)
                .child(fold_spacer())
                .child(
                    text(label.clone())
                        .key(format!("{row_key}-label"))
                        .font(l.styles.ui_body)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .max_lines(1)
                        .text_decoration(
                            TextDecoration::underline(0..label.len()).color(l.theme.accent),
                        ),
                )
                .on_press(move |s: &mut State| open_session(s, open_id.clone())),
        );
    }
    root
}

fn session_is_unread(session: &Session) -> bool {
    session
        .time
        .idle
        .is_some_and(|idle| session.time.viewed.is_none_or(|viewed| viewed < idle))
}

fn rebuild_unread_projects(s: &mut State) -> bool {
    let unread: HashSet<String> = s
        .session_meta
        .values()
        .filter(|meta| meta.is_unread() && !meta.archived && !meta.is_subagent)
        .map(|meta| meta.project_id.clone())
        .collect();
    if s.unread_projects == unread {
        return false;
    }
    s.unread_projects = unread;
    true
}

fn remember_session_meta(s: &mut State, session: &Session) -> bool {
    let meta = SessionMeta {
        is_subagent: session.parent_id.is_some(),
        project_id: session.project_id.clone(),
        title: session.title.clone(),
        idle: session.time.idle,
        viewed: session.time.viewed,
        archived: session.time.archived.is_some(),
    };
    let mut changed = if s.session_meta.get(&session.id) == Some(&meta) {
        false
    } else {
        s.session_meta.insert(session.id.clone(), meta);
        true
    };
    if rebuild_unread_projects(s) {
        changed = true;
    }
    changed
}

fn mark_session_idle(s: &mut State, session_id: &str, idle: f64) -> bool {
    let mut changed = false;
    if patch_session(s, session_id, |session| {
        let mut updated = false;
        if session.time.idle != Some(idle) {
            session.time.idle = Some(idle);
            updated = true;
        }
        if session.time.updated < idle {
            session.time.updated = idle;
            updated = true;
        }
        updated
    }) {
        changed = true;
    }
    if let Some(meta) = s.session_meta.get_mut(session_id) {
        if meta.idle != Some(idle) {
            meta.idle = Some(idle);
            changed = true;
        }
    } else if let Some(session) = cached_session(s, session_id) {
        s.session_meta.insert(
            session_id.to_owned(),
            SessionMeta {
                is_subagent: session.parent_id.is_some(),
                project_id: session.project_id,
                title: session.title,
                idle: session.time.idle,
                viewed: session.time.viewed,
                archived: session.time.archived.is_some(),
            },
        );
        changed = true;
    } else {
        s.request(Request::Projects);
    }
    if rebuild_unread_projects(s) {
        changed = true;
    }
    changed
}

fn update_session_meta_viewed(s: &mut State, session_id: &str, idle: f64) -> bool {
    if let Some(meta) = s.session_meta.get_mut(session_id) {
        if meta.viewed.is_some_and(|viewed| viewed >= idle) {
            return false;
        }
        meta.viewed = Some(idle);
        return true;
    }
    let Some(session) = cached_session(s, session_id) else {
        return false;
    };
    let viewed = session
        .time
        .viewed
        .map_or(idle, |current| current.max(idle));
    s.session_meta.insert(
        session_id.to_owned(),
        SessionMeta {
            is_subagent: session.parent_id.is_some(),
            project_id: session.project_id,
            title: session.title.clone(),
            idle: session.time.idle,
            viewed: Some(viewed),
            archived: session.time.archived.is_some(),
        },
    );
    true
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
    for worktrees in s.project_worktrees.values_mut() {
        for worktree in worktrees {
            for item in &mut worktree.sessions {
                update(&mut item.session, &mut changed);
            }
        }
    }
    if update_session_meta_viewed(s, session_id, idle) {
        changed = true;
    }
    if rebuild_unread_projects(s) {
        changed = true;
    }
    changed
}

fn running_status_dot(l: Look) -> El {
    let size = 8.0;
    el().size(size, size)
        .radius(size * 0.5)
        .fill(l.theme.accent)
        .a11y_hidden()
        .looping(LoopSpec::cycle(RUNNING_DOT_BLINK).essential(true))
}

fn status_dot_spacer() -> El {
    el().size(8.0, 8.0).a11y_hidden()
}

fn session_is_running(s: &State, session_id: &str) -> bool {
    s.running.iter().any(|session| session.id == session_id)
}

fn agent_working_indicator(l: Look, compact: bool) -> El {
    let t = l.theme.t;
    row()
        .key("agent-working")
        .role("status")
        .label("Agent is working")
        .w_full()
        .min_w(0.0)
        .px(if compact { 12.0 } else { 24.0 })
        .pb(6.0)
        .gap(8.0)
        .center_y()
        .child(running_status_dot(l).key("agent-working-dot"))
        .child(
            text("Agent is working…")
                .key("agent-working-label")
                .font(l.styles.ui_label)
                .color(t.text_secondary)
                .max_lines(1),
        )
}

fn session_dot(running: bool, l: Look) -> El {
    if running {
        running_status_dot(l)
    } else {
        // Unread is shown by underlining the name; inactive read rows have no marker.
        status_dot_spacer()
    }
}

fn project_has_running(s: &State, project_id: &str) -> bool {
    let loaded = |session_id: &str| {
        s.project_sessions
            .get(project_id)
            .is_some_and(|items| items.iter().any(|item| item.session.id == session_id))
            || s.project_worktrees
                .get(project_id)
                .is_some_and(|worktrees| {
                    worktrees.iter().any(|worktree| {
                        worktree
                            .sessions
                    .iter()
                            .any(|item| item.session.id == session_id)
                    })
            })
    };
    s.running
        .iter()
        .any(|session| session.project_id == project_id || loaded(&session.id))
}

fn project_has_unread(s: &State, project_id: &str) -> bool {
    let loaded_unread = s
        .project_sessions
        .get(project_id)
        .is_some_and(|items| {
            items.iter().any(|item| {
                item.session.parent_id.is_none()
                    && session_is_unread(&item.session)
                    && !session_is_archived(&item.session)
            })
        })
        || s.project_worktrees
            .get(project_id)
            .is_some_and(|worktrees| {
        worktrees.iter().any(|worktree| {
            worktree.sessions.iter().any(|item| {
                item.session.parent_id.is_none()
                    && session_is_unread(&item.session)
                    && !session_is_archived(&item.session)
            })
        })
    });
    loaded_unread
        || s.unread_projects.contains(project_id)
        || s.running
            .iter()
            .any(|session| {
                session.project_id == project_id
                    && session.parent_id.is_none()
                    && session_is_unread(session)
            })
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

fn project_is_archived(s: &State, project_id: &str) -> bool {
    s.settings
        .archived_projects
        .iter()
        .any(|archived| archived == project_id)
}

fn save_settings_notice(s: &mut State) {
    if let Err(error) = save_settings(&s.settings) {
        s.settings_error = Some(error);
    }
}

fn unarchive_project(s: &mut State, project_id: &str) -> bool {
    let before = s.settings.archived_projects.len();
    s.settings
        .archived_projects
        .retain(|archived| archived != project_id);
    if s.settings.archived_projects.len() == before {
        return false;
    }
    save_settings_notice(s);
    true
}

fn close_open_session_view(s: &mut State) -> bool {
    let Some(previous) = s.open_session.take() else {
        return false;
    };
    save_composer_buffer(s, &previous);
    if !s.messages.is_empty() {
        s.message_cache.insert(
            previous,
            CachedMessages {
                messages: std::mem::take(&mut s.messages),
                cursor: s.messages_cursor.take(),
            },
        );
    }
    s.session = None;
    s.messages.clear();
    s.messages_cursor = None;
    s.context_usage = None;
    s.read_images.clear();
    s.markdown_image_keys.clear();
    s.markdown_image_requested.clear();
    s.image_overlay = None;
    panels::close_panel(s, features::SidePanel::Media);
    clear_inspect(s);
    close_session_dialogs(s);
    s.focused_target = None;
    s.autocomplete.close_popup();
    s.autocomplete.last_text.clear();
    s.autocomplete.last_focus = 0;
    s.autocomplete.last_directory = None;
    s.autocomplete.dismissed = None;
    true
}

fn open_session_belongs_to_project(s: &State, project_id: &str) -> bool {
    let Some(open_id) = s.open_session.as_deref() else {
        return false;
    };
    if s.session_meta
        .get(open_id)
        .is_some_and(|meta| meta.project_id == project_id)
    {
        return true;
    }
    s.session
        .as_ref()
        .is_some_and(|session| session.id == open_id && session.project_id == project_id)
        || cached_session(s, open_id).is_some_and(|session| session.project_id == project_id)
}

fn session_is_archived(session: &Session) -> bool {
    session.time.archived.is_some()
}

fn apply_session_archived_at(s: &mut State, session_id: &str, archived: Option<f64>) -> bool {
    let mut changed = patch_session(s, session_id, |session| {
        if session.time.archived == archived {
            return false;
        }
        session.time.archived = archived;
        true
    });
    if let Some(meta) = s.session_meta.get_mut(session_id) {
        let archived_flag = archived.is_some();
        if meta.archived != archived_flag {
            meta.archived = archived_flag;
            changed = true;
        }
    } else if let Some(session) = cached_session(s, session_id) {
        s.session_meta.insert(
            session_id.to_owned(),
            SessionMeta {
                is_subagent: session.parent_id.is_some(),
                project_id: session.project_id,
                title: session.title,
                idle: session.time.idle,
                viewed: session.time.viewed,
                archived: archived.is_some(),
            },
        );
        changed = true;
    }
    if archived.is_some() && s.open_session.as_deref() == Some(session_id) {
        if close_open_session_view(s) {
            changed = true;
        }
    }
    if rebuild_unread_projects(s) {
        changed = true;
    }
    changed
}

fn apply_session_archived(s: &mut State, session_id: &str, archived: bool) {
    apply_session_archived_at(s, session_id, archived.then_some(0.0));
}

fn archive_session(s: &mut State, session_id: &str, archived: bool) {
    let already_pending = s.pending.values().any(|request| {
        matches!(
            request,
            Request::SetSessionArchived { session, archived: pending_archived }
                if session == session_id && *pending_archived == archived
        )
    });
    if already_pending {
        return;
    }
    s.notice = Some(
        if archived {
            "Archiving session…"
        } else {
            "Unarchiving session…"
        }
        .to_owned(),
    );
    s.enqueue(Request::SetSessionArchived {
        session: session_id.to_owned(),
        archived,
    });
}

fn archive_project(s: &mut State, project_id: &str) {
    if !project_is_archived(s, project_id) {
        s.settings.archived_projects.push(project_id.to_owned());
    }
    s.settings
        .pinned_projects
        .retain(|pinned| pinned != project_id);
    save_settings_notice(s);
    s.expanded_projects.remove(project_id);
    s.project_sessions.remove(project_id);
    s.project_worktrees.remove(project_id);
    if open_session_belongs_to_project(s, project_id) {
        close_open_session_view(s);
    }
    s.notice = Some("Project archived".to_owned());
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
    let mut projects: Vec<&Project> = s
        .projects
        .iter()
        .filter(|project| !project_is_archived(s, &project.id))
        .collect();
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

fn worktree_status_color(l: Look, status: Option<&WorktreeStatus>) -> Color {
    match status.map(|status| status.state) {
        Some(WorktreeState::Merged) => {
            rune::oklch(if l.theme.dark { 0.78 } else { 0.48 }, 0.14, 145.0)
        }
        Some(WorktreeState::Dirty) => warning_color(l.theme.dark),
        Some(WorktreeState::Conflicts) => error_color(l.theme.dark),
        Some(WorktreeState::Active) | Some(WorktreeState::Unknown) | None => {
            rune::oklch(if l.theme.dark { 0.72 } else { 0.55 }, 0.15, 250.0)
        }
    }
}

fn worktree_status_label(name: &str, status: Option<&WorktreeStatus>) -> String {
    match status.map(|status| status.state) {
        Some(WorktreeState::Merged) => {
            let base = status
                .and_then(|status| status.base.as_deref())
                .unwrap_or("the main branch");
            format!("Worktree {name}: merged into {base}")
        }
        Some(WorktreeState::Dirty) => format!("Worktree {name}: uncommitted changes"),
        Some(WorktreeState::Conflicts) => {
            let base = status
                .and_then(|status| status.base.as_deref())
                .unwrap_or("the main branch");
            format!("Worktree {name}: conflicts with {base}")
        }
        Some(WorktreeState::Active) | Some(WorktreeState::Unknown) | None => {
            format!("Worktree {name}: active")
        }
    }
}

fn worktree_is_mergeable(status: Option<&WorktreeStatus>) -> bool {
    matches!(
        status,
        Some(WorktreeStatus {
            state: WorktreeState::Active,
            branch: Some(_),
            base: Some(_),
        })
    )
}

fn worktree_label(worktree: &Worktree) -> String {
    Path::new(&worktree.directory)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| worktree.directory.clone())
}

fn create_session_in_directory(s: &mut State, directory: String) {
    close_session_dialogs(s);
    s.notice = Some("Creating session…".to_owned());
    s.enqueue(Request::CreateSession {
        directory: Some(directory),
    });
}

fn slugify_worktree_name(input: &str) -> String {
    let mut out = String::new();
    for ch in input.trim().to_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            out.push(ch);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_owned()
}

fn generate_worktree_name() -> String {
    const ADJECTIVES: [&str; 29] = [
        "brave", "calm", "clever", "cosmic", "crisp", "curious", "eager", "gentle", "glowing",
        "happy", "hidden", "jolly", "kind", "lucky", "mighty", "misty", "neon", "nimble",
        "playful", "proud", "quick", "quiet", "shiny", "silent", "stellar", "sunny", "swift",
        "tidy", "witty",
    ];
    const NOUNS: [&str; 31] = [
        "cabin", "cactus", "canyon", "circuit", "comet", "eagle", "engine", "falcon", "forest",
        "garden", "harbor", "island", "knight", "lagoon", "meadow", "moon", "mountain", "nebula",
        "orchid", "otter", "panda", "pixel", "planet", "river", "rocket", "sailor", "squid",
        "star", "tiger", "wizard", "wolf",
    ];
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tick = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let mut seed = (nanos as u64)
        ^ (tick.wrapping_mul(0x9e37_79b9_7f4a_7c15))
        ^ ((std::process::id() as u64) << 32);
    seed ^= seed >> 33;
    seed = seed.wrapping_mul(0xff51_afd7_ed55_8ccd);
    seed ^= seed >> 33;
    let adjective = ADJECTIVES[(seed as usize) % ADJECTIVES.len()];
    let noun = NOUNS[((seed >> 32) as usize) % NOUNS.len()];
    format!("{adjective}-{noun}")
}

fn clean_directory_path(raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    let mut path = raw.to_owned();
    while path.len() > 1 && path.ends_with(['/', '\\']) {
        let rest = &path[..path.len() - 1];
        if rest == "/" || rest == "\\" || is_directory_root(rest) {
            break;
        }
        path.pop();
    }
    path
}

fn is_directory_root(path: &str) -> bool {
    if path == "/" || path == "\\" {
        return true;
    }
    let bytes = path.as_bytes();
    (bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || (bytes.len() == 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\'))
}

fn is_absolute_directory_path(path: &str) -> bool {
    if path.starts_with('/') || path.starts_with('\\') {
        return true;
    }
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn parent_directory(path: &str) -> Option<String> {
    let path = clean_directory_path(path);
    if path.is_empty() || is_directory_root(&path) {
        return None;
    }
    let sep_ix = path.rfind(['/', '\\'])?;
    let prefix = &path[..sep_ix];
    if prefix.is_empty() {
        return Some(path[..=sep_ix].to_owned());
    }
    if is_directory_root(prefix) && !prefix.ends_with(['/', '\\']) {
        return Some(format!("{prefix}{}", &path[sep_ix..=sep_ix]));
    }
    Some(prefix.to_owned())
}

fn join_directory_child(base: &str, child: &str) -> String {
    let child = child.trim();
    let child = child.strip_prefix("./").unwrap_or(child);
    if is_absolute_directory_path(child) {
        return clean_directory_path(child);
    }
    let child = clean_directory_path(child);
    if child.is_empty() {
        return clean_directory_path(base);
    }
    let base = clean_directory_path(base);
    if base.is_empty() {
        return child;
    }
    let sep = if base.contains('\\') && !base.contains('/') {
        '\\'
    } else {
        '/'
    };
    if base.ends_with('/') || base.ends_with('\\') {
        format!("{base}{child}")
    } else {
        format!("{base}{sep}{child}")
    }
}

fn directory_name(path: &str) -> String {
    let cleaned = clean_directory_path(path);
    if cleaned.is_empty() {
        return String::new();
    }
    if is_directory_root(&cleaned) {
        return cleaned;
    }
    cleaned
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .next_back()
        .unwrap_or(cleaned.as_str())
        .to_owned()
}

fn close_project_create_dialog(s: &mut State) {
    s.project_create_open = false;
    s.project_create_path = TextEdit::default();
    s.project_create_browse_path.clear();
    s.project_create_entries.clear();
    s.project_create_loading_path = None;
    s.project_create_error = None;
}

fn start_browse_project_directory(s: &mut State, path: String) {
    let path = path.trim().to_owned();
    s.project_create_error = None;
    s.project_create_loading_path = Some(path.clone());
    s.project_create_path = TextEdit::new(path.clone());
    s.request(Request::ListDirectory { path });
}

fn browse_project_path_input(s: &mut State) {
    let path = s.project_create_path.text.clone();
    start_browse_project_directory(s, path);
}

fn open_project_create_dialog_in_app(s: &mut State, tx: &mut Tx) {
    close_session_dialogs(s);
    s.mobile_drawer_open = false;
    s.project_create_open = true;
    s.project_create_path = TextEdit::default();
    s.project_create_browse_path = String::new();
    s.project_create_entries.clear();
    s.project_create_loading_path = None;
    s.project_create_error = None;
    let start = current_session_directory(s)
        .or_else(|| ordered_projects(s).first().map(|project| project.canonical.clone()))
        .unwrap_or_default();
    s.project_create_browse_path = start.clone();
    start_browse_project_directory(s, start);
    tx.focus_when_shown("project-create-path", false);
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn active_server_shares_local_filesystem(s: &State) -> bool {
    // `new_desktop_state` pins the local OpenCode service to profile id "local"; other profiles
    // are remote servers (including another loopback port, SSH tunnel, or WSL).
    s.active_profile().id == "local"
}

fn open_project_create_dialog(s: &mut State, tx: &mut Tx) {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if active_server_shares_local_filesystem(s) {
        let directory = current_session_directory(s)
            .or_else(|| ordered_projects(s).first().map(|project| project.canonical.clone()))
            .map(PathBuf::from)
            .filter(|path| path.is_dir());
        let options = FileDialogOptions {
            title: "New project".to_owned(),
            directory,
            confirm_label: Some("Select folder".to_owned()),
            ..Default::default()
        };
        tx.open_folder(options, |s: &mut State, result, tx| match result {
            Ok(Some(path)) => {
                let directory = clean_directory_path(&path.to_string_lossy());
                create_project_in_directory(s, directory);
            }
            Ok(None) => {}
            Err(error) => {
                open_project_create_dialog_in_app(s, tx);
                s.notice = Some(format!(
                    "Could not open the system folder picker ({error}); browsing the server instead."
                ));
            }
        });
        return;
    }
    open_project_create_dialog_in_app(s, tx);
}

fn create_project_in_directory(s: &mut State, directory: String) {
    if s
        .pending
        .values()
        .any(|request| matches!(request, Request::CreateProject { .. }))
    {
        return;
    }
    if directory.is_empty() {
        s.project_create_error = Some("Choose or enter a directory first".to_owned());
        return;
    }
    s.project_create_error = None;
    s.notice = Some("Creating project…".to_owned());
    s.enqueue(Request::CreateProject { directory });
}

fn confirm_create_project(s: &mut State, _tx: &mut Tx) {
    let directory = clean_directory_path(&s.project_create_path.text);
    let directory = if directory.is_empty() {
        clean_directory_path(&s.project_create_browse_path)
    } else {
        directory
    };
    if directory.is_empty() {
        s.project_create_error = Some("Choose or enter a directory first".to_owned());
        return;
    }
    create_project_in_directory(s, directory);
}

fn open_worktree_create_dialog(s: &mut State, project_id: String, tx: &mut Tx) {
    close_session_dialogs(s);
    s.mobile_drawer_open = false;
    s.worktree_create_project = Some(project_id);
    s.worktree_create_name = TextEdit::default();
    s.worktree_create_error = None;
    s.worktree_create_open = true;
    tx.focus_when_shown("worktree-create-name", false);
}

fn confirm_create_worktree(s: &mut State, _tx: &mut Tx) {
    let Some(project_id) = s.worktree_create_project.clone() else {
        return;
    };
    let name = slugify_worktree_name(&s.worktree_create_name.text);
    let name = if name.is_empty() {
        generate_worktree_name()
    } else {
        name
    };
    s.worktree_create_error = None;
    s.notice = Some("Creating worktree…".to_owned());
    s.request(Request::CreateWorktree { project_id, name });
}

fn open_worktree_remove_dialog(s: &mut State, project_id: String, directory: String) {
    close_session_dialogs(s);
    s.mobile_drawer_open = false;
    s.worktree_remove_project = Some(project_id);
    s.worktree_remove_directory = Some(directory);
    s.worktree_remove_force = false;
    s.worktree_remove_error = None;
    s.worktree_remove_open = true;
}

fn confirm_remove_worktree(s: &mut State, _tx: &mut Tx) {
    let (Some(project_id), Some(directory)) = (
        s.worktree_remove_project.clone(),
        s.worktree_remove_directory.clone(),
    ) else {
        return;
    };
    let force = s.worktree_remove_force;
    s.worktree_remove_error = None;
    s.notice = Some(
        if force {
            "Force removing worktree…"
        } else {
            "Removing worktree…"
        }
        .to_owned(),
    );
    s.request(Request::RemoveWorktree {
        project_id,
        directory,
        force,
    });
}

fn merge_worktree_by_id(s: &mut State, project_id: &str, directory: &str) {
    if s.pending.values().any(|request| {
        matches!(
            request,
            Request::MergeWorktree { directory: pending, .. } if pending == directory
        )
    }) {
        return;
    }
    let Some(canonical) = s
        .projects
        .iter()
        .find(|project| project.id == project_id)
        .map(|project| project.canonical.clone())
    else {
        return;
    };
    s.notice = Some("Merging worktree…".to_owned());
    s.enqueue(Request::MergeWorktree {
        project_id: project_id.to_owned(),
        canonical,
        directory: directory.to_owned(),
    });
}

fn open_worktree_menu(
    tx: &mut Tx,
    project_id: String,
    directory: String,
    mergeable: bool,
    press: PointerPress,
) {
    let menu = PopupMenu::new()
        .item(PopupItem::new("new-session", "New session here"))
        .item(
            PopupItem::new("merge-worktree", "Merge and remove")
                .enabled(mergeable),
        )
        .item(PopupItem::new("remove-worktree", "Remove worktree…"));
    tx.popup_menu(
        menu,
        press,
        move |s: &mut State, picked, _tx| match picked {
            Some("new-session") => {
                create_session_in_directory(s, directory.clone());
            }
            Some("merge-worktree") => {
                merge_worktree_by_id(s, &project_id, &directory);
            }
            Some("remove-worktree") => {
                open_worktree_remove_dialog(s, project_id.clone(), directory.clone());
            }
            _ => {}
        },
    );
}

fn open_project_menu(s: &mut State, tx: &mut Tx, project_id: String, press: PointerPress) {
    let archived = project_is_archived(s, &project_id);
    let menu = if archived {
        PopupMenu::new().item(PopupItem::new("unarchive-project", "Unarchive project"))
    } else {
        let pinned = project_is_pinned(s, &project_id);
        PopupMenu::new()
            .item(PopupItem::new(
                "toggle-pin",
                if pinned {
                    "Unpin project"
                } else {
                    "Pin project"
                },
            ))
            .item(PopupItem::new("new-worktree", "New worktree…"))
            .item(PopupItem::new("archive-project", "Archive project"))
    };
    tx.popup_menu(menu, press, move |s: &mut State, picked, tx| match picked {
        Some("toggle-pin") => toggle_project_pin(s, project_id.clone()),
        Some("new-worktree") => {
            open_worktree_create_dialog(s, project_id.clone(), tx);
        }
        Some("archive-project") => {
            archive_project(s, &project_id);
        }
        Some("unarchive-project") => {
            if unarchive_project(s, &project_id) {
                s.notice = Some("Project unarchived".to_owned());
            }
        }
        _ => {}
    });
}

fn delete_session_by_id(s: &mut State, session_id: &str) {
    if s.pending.values().any(
        |request| matches!(request, Request::DeleteSession { session } if session == session_id),
    ) {
        return;
    }
    s.notice = Some("Deleting session…".to_owned());
    s.enqueue(Request::DeleteSession {
        session: session_id.to_owned(),
    });
}

fn fork_session_by_id(s: &mut State, session_id: &str) {
    fork_session(s, session_id.to_owned(), None);
}

/// The last user message when the turn after it has no answer yet — only reasoning, or
/// nothing — so interrupting early can take the prompt back. Shell, compaction and synthetic
/// runs each start their own turn, so they count as an answer to the prompt before them.
fn interrupt_unanswered_prompt(messages: &[SessionMessage]) -> Option<&SessionMessage> {
    let index = messages
        .iter()
        .rposition(|message| message.kind == MessageKind::User)?;
    let answered = messages[index + 1..].iter().any(|item| match item.kind {
        MessageKind::Shell
        | MessageKind::Compaction
        | MessageKind::Synthetic
        | MessageKind::Subagent => true,
        MessageKind::Assistant => item.content.iter().any(|part| match part.kind {
            ContentKind::Tool => true,
            ContentKind::Text => part
                .text
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty()),
            ContentKind::Reasoning | ContentKind::Other => false,
        }),
        _ => false,
    });
    (!answered).then(|| &messages[index])
}

fn interrupt_take_back_allowed(s: &State, session_id: &str) -> bool {
    s.open_session.as_deref() == Some(session_id)
        && s.composer.text.trim().is_empty()
        && s.composer_mentions.is_empty()
        && s.composer_files.is_empty()
        && s.features.comments.is_empty()
        && s.attachment_loading == 0
        && !s
            .features
            .inbox
            .iter()
            .any(|item| item.session_id == session_id)
}

fn interrupt_session_by_id(s: &mut State, session_id: &str) {
    if s.pending.values().any(
        |request| matches!(request, Request::InterruptSession { session, .. } if session == session_id),
    ) {
        return;
    }
    let take_back = interrupt_take_back_allowed(s, session_id);
    s.notice = Some("Interrupting session…".to_owned());
    s.enqueue(Request::InterruptSession {
        session: session_id.to_owned(),
        take_back,
    });
}

fn interrupt_current_session(s: &mut State) {
    let Some(session_id) = s.open_session.clone() else {
        return;
    };
    interrupt_session_by_id(s, &session_id);
}

fn move_session_to_new_worktree(s: &mut State, session_id: &str) {
    if s.pending.values().any(
        |request| matches!(request, Request::MoveSessionToWorktree { session, .. } if session == session_id),
    ) {
        return;
    }
    let Some(session) = cached_session(s, session_id) else {
        s.notice = Some("Session is not loaded".to_owned());
        return;
    };
    let name = slugify_worktree_name(session.title.as_deref().unwrap_or(""));
    let name = if name.is_empty() {
        generate_worktree_name()
    } else {
        name
    };
    s.notice = Some("Moving session to worktree…".to_owned());
    s.enqueue(Request::MoveSessionToWorktree {
        session: session_id.to_owned(),
        project_id: session.project_id,
        name,
    });
}

pub(crate) fn open_session_context_menu(
    tx: &mut Tx,
    session_id: String,
    title: String,
    archived: bool,
    pinned: bool,
    hidden: bool,
    press: PointerPress,
) {
    let archive_item = if archived {
        PopupItem::new("unarchive-session", "Unarchive session")
    } else {
        PopupItem::new("archive-session", "Archive session")
    };
    let menu = PopupMenu::new()
        .item(PopupItem::new("open-session", "Open"))
        .item(PopupItem::new(
            "toggle-pin-session",
            if pinned { "Unpin session" } else { "Pin session" },
        ))
        .item(PopupItem::new(
            "toggle-hide-session",
            if hidden { "Unhide session" } else { "Hide session" },
        ))
        .item(PopupItem::new("hide-until-reply-session", "Hide until reply"))
        .item(PopupItem::new("pin-group-session", "Pin in new group"))
        .item(PopupItem::new("add-section-session", "Add to new section"))
        .item(PopupItem::new(
            "remove-section-session",
            "Remove from section",
        ))
        .item(PopupItem::new("rename-session", "Rename session"))
        .item(PopupItem::new("move-to-worktree", "Move to worktree"))
        .item(PopupItem::new("interrupt-session", "Interrupt"))
        .item(PopupItem::new("fork-session", "Fork session"))
        .item(archive_item)
        .item(PopupItem::new("delete-session", "Delete session").destructive(true));
    tx.popup_menu(menu, press, move |s: &mut State, picked, tx| match picked {
        Some("open-session") => open_session(s, session_id.clone()),
        Some("toggle-pin-session") => tabs::toggle_pinned(s, &session_id),
        Some("toggle-hide-session") => tabs::toggle_hidden(s, &session_id),
        Some("hide-until-reply-session") => {
            tabs::toggle_hidden_until_reply(s, &session_id);
        }
        Some("pin-group-session") => tabs::add_to_new_pin_group(s, &session_id),
        Some("add-section-session") => tabs::add_to_new_section(s, &session_id),
        Some("remove-section-session") => {
            if !tabs::remove_from_sections(s, &session_id) {
                s.notice = Some("Session is not in a section".to_owned());
            }
        }
        Some("rename-session") => {
            open_rename_dialog_for(s, tx, session_id.clone(), title.clone());
        }
        Some("move-to-worktree") => move_session_to_new_worktree(s, &session_id),
        Some("interrupt-session") => interrupt_session_by_id(s, &session_id),
        Some("fork-session") => fork_session_by_id(s, &session_id),
        Some("archive-session") => archive_session(s, &session_id, true),
        Some("unarchive-session") => archive_session(s, &session_id, false),
        Some("delete-session") => delete_session_by_id(s, &session_id),
        _ => {}
    });
}

fn on_popup_menu(s: &mut State, request: PopupMenuRequest, _tx: &mut Tx) {
    s.popup_menu = Some(request);
}

fn project_session_row(
    key: String,
    session: &Session,
    running: bool,
    has_children: bool,
    expanded: bool,
    pinned: bool,
    hidden: bool,
    l: Look,
) -> El {
    let t = l.theme.t;
    let session_id = session.id.clone();
    let toggle_id = session.id.clone();
    let menu_id = session.id.clone();
    let menu_title = session.title.clone().unwrap_or_default();
    let menu_archived = session_is_archived(session);
    let label = session.title.clone().unwrap_or_else(|| session.id.clone());
    let mut row_el = row()
        .key(key.clone())
        .min_h(30.0)
        .px(8.0)
        .gap(4.0)
        .center_y()
        .radius(6.0);
    if has_children {
        row_el = row_el.child(
            fold_button(
                format!("{key}-toggle"),
                expanded,
                "Toggle subagent sessions".to_owned(),
                l,
            )
            .on_press(move |s: &mut State| toggle_collapsed_session(s, &toggle_id)),
        );
    } else {
        row_el = row_el.child(fold_spacer());
    }
    let mut label_el = text(label.clone())
        .key(format!("{key}-label"))
        .font(l.styles.ui_body)
        .color(t.text)
        .grow(1.0)
        .min_w(0.0)
        .max_lines(1);
    if session_is_unread(session) {
        label_el = label_el
            .text_decoration(TextDecoration::underline(0..label.len()).color(l.theme.accent));
    }
    row_el
        .child(session_dot(running, l).key(format!("{key}-dot")))
        .child(label_el)
        .on_press(move |s: &mut State| open_session(s, session_id.clone()))
        .on_secondary_press(move |_s: &mut State, press: PointerPress, tx: &mut Tx| {
            open_session_context_menu(
                tx,
                menu_id.clone(),
                menu_title.clone(),
                menu_archived,
                pinned,
                hidden,
                press,
            );
        })
}

fn projects_list(s: &State, l: Look) -> El {
    let t = l.theme.t;
    let mut root = col().key("projects-list").pt(12.0);
    root = root.child(
        row()
            .key("projects-header")
            .w_full()
            .min_w(0.0)
            .gap(4.0)
            .center_y()
            .child(heading("Projects", l).key("projects-heading"))
            .child(el().grow(1.0))
            .child(
                el().key("project-add")
                    .role("button")
                    .label("New project from directory")
                    .size(24.0, 24.0)
                    .center()
                    .radius(5.0)
                    .hover(t.hover)
                    .press(t.press)
                    .focusable(true)
                    .child(icon(&ICON_PLUS, 13.0).color(t.text_secondary))
                    .on_press(|s: &mut State, tx: &mut Tx| {
                        open_project_create_dialog(s, tx);
                    }),
            ),
    );
    if s.projects.is_empty() {
        root = root.child(note("No projects", l).key("projects-empty"));
    }
    for project in ordered_projects(s) {
        let label = project_label(project);
        let id = project.id.clone();
        let pinned = project_is_pinned(s, &id);
        let open = s.expanded_projects.contains(&id);
        let toggle_id = id.clone();
        let menu_id = id.clone();
        let project_running = project_has_running(s, &id);
        let project_unread = project_has_unread(s, &id);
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
            );
        let status_key = format!("project-status-{}", project.id);
        row_el = row_el.child(if project_running {
            running_status_dot(l).key(status_key)
        } else {
            status_dot_spacer().key(status_key)
        });
        let mut project_label_el = text(label.clone())
            .key(format!("project-name-{}", project.id))
            .font(l.styles.ui_body)
            .color(t.text)
            .grow(1.0)
            .min_w(0.0)
            .max_lines(1);
        if project_unread {
            project_label_el = project_label_el
                .text_decoration(TextDecoration::underline(0..label.len()).color(l.theme.accent));
        }
        row_el = row_el
            .child(project_label_el)
            .child({
                let project_name = project_label(project);
                let create_project_id = id.clone();
                el().key(format!("project-worktree-new-{}", project.id))
                    .role("button")
                    .label(format!("New worktree in {project_name}"))
                    .size(24.0, 24.0)
                    .center()
                    .radius(5.0)
                    .hover(t.hover)
                    .press(t.press)
                    .focusable(true)
                    .child(icon(&ICON_WORKTREE, 13.0).color(t.text_secondary))
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        open_worktree_create_dialog(s, create_project_id.clone(), tx);
                    })
            })
            .child({
                let canonical = project.canonical.clone();
                let project_name = project_label(project);
                el().key(format!("project-new-{}", project.id))
                    .role("button")
                    .label(format!("New session in {project_name}"))
                    .size(24.0, 24.0)
                    .center()
                    .radius(5.0)
                    .hover(t.hover)
                    .press(t.press)
                    .focusable(true)
                    .child(text("+").font(l.styles.ui_label).color(t.text_secondary))
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        create_session_in_directory(s, canonical.clone());
                    })
            });
        if pinned {
            row_el = row_el.child(
                el().key(format!("project-pin-{}", project.id))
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
        let base_loaded = s.project_sessions.contains_key(&id);
        let worktrees_loaded = s.project_worktrees.contains_key(&id);
        if !base_loaded && !worktrees_loaded {
            root = root.child(note("Loading…", l).key(format!("project-loading-{id}")));
            continue;
        }
        let mut nested = col()
            .key(format!("project-nested-{id}"))
            .w_full()
            .min_w(0.0)
            .gap(2.0)
            .padding(4.0);
        let mut has_content = false;
        if let Some(items) = s.project_sessions.get(&id) {
            let visible: Vec<&ProjectSession> = items
                .iter()
                .filter(|ps| {
                    !session_is_archived(&ps.session)
                        && !tabs::is_hidden(s, &ps.session.id)
                })
                .collect();
            let sessions: Vec<&Session> = visible.iter().map(|ps| &ps.session).collect();
            let (order, has_children) =
                session_tree_layout(&sessions, &s.collapsed_session_children);
            for (index, depth) in order {
                let ps = visible[index];
                let running = s.running.iter().any(|session| session.id == ps.session.id);
                let expanded = !s.collapsed_session_children.contains(&ps.session.id);
                nested = nested.child(
                    project_session_row(
                        format!("project-session-{}-{}", id, ps.session.id),
                        &ps.session,
                        running,
                        has_children[index],
                        expanded,
                        tabs::is_pinned(s, &ps.session.id),
                        tabs::is_hidden(s, &ps.session.id),
                        l,
                    )
                    .ml(12.0 + depth as f32 * 24.0),
                );
                has_content = true;
            }
        } else {
            nested = nested
                .child(note("Loading sessions…", l).key(format!("project-sessions-loading-{id}")));
            has_content = true;
        }
        if let Some(worktrees) = s.project_worktrees.get(&id) {
            for (index, item) in worktrees.iter().enumerate() {
                has_content = true;
                let visible_sessions: Vec<&ProjectSession> = item
                    .sessions
                    .iter()
                    .filter(|ps| {
                        !session_is_archived(&ps.session)
                            && !tabs::is_hidden(s, &ps.session.id)
                    })
                    .collect();
                let worktree_dir = item.worktree.directory.clone();
                let worktree_name = worktree_label(&item.worktree);
                let menu_project = id.clone();
                let menu_directory = worktree_dir.clone();
                let new_session_dir = worktree_dir.clone();
                let new_session_name = worktree_name.clone();
                let merge_name = worktree_name.clone();
                let remove_project = id.clone();
                let remove_directory = worktree_dir.clone();
                let remove_name = worktree_name.clone();
                let strategy = item.worktree.strategy.clone();
                let worktree_status = s.worktree_statuses.get(&worktree_dir);
                let worktree_icon_key = format!("worktree-icon-{}-{}", id, index);
                let worktree_icon_label = worktree_status_label(&worktree_name, worktree_status);
                let worktree_icon_color = worktree_status_color(l, worktree_status);
                let mergeable = worktree_is_mergeable(worktree_status);
                let worktree_expanded = !s.collapsed_worktree_sessions.contains(&worktree_dir);
                let worktree_toggle_dir = worktree_dir.clone();
                let worktree_row_toggle_dir = worktree_dir.clone();
                let mut worktree_row = row()
                    .key(format!("worktree-{}-{}", id, index))
                    .ml(12.0)
                    .min_h(28.0)
                    .min_w(0.0)
                    .px(8.0)
                    .gap(4.0)
                    .center_y()
                    .radius(6.0);
                if !visible_sessions.is_empty() {
                    worktree_row = worktree_row.child(
                        fold_button(
                            format!("worktree-toggle-{}-{}", id, index),
                            worktree_expanded,
                            format!("Toggle sessions in {worktree_name}"),
                            l,
                        )
                        .on_press(move |s: &mut State| {
                            toggle_collapsed_worktree(s, &worktree_toggle_dir)
                        }),
                    );
                } else {
                    worktree_row = worktree_row.child(fold_spacer());
                }
                let mut worktree_row = worktree_row
                    .child(
                        icon(&ICON_WORKTREE, 13.0)
                            .key(worktree_icon_key)
                            .label(worktree_icon_label)
                            .color(worktree_icon_color),
                    )
                    .child(
                        text(worktree_name)
                            .font(l.styles.ui_label)
                            .color(t.text_secondary)
                            .grow(1.0)
                            .min_w(0.0)
                            .max_lines(1),
                    )
                    .on_press(move |s: &mut State| {
                        toggle_collapsed_worktree(s, &worktree_row_toggle_dir)
                    });
                if let Some(strategy) = strategy
                    && !strategy.trim().is_empty()
                {
                    worktree_row = worktree_row.child(
                        text(strategy)
                            .font(l.styles.ui_label)
                            .color(t.text_secondary)
                            .max_lines(1),
                    );
                }
                if mergeable {
                    let merge_project = id.clone();
                    let merge_directory = worktree_dir.clone();
                    worktree_row = worktree_row.child(
                        el().key(format!("worktree-merge-{}-{}", id, index))
                            .role("button")
                            .label(format!("Merge and remove worktree {merge_name}"))
                            .size(22.0, 22.0)
                            .center()
                            .radius(5.0)
                            .hover(t.hover)
                            .press(t.press)
                            .focusable(true)
                            .child(icon(&ICON_CHECK, 13.0).color(worktree_icon_color))
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                merge_worktree_by_id(s, &merge_project, &merge_directory)
                            }),
                    );
                }
                worktree_row = worktree_row
                    .child(
                        el().key(format!("worktree-new-session-{}-{}", id, index))
                            .role("button")
                            .label(format!("New session in {new_session_name}"))
                            .size(22.0, 22.0)
                            .center()
                            .radius(5.0)
                            .hover(t.hover)
                            .press(t.press)
                            .focusable(true)
                            .child(text("+").font(l.styles.ui_label).color(t.text_secondary))
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                create_session_in_directory(s, new_session_dir.clone());
                            }),
                    )
                    .child(
                        el().key(format!("worktree-remove-{}-{}", id, index))
                            .role("button")
                            .label(format!("Remove worktree {remove_name}"))
                            .size(22.0, 22.0)
                            .center()
                            .radius(5.0)
                            .hover(t.hover)
                            .press(t.press)
                            .focusable(true)
                            .child(text("×").font(l.styles.ui_label).color(t.text_secondary))
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                open_worktree_remove_dialog(
                                    s,
                                    remove_project.clone(),
                                    remove_directory.clone(),
                                );
                            }),
                    )
                    .on_secondary_press(move |_s: &mut State, press: PointerPress, tx: &mut Tx| {
                        open_worktree_menu(
                            tx,
                            menu_project.clone(),
                            menu_directory.clone(),
                            mergeable,
                            press,
                        );
                    });
                nested = nested.child(worktree_row);
                if worktree_expanded && !visible_sessions.is_empty() {
                    let sessions: Vec<&Session> =
                        visible_sessions.iter().map(|ps| &ps.session).collect();
                    let (order, has_children) =
                        session_tree_layout(&sessions, &s.collapsed_session_children);
                    for (session_index, depth) in order {
                        let ps = visible_sessions[session_index];
                        let running = s.running.iter().any(|session| session.id == ps.session.id);
                        let expanded = !s.collapsed_session_children.contains(&ps.session.id);
                        nested = nested.child(
                            project_session_row(
                                format!("worktree-session-{}-{}-{}", id, index, ps.session.id),
                                &ps.session,
                                running,
                                has_children[session_index],
                                expanded,
                                tabs::is_pinned(s, &ps.session.id),
                                tabs::is_hidden(s, &ps.session.id),
                                l,
                            )
                            .ml(28.0 + depth as f32 * 24.0),
                        );
                    }
                }
            }
        } else {
            nested = nested.child(
                note("Loading worktrees…", l).key(format!("project-worktrees-loading-{id}")),
            );
            has_content = true;
        }
        if has_content {
            root = root.child(nested);
        } else {
            root = root.child(note("No sessions", l).key(format!("project-no-sessions-{id}")));
        }
    }
    root
}

fn archived_list(s: &State, l: Look) -> El {
    let t = l.theme.t;
    let mut archived_projects: Vec<&Project> = s
        .projects
        .iter()
        .filter(|project| project_is_archived(s, &project.id))
        .collect();
    archived_projects.sort_by(|a, b| {
        project_label(a)
            .to_lowercase()
            .cmp(&project_label(b).to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    let archived_sessions: Vec<(&String, &SessionMeta)> = s
        .session_meta
        .iter()
        .filter(|(id, meta)| {
            meta.archived
                && !project_is_archived(s, &meta.project_id)
                && !tabs::is_hidden(s, id)
        })
        .collect();
    let mut root = col().key("archived-list").pt(12.0);
    let mut header = row()
        .key("archived-section-toggle")
        .role("button")
        .label("Toggle archived")
        .w_full()
        .min_w(0.0)
        .min_h(28.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .hover(t.hover)
        .press(t.press)
        .focusable(true)
        .child(
            text(if s.archived_open { "▾" } else { "▸" })
                .font(l.styles.ui_label)
                .color(t.text_secondary),
        )
        .child(
            heading("Archived", l)
                .grow(1.0)
                .min_w(0.0),
        );
    let count = archived_projects.len() + archived_sessions.len();
    if count > 0 {
        header = header.child(
            text(count.to_string())
                .font(l.styles.ui_label)
                .color(t.text_secondary),
        );
    }
    header = header.on_press(|s: &mut State| {
        s.archived_open = !s.archived_open;
    });
    root = root.child(header);
    if !s.archived_open {
        return root;
    }
    if count == 0 {
        root = root.child(note("No archived items", l).key("archived-empty"));
    }
    for project in archived_projects {
        let id = project.id.clone();
        let label = project_label(project);
        let open = s.expanded_projects.contains(&id);
        let toggle_id = id.clone();
        let menu_id = id.clone();
        let project_running = project_has_running(s, &id);
        let project_unread = project_has_unread(s, &id);
        let status_key = format!("archived-project-status-{}", id);
        let mut project_label_el = text(label.clone())
            .key(format!("archived-project-name-{id}"))
            .font(l.styles.ui_body)
            .color(t.text_secondary)
            .grow(1.0)
            .min_w(0.0)
            .max_lines(1);
        if project_unread {
            project_label_el = project_label_el
                .text_decoration(TextDecoration::underline(0..label.len()).color(l.theme.accent));
        }
        let project_row = row()
            .key(format!("archived-project-{id}"))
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
            .child(if project_running {
                running_status_dot(l).key(status_key)
            } else {
                status_dot_spacer().key(status_key)
            })
            .child(project_label_el)
            .on_press(move |s: &mut State| toggle_project(s, toggle_id.clone()))
            .on_secondary_press(move |s: &mut State, press: PointerPress, tx: &mut Tx| {
                open_project_menu(s, tx, menu_id.clone(), press);
            });
        root = root.child(project_row);
        if !open {
            continue;
        }
        let base_loaded = s.project_sessions.contains_key(&id);
        let worktrees_loaded = s.project_worktrees.contains_key(&id);
        if !base_loaded && !worktrees_loaded {
            root = root.child(note("Loading…", l).key(format!("archived-project-loading-{id}")));
            continue;
        }
        let mut sessions: Vec<&Session> = Vec::new();
        if let Some(items) = s.project_sessions.get(&id) {
            sessions.extend(items.iter().map(|item| &item.session));
        }
        if let Some(worktrees) = s.project_worktrees.get(&id) {
            for worktree in worktrees {
                sessions.extend(worktree.sessions.iter().map(|item| &item.session));
            }
        }
        if sessions.is_empty() {
            root = root.child(
                note("No sessions", l).key(format!("archived-project-empty-{id}")),
            );
            continue;
        }
        let (order, has_children) =
            session_tree_layout(&sessions, &s.collapsed_session_children);
        let mut nested = col()
            .key(format!("archived-project-nested-{id}"))
            .w_full()
            .min_w(0.0)
            .gap(2.0)
            .padding(4.0);
        for (index, depth) in order {
            let session = sessions[index];
            let running = s.running.iter().any(|item| item.id == session.id);
            let expanded = !s.collapsed_session_children.contains(&session.id);
            nested = nested.child(
                project_session_row(
                    format!("archived-project-session-{}-{}", id, session.id),
                    session,
                    running,
                    has_children[index],
                    expanded,
                    tabs::is_pinned(s, &session.id),
                    tabs::is_hidden(s, &session.id),
                    l,
                )
                .ml(12.0 + depth as f32 * 24.0),
            );
        }
        root = root.child(nested);
    }
    if archived_sessions.is_empty() {
        return root;
    }
    let mut sorted = archived_sessions;
    sorted.sort_by(|a, b| {
        b.1.idle
            .unwrap_or(f64::NEG_INFINITY)
            .total_cmp(&a.1.idle.unwrap_or(f64::NEG_INFINITY))
            .then_with(|| a.0.cmp(b.0))
    });
    for (id, meta) in sorted {
        let label = meta
            .title
            .clone()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| id.clone());
        let open_id = id.clone();
        let menu_id = id.clone();
        let menu_title = meta.title.clone().unwrap_or_default();
        let menu_pinned = tabs::is_pinned(s, &id);
        let menu_hidden = tabs::is_hidden(s, &id);
        root = root.child(
            row()
                .key(format!("archived-session-{id}"))
                .min_h(30.0)
                .px(10.0)
                .gap(4.0)
                .center_y()
                .radius(6.0)
                .child(
                    text(label)
                        .font(l.styles.ui_body)
                        .color(t.text_secondary)
                        .grow(1.0)
                        .min_w(0.0)
                        .max_lines(1),
                )
                .on_press(move |s: &mut State| open_session(s, open_id.clone()))
                .on_secondary_press(move |_s: &mut State, press: PointerPress, tx: &mut Tx| {
                    open_session_context_menu(
                        tx,
                        menu_id.clone(),
                        menu_title.clone(),
                        true,
                        menu_pinned,
                        menu_hidden,
                        press,
                    );
                }),
        );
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
    if digits > 0 && matches!(rest.get(digits), Some(b'.' | b')')) && next_is_space(digits + 1) {
        return Some((line_start, line_start + digits + 1));
    }
    None
}

fn skip_code_span(line: &str, start: usize, end: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let ticks = bytes[start..end]
        .iter()
        .take_while(|byte| **byte == b'`')
        .count();
    let mut index = start + ticks;
    while index < end {
        if bytes[index] == b'`' {
            let run = bytes[index..end]
                .iter()
                .take_while(|byte| **byte == b'`')
                .count();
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
            let run = bytes[index..end]
                .iter()
                .take_while(|b| **b == marker)
                .count();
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
                && line[..index]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_alphanumeric);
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
                let mut span = Span::new(line_offset + index, line_offset + close + open_len);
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
        scan_inline_emphasis(line, line_offset, scan_start, line.len(), &mut spans, theme);
    }
    spans
}

fn highlighted_text(key: String, body: &str, mono: bool, l: Look, width: f32) -> El {
    let base = Highlighter::builtin().shared_spans(Some("markdown"), body, &l.theme.syntax, 0);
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
        .selection_color(selection_highlight(l))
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

fn rendered_markdown(
    key: String,
    body: &str,
    l: Look,
    width: f32,
    markdown_images: &MarkdownImageLookup,
) -> El {
    let style = markdown_style(l, width);
    let images = Rc::clone(&markdown_images.images);
    let overlay_keys = Rc::clone(&markdown_images.overlay_keys);
    let root_key = key.clone();
    let view = rune_kit::Markdown::new(body)
        .key(key)
        .selectable(true)
        .scroll_wide(true)
        .wrap_code(true)
        .wrap_anywhere(true)
        .images(move |src| images.get(src).cloned())
        .image_frame(move |el, frame| {
            let image_key = markdown_image_el_key(&root_key, frame.src);
            let overlay_key = overlay_keys.get(frame.src).cloned();
            let el = el.key(image_key);
            match overlay_key {
                Some(key) => el.on_press(move |s: &mut State| {
                    open_image_overlay(s, vec![key.clone()], 0);
                }),
                None => el,
            }
        })
        .missing_image(rune_kit::MissingImage::AltText)
        .link_targets(|src| reference_supported(src))
        .on_link_tx(|s: &mut State, src: &str, tx: &mut Tx| {
            open_markdown_link(s, src, tx);
        })
        .render(&style);
    col().w_full().min_w(0.0).max_w(width.max(80.0)).child(view)
}

fn markdown_body(
    key: String,
    body: &str,
    l: Look,
    width: f32,
    mode: MarkdownMode,
    markdown_images: &MarkdownImageLookup,
) -> El {
    match mode {
        MarkdownMode::Highlight => highlighted(key, body, l, width),
        MarkdownMode::Render => rendered_markdown(key, body, l, width, markdown_images),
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

fn format_table(header: &[String], aligns: &[TableAlign], rows: &[Vec<String>]) -> String {
    let columns = aligns.len().max(header.len());
    if columns == 0 {
        return String::new();
    }
    let mut widths: Vec<usize> = vec![1; columns];
    let mut measure = |row: &[String]| {
        for (index, cell) in row.iter().enumerate().take(columns) {
            widths[index] = widths[index].max(cell.chars().count());
        }
    };
    measure(header);
    for row in rows {
        measure(row);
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
    let mut out = String::new();
    out.push_str(&border("┌", "┬", "┐"));
    out.push('\n');
    out.push_str(&format_line(header));
    if rows.is_empty() {
        out.push('\n');
        out.push_str(&border("└", "┴", "┘"));
    } else {
        out.push('\n');
        out.push_str(&border("├", "┼", "┤"));
        for row in rows {
            out.push('\n');
            out.push_str(&format_line(row));
        }
        out.push('\n');
        out.push_str(&border("└", "┴", "┘"));
    }
    out
}

fn parse_table(lines: &[&str], start: usize) -> Option<(String, usize)> {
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
    Some((format_table(&header, &aligns, &rows), index))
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

fn message_parts(body: &str) -> Vec<MessagePart> {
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
        if let Some((table, next)) = parse_table(&lines, index) {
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

fn highlighted_table(key: String, table: &str, l: Look) -> El {
    let base = Highlighter::builtin().shared_spans(Some("markdown"), table, &l.theme.syntax, 0);
    let mut spans = base.to_vec();
    spans.extend(extra_markdown_spans(table, &l.theme));
    let spans: Rc<[Span]> = rune::text::flatten_spans(&spans).into();
    let body = text(table.to_owned())
        .key(key.clone())
        .font(l.styles.conversation_mono)
        .color(l.theme.t.text)
        .selectable(true)
        .selection_color(selection_highlight(l))
        .nowrap()
        .spans_shared(spans);
    col()
        .key(format!("{key}:scroll"))
        .w_full()
        .min_w(0.0)
        .scroll_x()
        .scroll_edge_fade(24.0)
        .child(body)
}

fn highlighted(key: String, body: &str, l: Look, width: f32) -> El {
    let parts = message_parts(body);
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
            MessagePart::Table(table) => highlighted_table(part_key, table, l),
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

fn assistant_accent(dark: bool) -> Color {
    tok::accent(3, dark)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BubbleRole {
    User,
    Assistant,
    Other,
}

impl BubbleRole {
    fn is_accented(self) -> bool {
        matches!(self, Self::User | Self::Assistant)
    }
}

fn bubble(
    key: String,
    author: &str,
    author_icon: &'static Icon,
    role: BubbleRole,
    body: &str,
    l: Look,
    width: f32,
    markdown: MarkdownMode,
    markdown_images: &MarkdownImageLookup,
    focused: bool,
    inspected: Option<&TextEdit>,
    fold_clip: Option<f32>,
    footer: Option<El>,
) -> El {
    let accent = match role {
        BubbleRole::User => l.theme.accent,
        BubbleRole::Assistant => assistant_accent(l.theme.dark),
        BubbleRole::Other => l.theme.accent,
    };
    let l = if role == BubbleRole::Assistant {
        Look {
            theme: AppTheme { accent, ..l.theme },
            styles: l.styles,
        }
    } else {
        l
    };
    let t = l.theme.t;
    let content_width = (width - 24.0).max(80.0);
    let author_color = if role.is_accented() {
        l.theme.accent
    } else {
        t.text_secondary
    };
    let focus = focused.then(|| focus_ring_overlay(&key, 8.0, l));
    let mut card = col().w_full().min_w(0.0).gap(4.0).padding(12.0).radius(8.0);
    card = if role.is_accented() {
        card.fill(l.theme.accent.alpha(if l.theme.dark { 0.16 } else { 0.10 }))
            .border(1.0, l.theme.accent.alpha(0.45))
    } else {
        card.fill(t.card)
    };
    let focus_target = key.clone();
    let body = match inspected {
        Some(edit) => inspect_field(edit, l),
        None => {
            let rendered = markdown_body(key, body, l, content_width, markdown, markdown_images);
            match fold_clip {
                Some(max_h) => col()
                    .key("folded-prompt-clip")
                    .w_full()
                    .min_w(0.0)
                    .max_h(max_h)
                    .clip_fade(0.0, 0.0, 0.0, 40.0)
                    .child(rendered),
                None => rendered,
            }
        }
    };
    card = card
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .center_y()
                .child(icon(author_icon, 14.0).color(author_color))
                .child(
                    text(author)
                        .font(l.styles.ui_label)
                        .color(author_color)
                        .grow(1.0)
                        .min_w(0.0)
                        .max_lines(2)
                        .wrap_anywhere(),
                ),
        )
        .child(body);
    if let Some(footer) = footer {
        card = card.child(footer);
    }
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
    state
        .get("status")
        .and_then(|status| status.as_str())
        .unwrap_or("")
}

fn tool_input(state: &serde_json::Value) -> Option<&serde_json::Value> {
    state.get("input")
}

fn input_str<'a>(input: Option<&'a serde_json::Value>, key: &str) -> Option<&'a str> {
    input?.get(key)?.as_str()
}

fn tool_code(state: &serde_json::Value) -> Option<&str> {
    tool_input(state)
        .and_then(|input| input.get("code"))
        .and_then(Value::as_str)
        .filter(|code| !code.trim().is_empty())
        .or_else(|| {
            state
                .get("code")
                .and_then(Value::as_str)
                .filter(|code| !code.trim().is_empty())
        })
}

fn language_alias(token: &str) -> Option<&'static str> {
    let lower = token.to_ascii_lowercase();
    match lower.as_str() {
        "python" | "python3" | "python2" | "py" => Some("python"),
        "javascript" | "js" | "node" | "nodejs" => Some("javascript"),
        "typescript" | "ts" | "mts" | "cts" => Some("typescript"),
        "tsx" => Some("tsx"),
        "jsx" => Some("jsx"),
        "shell" | "sh" | "bash" | "zsh" | "shellscript" => Some("bash"),
        "rust" | "rs" => Some("rust"),
        "ruby" | "rb" => Some("ruby"),
        "go" | "golang" => Some("go"),
        "kotlin" | "kt" | "kts" => Some("kotlin"),
        "java" => Some("java"),
        "c" => Some("c"),
        "c++" | "cpp" | "cc" | "cxx" => Some("cpp"),
        "c#" | "csharp" | "cs" => Some("csharp"),
        "swift" => Some("swift"),
        "php" => Some("php"),
        "lua" => Some("lua"),
        "perl" | "pl" => Some("perl"),
        "r" => Some("r"),
        "scala" => Some("scala"),
        "dart" => Some("dart"),
        "elixir" | "ex" | "exs" => Some("elixir"),
        "erlang" | "erl" => Some("erlang"),
        "haskell" | "hs" => Some("haskell"),
        "zig" => Some("zig"),
        "solidity" | "sol" => Some("solidity"),
        "proto" | "protobuf" => Some("proto"),
        "powershell" | "pwsh" | "ps1" => Some("powershell"),
        "sql" => Some("sql"),
        "json" => Some("json"),
        "yaml" | "yml" => Some("yaml"),
        "toml" => Some("toml"),
        "xml" => Some("xml"),
        "html" | "htm" => Some("html"),
        "css" => Some("css"),
        "scss" => Some("scss"),
        "sass" => Some("sass"),
        "markdown" | "md" => Some("markdown"),
        "dockerfile" | "docker" => Some("dockerfile"),
        "diff" | "patch" => Some("diff"),
        "plaintext" | "plain" | "text" | "txt" => Some("text"),
        _ => None,
    }
}

fn normalized_language(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('`').trim();
    if trimmed.is_empty() {
        return None;
    }
    for token in trimmed
        .split(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '+' | '#' | '-')))
        .filter(|token| !token.is_empty())
    {
        if let Some(alias) = language_alias(token) {
            return Some(alias.to_owned());
        }
    }
    Some(trimmed.to_ascii_lowercase())
}

fn language_from_shebang(code: &str) -> Option<&'static str> {
    let first = code.lines().next()?.trim();
    let rest = first.strip_prefix("#!")?.to_ascii_lowercase();
    for (needle, language) in [
        ("python", "python"),
        ("node", "javascript"),
        ("deno", "typescript"),
        ("bun", "typescript"),
        ("bash", "bash"),
        ("zsh", "bash"),
        ("sh", "bash"),
        ("ruby", "ruby"),
        ("perl", "perl"),
        ("php", "php"),
        ("lua", "lua"),
    ] {
        if rest.contains(needle) {
            return Some(language);
        }
    }
    None
}

fn tool_code_language(
    name: &str,
    state: &serde_json::Value,
    input: Option<&serde_json::Value>,
    code: &str,
) -> String {
    for key in ["language", "lang", "languageId", "language_id", "runtime"] {
        if let Some(raw) = input_str(input, key)
            && let Some(language) = normalized_language(raw)
        {
            return language;
        }
    }
    for key in ["language", "lang", "languageId", "language_id", "runtime"] {
        if let Some(raw) = state.get(key).and_then(Value::as_str)
            && let Some(language) = normalized_language(raw)
        {
            return language;
        }
    }
    if let Some(metadata) = state.get("metadata") {
        for key in ["language", "lang", "languageId", "language_id", "runtime"] {
            if let Some(raw) = metadata.get(key).and_then(Value::as_str)
                && let Some(language) = normalized_language(raw)
            {
                return language;
            }
        }
    }
    if name.eq_ignore_ascii_case("execute") {
        return "javascript".to_owned();
    }
    for key in ["path", "filePath", "file", "filename"] {
        if let Some(path) = input_str(input, key)
            && let Some(language) = lang_for_path(path)
            && let Some(language) = normalized_language(language)
        {
            return language;
        }
    }
    if let Some(language) = language_alias(name) {
        return language.to_owned();
    }
    for token in name
        .split(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '+' | '#')))
        .filter(|token| !token.is_empty())
    {
        if let Some(language) = language_alias(token) {
            return language.to_owned();
        }
    }
    if let Some(language) = language_from_shebang(code) {
        return language.to_owned();
    }
    "text".to_owned()
}

fn push_tool_metadata(out: &mut String, metadata: Option<&serde_json::Value>) {
    let Some(metadata) = metadata.and_then(|metadata| metadata.as_object()) else {
        return;
    };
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
            out,
            &format!(
                "**Metadata**\n\n{}",
                json_fence(&serde_json::Value::Object(rest))
            ),
        );
    }
}

fn append_tool_error(state: &serde_json::Value, out: &mut String) {
    if let Some(error) = state.get("error").and_then(|error| error.as_str())
        && !error.is_empty()
    {
        push_section(out, &format!("**Error**\n\n{}", fence("text", error)));
    }
}

fn code_tool_markdown(
    state: &serde_json::Value,
    name: &str,
    code: &str,
    out: &mut String,
) {
    let language = tool_code_language(name, state, tool_input(state), code);
    push_section(out, &format!("**Code**\n\n{}", fence(&language, code)));
    if let Some(input) = tool_input(state).and_then(|input| input.as_object()) {
        let mut rest = serde_json::Map::new();
        for (key, value) in input {
            if matches!(
                key.as_str(),
                "code" | "language" | "lang" | "languageId" | "language_id" | "runtime"
            ) {
                continue;
            }
            rest.insert(key.clone(), value.clone());
        }
        if !rest.is_empty() {
            push_section(
                out,
                &format!(
                    "**Input**\n\n{}",
                    json_fence(&serde_json::Value::Object(rest))
                ),
            );
        }
    }
    let status = tool_status(state);
    if status == "running" {
        push_section(out, "_Running…_");
    }
    match tool_output(state) {
        Some(output) => push_section(
            out,
            &format!("**Output**\n\n{}", fence("text", &output)),
        ),
        None if status == "completed" => push_section(out, "_No output._"),
        None => {}
    }
    push_tool_metadata(out, state.get("metadata"));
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

    if let Some(code) = tool_code(state) {
        code_tool_markdown(state, name, code, &mut out);
        append_tool_error(state, &mut out);
        return out;
    }

    match name {
        "shell" | "bash" => {
            let command = input_str(input, "command").or_else(|| input_str(input, "cmd"));
            if let Some(command) = command {
                push_section(
                    &mut out,
                    &format!("**Command**\n\n{}", fence("bash", command)),
                );
            } else if let Some(input) = input {
                push_section(&mut out, &format!("**Input**\n\n{}", json_fence(input)));
            }
            if let Some(timeout) = input
                .and_then(|i| i.get("timeout"))
                .and_then(|v| v.as_u64())
            {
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
            if !patched && let Some(output) = tool_output(state) {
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
            push_tool_metadata(&mut out, meta);
        }
    }

    append_tool_error(state, &mut out);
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
    let state = part.extra.get("state");
    if let Some(state) = state
        && let Some(code) = tool_code(state)
    {
        let language = tool_code_language(name, state, tool_input(state), code);
        let first = code
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("");
        let mut label = format!("{name} · {language}");
        if !first.is_empty() {
            label.push_str(" · ");
            label.push_str(&truncate_chars(first, 64));
        }
        return label;
    }
    let input = state.and_then(tool_input);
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

fn session_markdown_image_keys(s: &State) -> Vec<String> {
    let Some(directory) = s
        .session
        .as_ref()
        .map(|session| session.location.directory.clone())
    else {
        return Vec::new();
    };
    collect_markdown_image_sources(&s.messages)
        .into_iter()
        .filter_map(|src| {
            let key = s.markdown_image_keys.get(&src)?.clone();
            (key == markdown_image_key(&directory, &src)).then_some(key)
        })
        .collect()
}

fn read_image_keys(message_id: &str, part_index: usize, part: &MessageContent) -> Vec<String> {
    read_image_items(part)
        .into_iter()
        .map(|item| read_image_key(message_id, part_index, item.item_index))
        .collect()
}

fn markdown_image_limits() -> ImageLimits {
    ImageLimits::new()
        .with_max_side(MARKDOWN_IMAGE_MAX_SIDE)
        .with_max_pixels(MARKDOWN_IMAGE_MAX_PIXELS)
        .with_max_alloc(MARKDOWN_IMAGE_MAX_ALLOC)
}

fn markdown_image_key(directory: &str, src: &str) -> String {
    format!("markdown:{directory}\0{src}")
}

fn markdown_image_name(src: &str) -> String {
    match parse_reference(src) {
        ParsedReference::DataUri(_) => "image".to_owned(),
        ParsedReference::LocalPath(path) => file_name_for_path(&path),
        _ => "image".to_owned(),
    }
}

fn percent_decode(input: &str) -> String {
    String::from_utf8_lossy(&percent_decode_bytes(input)).into_owned()
}

fn percent_decode_bytes(input: &str) -> Vec<u8> {
    fn hex(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2]))
        {
            out.push(high * 16 + low);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    out
}

fn collect_markdown_image_sources(messages: &[SessionMessage]) -> Vec<String> {
    fn walk_blocks(
        blocks: &[rune_kit::markdown::Block],
        seen: &mut HashSet<String>,
        out: &mut Vec<String>,
    ) {
        for block in blocks {
            match block {
                rune_kit::markdown::Block::Image { src, .. } => {
                    if !src.trim().is_empty() && seen.insert(src.clone()) {
                        out.push(src.clone());
                    }
                }
                rune_kit::markdown::Block::List { items, .. } => {
                    for item in items {
                        walk_blocks(item, seen, out);
                    }
                }
                rune_kit::markdown::Block::Quote(blocks) => walk_blocks(blocks, seen, out),
                _ => {}
            }
        }
    }
    fn collect(body: &str, seen: &mut HashSet<String>, out: &mut Vec<String>) {
        if !body.contains("![") {
            return;
        }
        let blocks = rune_kit::markdown::parse_cached(body);
        walk_blocks(&blocks, seen, out);
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for message in messages {
        if let Some(text) = message.text.as_deref() {
            collect(text, &mut seen, &mut out);
        }
        for part in &message.content {
            if let Some(text) = part.text.as_deref() {
                collect(text, &mut seen, &mut out);
            }
        }
        if let Some(summary) = message.extra.get("summary").and_then(Value::as_str) {
            collect(summary, &mut seen, &mut out);
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ParsedReference {
    ExternalUrl(String),
    DataUri(String),
    LocalPath(String),
    Unsupported,
}

fn parse_reference(src: &str) -> ParsedReference {
    let src = src.trim();
    if src.is_empty() || src.starts_with('#') || src.starts_with('?') {
        return ParsedReference::Unsupported;
    }
    if src
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
    {
        return ParsedReference::DataUri(src.to_owned());
    }
    if src.starts_with("//") {
        return ParsedReference::ExternalUrl(format!("https:{src}"));
    }
    if let Some(colon) = reference_scheme_end(src) {
        let scheme = &src[..colon];
        let rest = &src[colon + 1..];
        if scheme.len() == 1 && scheme.as_bytes()[0].is_ascii_alphabetic() {
            return ParsedReference::LocalPath(local_path_from_reference(src));
        }
        if scheme.eq_ignore_ascii_case("http")
            || scheme.eq_ignore_ascii_case("https")
            || scheme.eq_ignore_ascii_case("mailto")
        {
            return ParsedReference::ExternalUrl(src.to_owned());
        }
        if scheme.eq_ignore_ascii_case("file") {
            return parse_file_reference(rest);
        }
        return ParsedReference::Unsupported;
    }
    let path = local_path_from_reference(src);
    if path.is_empty() {
        ParsedReference::Unsupported
    } else {
        ParsedReference::LocalPath(path)
    }
}

fn reference_scheme_end(src: &str) -> Option<usize> {
    let colon = src.find(':')?;
    if colon == 0 {
        return None;
    }
    let scheme = &src[..colon];
    let mut bytes = scheme.bytes();
    let first = bytes.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if !bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.')) {
        return None;
    }
    Some(colon)
}

fn local_path_from_reference(src: &str) -> String {
    let end = src.find(['?', '#']).unwrap_or(src.len());
    percent_decode(&src[..end])
}

fn parse_file_reference(rest: &str) -> ParsedReference {
    let raw = if let Some(after) = rest.strip_prefix("//") {
        if after.is_empty() {
            return ParsedReference::Unsupported;
        }
        let split = after.find(['/', '\\']);
        let (host, path) = match split {
            Some(index) => (&after[..index], &after[index..]),
            None => (after, ""),
        };
        if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
            path.to_owned()
        } else if host.len() == 2
            && host.as_bytes()[0].is_ascii_alphabetic()
            && host.as_bytes()[1] == b':'
        {
            after.to_owned()
        } else {
            return ParsedReference::Unsupported;
        }
    } else {
        rest.to_owned()
    };
    let path = local_path_from_reference(&raw);
    let path = strip_windows_file_url_drive(&path);
    if path.is_empty() {
        ParsedReference::Unsupported
    } else {
        ParsedReference::LocalPath(path)
    }
}

fn strip_windows_file_url_drive(path: &str) -> String {
    let bytes = path.as_bytes();
    if bytes.len() >= 4
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && matches!(bytes[3], b'/' | b'\\')
    {
        path[1..].to_owned()
    } else {
        path.to_owned()
    }
}

fn resolve_server_file(src: &str, directory: &str) -> Option<ServerFileRef> {
    match parse_reference(src) {
        ParsedReference::LocalPath(path) => resolve_local_path(&path, directory),
        _ => None,
    }
}

fn resolve_local_path(path: &str, directory: &str) -> Option<ServerFileRef> {
    let path = path.trim();
    if path.is_empty() {
        return None;
    }
    let name = file_name_for_path(path);
    let mime = mime_for_name(&name).to_owned();
    if is_absolute_path(path) {
        Some(ServerFileRef {
            fetch_path: path.to_owned(),
            location: path_parent(path),
            name,
            mime,
        })
    } else {
        Some(ServerFileRef {
            fetch_path: path.to_owned(),
            location: Some(directory.to_owned()),
            name,
            mime,
        })
    }
}

fn is_absolute_path(path: &str) -> bool {
    path.starts_with('/')
        || path.starts_with("\\\\")
        || path.starts_with("//")
        || is_windows_drive_path(path)
}

fn is_windows_drive_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn path_parent(path: &str) -> Option<String> {
    if path.starts_with('/') {
        let trimmed = path.trim_end_matches('/');
        if trimmed.is_empty() {
            return Some("/".to_owned());
        }
        let index = trimmed.rfind('/')?;
        if index == 0 {
            Some("/".to_owned())
        } else {
            Some(trimmed[..index].to_owned())
        }
    } else if is_windows_drive_path(path) {
        windows_drive_parent(path)
    } else if path.starts_with("\\\\") {
        unc_parent(path)
    } else {
        None
    }
}

fn windows_drive_parent(path: &str) -> Option<String> {
    let bytes = path.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return None;
    }
    let trimmed = path.trim_end_matches(['/', '\\']);
    if trimmed.len() <= 2 {
        return Some(format!("{}\\", &path[..1]));
    }
    if trimmed.len() == 3 && matches!(bytes[2], b'/' | b'\\') {
        return Some(trimmed.to_owned());
    }
    match trimmed.rfind(['/', '\\']) {
        Some(2) => Some(trimmed[..3].to_owned()),
        Some(index) if index > 2 => Some(trimmed[..index].to_owned()),
        _ => Some(format!("{}\\", &path[..1])),
    }
}

fn unc_parent(path: &str) -> Option<String> {
    let bytes = path.as_bytes();
    if bytes.len() < 3 || !matches!(bytes[0], b'/' | b'\\') || !matches!(bytes[1], b'/' | b'\\') {
        return None;
    }
    let mut index = 2;
    while index < bytes.len() && !matches!(bytes[index], b'/' | b'\\') {
        index += 1;
    }
    if index >= bytes.len() {
        return None;
    }
    index += 1;
    while index < bytes.len() && !matches!(bytes[index], b'/' | b'\\') {
        index += 1;
    }
    let root_end = index;
    let trimmed = path.trim_end_matches(['/', '\\']);
    let last = trimmed.rfind(['/', '\\'])?;
    if last >= root_end {
        Some(trimmed[..last].to_owned())
    } else {
        Some(trimmed[..root_end].to_owned())
    }
}

fn file_name_for_path(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let name = trimmed.rsplit(['/', '\\']).next().unwrap_or("");
    if name.is_empty() || name == "." || name == ".." {
        "file".to_owned()
    } else {
        name.to_owned()
    }
}

fn reference_supported(src: &str) -> bool {
    !matches!(parse_reference(src), ParsedReference::Unsupported)
}

fn open_markdown_link(s: &mut State, src: &str, tx: &mut Tx) {
    match parse_reference(src) {
        ParsedReference::ExternalUrl(url) => {
            if let Err(error) = tx.open_url_then(&url, |s: &mut State, result, _| {
                if let Err(error) = result {
                    s.notice = Some(format!("Could not open link: {error}"));
                }
            }) {
                s.notice = Some(format!("Could not open link: {error}"));
            }
        }
        ParsedReference::DataUri(uri) => {
            s.enqueue(Request::OpenReference {
                target: OpenTarget::DataUri(uri),
            });
        }
        ParsedReference::LocalPath(_) => {
            let Some(directory) = s
                .session
                .as_ref()
                .map(|session| session.location.directory.clone())
            else {
                s.notice = Some("Could not open file: no session directory".to_owned());
                return;
            };
            let Some(file) = resolve_server_file(src, &directory) else {
                s.notice = Some(format!("Could not open file: unsupported reference {src}"));
                return;
            };
            s.enqueue(Request::OpenReference {
                target: OpenTarget::ServerFile(file),
            });
        }
        ParsedReference::Unsupported => {}
    }
}

fn open_local_file(s: &mut State, tx: &mut Tx, path: &str, mime: &str) {
    if let Some(handler) = FILE_OPEN_HANDLER.get().copied() {
        if let Err(error) = handler(path, mime) {
            s.notice = Some(format!("Could not open file: {error}"));
        }
        return;
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = mime;
        if let Err(error) = tx.open_path(path) {
            s.notice = Some(format!("Could not open file: {error}"));
        }
    }
    #[cfg(target_os = "android")]
    {
        let _ = tx;
        s.notice = Some("Could not open file: Android file opener unavailable".to_owned());
    }
}

fn local_file_cache_dir() -> PathBuf {
    if let Some(dirs) = rune::dirs::AppDirs::new("dev.echochamber") {
        return dirs.cache().to_path_buf();
    }
    std::env::temp_dir().join("echochamber-cache")
}

fn write_open_file(name: &str, bytes: &[u8]) -> Result<String, String> {
    let root = local_file_cache_dir().join("open-files");
    fs::create_dir_all(&root)
        .map_err(|error| format!("Could not create file cache {}: {error}", root.display()))?;
    let token = {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        format!(
            "{}-{nanos}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    };
    let dir = root.join(token);
    fs::create_dir_all(&dir)
        .map_err(|error| format!("Could not create file directory {}: {error}", dir.display()))?;
    let path = dir.join(sanitize_file_name(name));
    fs::write(&path, bytes)
        .map_err(|error| format!("Could not write {}: {error}", path.display()))?;
    Ok(path.display().to_string())
}

fn sanitize_file_name(name: &str) -> String {
    let raw = name.rsplit(['/', '\\']).next().unwrap_or("file");
    let mut out = String::new();
    for ch in raw.chars() {
        if ch == '\0'
            || ch.is_control()
            || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    if out.trim().is_empty() || out.chars().all(|ch| ch == '.') {
        return "file".to_owned();
    }
    if out.chars().count() > 120 {
        let extension = Path::new(&out)
            .extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| format!(".{extension}"))
            .unwrap_or_default();
        let budget = 120usize.saturating_sub(extension.chars().count());
        let stem: String = out.chars().take(budget).collect();
        out = format!("{stem}{extension}");
    }
    out
}

fn markdown_image_el_key(root: &str, src: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    src.hash(&mut hasher);
    format!("{root}:img:{:x}", hasher.finish())
}

fn strip_data_uri_prefix(uri: &str) -> Option<&str> {
    let prefix = uri.get(..5)?;
    prefix.eq_ignore_ascii_case("data:").then(|| &uri[5..])
}

fn decode_data_uri_parts(uri: &str) -> Option<(String, Vec<u8>)> {
    let rest = strip_data_uri_prefix(uri)?;
    let (meta, payload) = rest.split_once(',')?;
    let mime = meta
        .split(';')
        .next()
        .map(str::trim)
        .filter(|mime| !mime.is_empty())
        .unwrap_or("text/plain");
    let is_base64 = meta
        .split(';')
        .skip(1)
        .any(|part| part.trim().eq_ignore_ascii_case("base64"));
    let bytes = if is_base64 {
        use base64::Engine as _;
        let engine = base64::engine::general_purpose::STANDARD;
        engine.decode(payload.as_bytes()).ok().or_else(|| {
            let cleaned: Vec<u8> = payload
                .bytes()
                .filter(|byte| !byte.is_ascii_whitespace())
                .collect();
            engine.decode(&cleaned).ok()
        })?
    } else {
        percent_decode_bytes(payload)
    };
    Some((mime.to_owned(), bytes))
}

fn decode_data_uri(uri: &str) -> Option<Vec<u8>> {
    decode_data_uri_parts(uri).map(|(_, bytes)| bytes)
}

fn data_uri_file_name(uri: &str) -> String {
    let mime = strip_data_uri_prefix(uri)
        .and_then(|rest| rest.split_once(',').map(|(meta, _)| meta))
        .and_then(|meta| meta.split(';').next())
        .map(str::trim)
        .unwrap_or("");
    let extension = extension_for_mime(mime);
    if extension.is_empty() {
        "file".to_owned()
    } else {
        format!("file.{extension}")
    }
}

fn extension_for_mime(mime: &str) -> &'static str {
    let mime = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match mime.as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "image/svg+xml" => "svg",
        "image/heic" => "heic",
        "image/heif" => "heif",
        "application/pdf" => "pdf",
        "application/json" => "json",
        "text/csv" => "csv",
        "text/html" => "html",
        "text/css" => "css",
        "text/javascript" | "application/javascript" => "js",
        "text/plain" => "txt",
        "application/xml" | "text/xml" => "xml",
        "audio/mpeg" => "mp3",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/ogg" => "ogg",
        "audio/mp4" => "m4a",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        "application/zip" => "zip",
        "application/gzip" => "gz",
        _ => "",
    }
}

fn mime_for_extension(extension: &str) -> &'static str {
    match extension {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "ico" => "image/x-icon",
        "tif" | "tiff" => "image/tiff",
        "avif" => "image/avif",
        "pdf" => "application/pdf",
        "json" => "application/json",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" | "cjs" => "text/javascript",
        "xml" => "application/xml",
        "md" | "markdown" | "txt" | "log" | "rs" | "ts" | "tsx" | "jsx" | "py" | "go" | "c"
        | "h" | "cc" | "cpp" | "hpp" | "java" | "kt" | "swift" | "sh" | "bash" | "zsh" | "toml"
        | "yaml" | "yml" | "ini" | "cfg" | "conf" | "sql" => "text/plain",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "zip" => "application/zip",
        "tar" => "application/x-tar",
        "gz" => "application/gzip",
        "7z" => "application/x-7z-compressed",
        "rar" => "application/vnd.rar",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "odp" => "application/vnd.oasis.opendocument.presentation",
        "apk" => "application/vnd.android.package-archive",
        _ => "application/octet-stream",
    }
}

fn mime_for_name(name: &str) -> &'static str {
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    mime_for_extension(&extension)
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
    panels::open_panel_default(s, features::SidePanel::Media);
}

fn close_media_grid(s: &mut State) {
    panels::close_panel(s, features::SidePanel::Media);
}

fn toggle_drawer(s: &mut State, key: String) {
    clear_inspect(s);
    if !s.open_blocks.remove(&key) {
        s.open_blocks.insert(key);
    }
    ensure_focused_target_valid(s);
}

const DRAWER_BODY_INDENT: f32 = 46.0;

fn drawer_color(kind: AgentStepKind, l: Look) -> rune::Color {
    muted_color(kind.color(l.theme.dark))
}

fn drawer_surface(key: String, kind: AgentStepKind, l: Look) -> El {
    let color = drawer_color(kind, l);
    let fill_alpha = if l.theme.dark { 0.12 } else { 0.14 };
    let border_alpha = if l.theme.dark { 0.22 } else { 0.28 };
    col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .radius(8.0)
        .fill(color.alpha(fill_alpha))
        .border(1.0, color.alpha(border_alpha))
}

fn drawer_divider(kind: AgentStepKind, l: Look) -> El {
    let color = drawer_color(kind, l);
    row()
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .child(
            el().w_full()
                .h(1.0)
                .fill(color.alpha(if l.theme.dark { 0.18 } else { 0.22 })),
        )
}

fn drawer_header(
    key: &str,
    label: String,
    open: bool,
    kind: AgentStepKind,
    l: Look,
) -> El {
    let t = l.theme.t;
    let toggle = key.to_owned();
    let color = drawer_color(kind, l);
    row()
        .key(format!("drawer-{key}"))
        .w_full()
        .min_w(0.0)
        .padding(8.0)
        .gap(8.0)
        .center_y()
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
                .max_lines(1)
                .truncate(),
        )
        .on_press(move |s: &mut State| toggle_drawer(s, toggle.clone()))
        .on_press_with(Mods::ALT, {
            let target = key.to_owned();
            move |s: &mut State, tx: &mut Tx| set_focused_message(s, tx, target.clone())
        })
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
            el().key(format!("thumb-{prefix}-{index}"))
                .size(IMAGE_THUMB_W, IMAGE_THUMB_H)
                .radius(6.0)
                .fill(t.bg)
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
    el().key(key)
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

fn image_overlay_layers<'a>(
    thumb: &'a Image,
    full: Option<(&'a Image, bool)>,
) -> (Option<&'a Image>, &'a Image) {
    match full {
        Some((full, false)) => (Some(thumb), full),
        Some((full, true)) => (None, full),
        None => (None, thumb),
    }
}

fn image_overlay_view(s: &State, l: Look, window_width: f32, window_height: f32) -> Option<El> {
    let overlay = s.image_overlay.as_ref()?;
    let count = overlay.keys.len();
    if count == 0 {
        return None;
    }
    let index = overlay.index.min(count - 1);
    let key = overlay.keys.get(index)?;
    let asset = s.read_images.get(key)?;
    let t = l.theme.t;
    // Keep the full-resolution handle in the element even while it is still decoding: Rune
    // repaints the element's latest pixels when the decode finishes without re-running the view.
    // The thumbnail is only a temporary layer underneath it.
    let (placeholder, picture) = image_overlay_layers(
        &asset.thumb,
        asset.full.as_ref().map(|full| (full, full.is_ready())),
    );
    let sizing = if picture.is_ready() {
        picture
    } else {
        &asset.thumb
    };
    let size = sizing
        .intrinsic_size()
        .or_else(|| {
            sizing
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
        .on_key(
            |s: &mut State, event: &KeyEvent, _tx: &mut Tx| match event.key {
                Key::Left => {
                    step_image_overlay(s, -1);
                    true
                }
                Key::Right => {
                    step_image_overlay(s, 1);
                    true
                }
                _ => false,
            },
        );
    root = root.child(
        el().key("image-overlay-backdrop")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(Color::BLACK.alpha(if l.theme.dark { 0.82 } else { 0.72 }))
            .on_background_press(close_image_overlay)
            .transition(Transition::none()),
    );
    if let Some(placeholder) = placeholder {
        root = root.child(
            el().key("image-overlay-placeholder")
                .absolute(image_x, image_y)
                .size(image_w, image_h)
                .radius(8.0)
                .fill(t.bg)
                .pixels_fit(placeholder.pixels(), SurfaceFit::Fit)
                .no_window_drag()
                .transition(Transition::none()),
        );
    }
    root = root.child(
        el().key("image-overlay-picture")
            .absolute(image_x, image_y)
            .size(image_w, image_h)
            .radius(8.0)
            .fill(if placeholder.is_some() {
                Color::TRANSPARENT
            } else {
                t.bg
            })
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
                overlay_icon_button("image-overlay-next", "Next image", &ICON_CHEVRON_RIGHT, l)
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

/// A collapsed step. Its markdown body is built only while open so large groups stay cheap.
fn drawer(
    key: String,
    label: String,
    open: bool,
    kind: AgentStepKind,
    l: Look,
    width: f32,
    markdown: MarkdownMode,
    markdown_images: &MarkdownImageLookup,
    extra: Option<El>,
    focused: bool,
    inspected: Option<&TextEdit>,
    body: impl FnOnce() -> String,
) -> El {
    let header = drawer_header(&key, label, open || inspected.is_some(), kind, l);
    let mut block = drawer_surface(key.clone(), kind, l).child(header);
    let body = if inspected.is_none() && open {
        Some(body())
    } else {
        None
    };
    let has_body = inspected.is_some()
        || body
            .as_deref()
            .is_some_and(|body| !body.trim().is_empty());
    if extra.is_some() || has_body {
        block = block.child(drawer_divider(kind, l));
    }
    if let Some(extra) = extra {
        block = block.child(
            col()
                .w_full()
                .min_w(0.0)
                .pl(DRAWER_BODY_INDENT)
                .pr(8.0)
                .pt(2.0)
                .pb(8.0)
                .child(extra),
        );
    }
    if let Some(edit) = inspected {
        block = block.child(
            col()
                .w_full()
                .min_w(0.0)
                .pl(DRAWER_BODY_INDENT)
                .pr(12.0)
                .pt(2.0)
                .pb(12.0)
                .child(inspect_field(edit, l)),
        );
    } else if let Some(body) = body
        && !body.trim().is_empty()
    {
        let body_width = (width - DRAWER_BODY_INDENT - 14.0).max(80.0);
        block = block.child(
            col()
                .w_full()
                .min_w(0.0)
                .pl(DRAWER_BODY_INDENT)
                .pr(14.0)
                .pt(2.0)
                .pb(12.0)
                .child(markdown_body(
                    format!("md-{key}"),
                    &body,
                    l,
                    body_width,
                    markdown,
                    markdown_images,
                )),
        );
    }
    if focused {
        block = block.child(focus_ring_overlay(&key, 8.0, l));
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
    if pending.len() == 1 {
        let part = pending[0];
        rows.push(ConversationRow {
            key: key.take().unwrap_or_default(),
            kind: ConversationRowKind::Step {
                message: part.message,
                part: part.part,
            },
        });
        pending.clear();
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

fn first_description_line(message: &SessionMessage) -> Option<&str> {
    message
        .extra
        .get("description")
        .and_then(Value::as_str)
        .and_then(|description| {
            description
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
        })
}

fn synthetic_shell_metadata(message: &SessionMessage) -> Option<&serde_json::Map<String, Value>> {
    let metadata = message.extra.get("metadata")?.as_object()?;
    (metadata.get("source").and_then(Value::as_str) == Some("shell")).then_some(metadata)
}

fn synthetic_subagent_metadata(
    message: &SessionMessage,
) -> Option<&serde_json::Map<String, Value>> {
    let metadata = message.extra.get("metadata")?.as_object()?;
    (metadata.get("source").and_then(Value::as_str) == Some("subagent")).then_some(metadata)
}

fn is_subagent_message(message: &SessionMessage) -> bool {
    message.kind == MessageKind::Subagent
        || (message.kind == MessageKind::Synthetic
            && synthetic_subagent_metadata(message).is_some())
}

fn subagent_label(message: &SessionMessage) -> String {
    let metadata = synthetic_subagent_metadata(message);
    let mut label = "Subagent".to_owned();
    if let Some(line) = first_description_line(message) {
        label.push_str(&format!(" · {}", truncate_chars(line, 48)));
    }
    if let Some(state) = metadata
        .and_then(|metadata| metadata.get("state"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|state| !state.is_empty() && *state != "completed")
    {
        label.push_str(&format!(" · {state}"));
    }
    let agent = metadata
        .and_then(|metadata| metadata.get("agent"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|agent| !agent.is_empty());
    if label == "Subagent"
        && let Some(agent) = agent
    {
        label.push_str(&format!(" · {agent}"));
    }
    label
}

fn subagent_body(message: &SessionMessage) -> String {
    let raw = message.text.as_deref().unwrap_or("");
    background_result_output(raw)
        .filter(|output| !output.trim().is_empty())
        .unwrap_or(raw)
        .to_owned()
}

fn system_label(message: &SessionMessage) -> String {
    described_author("System", message)
}

fn synthetic_label(message: &SessionMessage) -> String {
    if synthetic_subagent_metadata(message).is_some() {
        return subagent_label(message);
    }
    if let Some(metadata) = synthetic_shell_metadata(message) {
        let mut label = "Background shell".to_owned();
        if let Some(line) = first_description_line(message) {
            label.push_str(&format!(" · {}", truncate_chars(line, 48)));
        }
        if metadata.get("timeout").and_then(Value::as_bool) == Some(true) {
            label.push_str(" · timeout");
        } else if let Some(signal) = metadata
            .get("signal")
            .and_then(Value::as_str)
            .filter(|signal| !signal.is_empty())
        {
            label.push_str(&format!(" · {signal}"));
        } else if let Some(exit) = metadata.get("exit").and_then(Value::as_i64) {
            label.push_str(&format!(" · exit {exit}"));
        } else if let Some(state) = metadata
            .get("state")
            .and_then(Value::as_str)
            .filter(|state| !state.is_empty() && *state != "completed")
        {
            label.push_str(&format!(" · {state}"));
        }
        return label;
    }
    match first_description_line(message) {
        Some(line) => format!("Synthetic · {}", truncate_chars(line, 64)),
        None => "Synthetic".to_owned(),
    }
}

fn background_result_output(text: &str) -> Option<&str> {
    let text = text.strip_prefix("<background-result")?;
    let newline = text.find('\n')?;
    if !text[..newline].trim_end().ends_with('>') {
        return None;
    }
    let body = &text[newline + 1..];
    let body = body.strip_suffix("</background-result>").unwrap_or(body);
    Some(body.trim_end_matches('\n'))
}

fn synthetic_body(message: &SessionMessage) -> String {
    let raw = message.text.as_deref().unwrap_or("");
    if synthetic_subagent_metadata(message).is_some() {
        return subagent_body(message);
    }
    if let Some(metadata) = synthetic_shell_metadata(message) {
        let mut out = String::new();
        if let Some(command) = message
            .extra
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|command| !command.is_empty())
        {
            push_section(
                &mut out,
                &format!("**Command**\n\n{}", fence("bash", command)),
            );
        }
        if let Some(output) = background_result_output(raw).filter(|output| !output.is_empty()) {
            push_section(&mut out, &fence("text", output));
        } else if !raw.trim().is_empty() {
            push_section(&mut out, &fence("text", raw));
        }
        if metadata.get("truncated").and_then(Value::as_bool) == Some(true) {
            push_section(&mut out, "_Output truncated._");
        }
        if !out.is_empty() {
            return out;
        }
    }
    raw.to_owned()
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
        push_section(
            &mut out,
            &format!("**Command**\n\n{}", fence("bash", command)),
        );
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
            format!(
                "{}/{}",
                directory.trim_end_matches('/'),
                subpath.trim_start_matches('/')
            )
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
    if let Some(text) = part.text.as_deref().filter(|text| !text.trim().is_empty()) {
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
                                turn_images.extend(read_image_keys(&message.id, part_index, part));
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
                    MessageKind::Subagent => Some((
                        format!("subagent-{}", message.id),
                        ConversationRowKind::Subagent {
                            message: message_index,
                        },
                    )),
                    MessageKind::Synthetic if is_subagent_message(message) => {
                        Some((
                            format!("subagent-{}", message.id),
                            ConversationRowKind::Subagent {
                                message: message_index,
                            },
                        ))
                    }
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
                    MessageKind::Idle if idle_outcome(message) != "succeeded" => Some((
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
            ContentKind::Reasoning => {
                ("Thinking".to_owned(), part.text.clone().unwrap_or_default())
            }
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
                ConversationRowKind::User { message } => messages.get(*message).and_then(|message| {
                    quote::message_metadata(message)
                        .and_then(quote::display_text)
                        .or_else(|| message.text.clone())
                }),
                ConversationRowKind::AssistantText { message, part } => messages
                    .get(*message)
                    .and_then(|message| message.content.get(*part))
                    .and_then(|part| part.text.clone()),
                ConversationRowKind::AssistantOther { message, part } => messages
                    .get(*message)
                    .and_then(|message| message.content.get(*part))
                    .map(assistant_other_body),
                ConversationRowKind::Step { message, part } => messages
                    .get(*message)
                    .and_then(|message| message.content.get(*part))
                    .and_then(step_part_body),
                ConversationRowKind::Group { parts, .. } => Some(group_text(messages, parts)),
                ConversationRowKind::Images { .. } => None,
                ConversationRowKind::Synthetic { message } => {
                    messages.get(*message).map(synthetic_body)
                }
                ConversationRowKind::Subagent { message } => {
                    messages.get(*message).map(subagent_body)
                }
                ConversationRowKind::System { message } => messages
                    .get(*message)
                    .and_then(|message| message.text.clone()),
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
                ConversationRowKind::Idle { message } => messages.get(*message).map(idle_label),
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
    let Some(text) = text else {
        return;
    };
    quote_text(s, tx, &text);
}

fn quote_text(s: &mut State, tx: &mut Tx, text: &str) {
    quote_text_with_source(s, tx, text, None);
}

pub(crate) fn quote_text_with_source(
    s: &mut State,
    tx: &mut Tx,
    text: &str,
    source: Option<Value>,
) {
    let trimmed = text.trim_matches(|ch| ch == '\n' || ch == '\r');
    if trimmed.trim().is_empty() {
        return;
    }
    let (clamped, truncated) = quote::clamp_selection(trimmed);
    if truncated {
        s.notice = Some(format!("Quote trimmed to {} characters", quote::MAX_LEN));
    }
    s.features
        .comments
        .push(quote::PendingComment::quote(clamped, source));
    tx.focus("composer", true);
}

fn quote_file_comment(s: &mut State, path: &str, line: usize, side: &str, comment: &str) {
    let side = match side {
        "old" => Some("deletions".to_owned()),
        _ => Some("additions".to_owned()),
    };
    s.features.comments.push(quote::PendingComment::file(
        path,
        line as u32,
        side,
        comment,
    ));
}

fn target_is_group(messages: &[SessionMessage], target: &str) -> bool {
    conversation_descriptors(messages).iter().any(|descriptor| {
        descriptor.key == target && matches!(descriptor.kind, ConversationRowKind::Group { .. })
    })
}

fn target_is_collapsible_row(messages: &[SessionMessage], target: &str) -> bool {
    conversation_descriptors(messages).iter().any(|descriptor| {
        descriptor.key == target
            && matches!(
                descriptor.kind,
                ConversationRowKind::Step { .. }
                    | ConversationRowKind::Group { .. }
                    | ConversationRowKind::Skill { .. }
                    | ConversationRowKind::Shell { .. }
                    | ConversationRowKind::Compaction { .. }
                    | ConversationRowKind::Subagent { .. }
                    | ConversationRowKind::Synthetic { .. }
                    | ConversationRowKind::System { .. }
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
    let color = muted_color(color);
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

fn step_part_body(part: &MessageContent) -> Option<String> {
    match part.kind {
        ContentKind::Reasoning => Some(part.text.clone().unwrap_or_default()),
        ContentKind::Tool => Some(tool_markdown(part)),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn step_drawer(
    s: &State,
    key: String,
    part_ref: PartRef,
    part: &MessageContent,
    open: bool,
    l: Look,
    width: f32,
    markdown_images: &MarkdownImageLookup,
    focused: bool,
    inspected: Option<&TextEdit>,
) -> Option<El> {
    match part.kind {
        ContentKind::Reasoning => {
            let body = part.text.clone().unwrap_or_default();
            Some(drawer(
                key,
                "Thinking".to_owned(),
                open,
                AgentStepKind::Thinking,
                l,
                width,
                s.settings.markdown,
                markdown_images,
                None,
                focused,
                inspected,
                move || body,
            ))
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
                .then(|| image_thumbnails(s, l, &key, &image_keys, false));
            let body = tool_markdown(part);
            Some(drawer(
                key,
                label,
                open,
                kind,
                l,
                width,
                s.settings.markdown,
                markdown_images,
                extra,
                focused,
                inspected,
                move || body,
            ))
        }
        _ => None,
    }
}

fn sent_comment_card(index: usize, comment: &quote::SentComment, l: Look) -> El {
    let t = l.theme.t;
    let mut card = col()
        .key(format!("sent-comment-{index}"))
        .w_full()
        .min_w(0.0)
        .pl(8.0)
        .gap(2.0);
    match comment {
        quote::SentComment::Quote {
            text: quoted,
            comment,
            source,
        } => {
            let label = source
                .as_ref()
                .and_then(|source| source.get("label").or_else(|| source.get("subject")))
                .and_then(Value::as_str)
                .unwrap_or("Quote");
            card = card
                .child(
                    text(label)
                        .font(l.styles.ui_section)
                        .color(t.text_secondary)
                        .max_lines(1)
                        .truncate(),
                )
                .child(
                    text(quoted.clone())
                        .key(format!("sent-quote-text-{index}"))
                        .font(l.styles.ui_label)
                        .color(t.text)
                        .max_lines(3)
                        .selectable(true)
                        .selection_color(selection_highlight(l))
                        .wrap_anywhere(),
                );
            if let Some(comment) = comment.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
                card = card.child(
                    text(comment.to_owned())
                        .key(format!("sent-quote-comment-{index}"))
                        .font(l.styles.ui_body)
                        .color(t.text)
                        .wrap_anywhere(),
                );
            }
        }
        quote::SentComment::File {
            path,
            lines,
            comment,
            ..
        } => {
            let location = match lines {
                Some((start, end)) if start != end => format!("{path}:{start}-{end}"),
                Some((start, _)) => format!("{path}:{start}"),
                None => path.clone(),
            };
            card = card
                .child(
                    text(location)
                        .font(l.styles.ui_label)
                        .color(l.theme.accent)
                        .max_lines(1)
                        .truncate(),
                )
                .child(
                    text(comment.clone())
                        .key(format!("sent-file-comment-{index}"))
                        .font(l.styles.ui_body)
                        .color(t.text)
                        .wrap_anywhere(),
                );
        }
        quote::SentComment::Note {
            label,
            title,
            subject,
            comment,
            ..
        } => {
            card = card
                .child(
                    text(title.clone().unwrap_or_else(|| subject.clone()))
                        .font(l.styles.ui_label)
                        .color(t.text)
                        .wrap_anywhere(),
                )
                .child(
                    text(format!("{label}: {comment}"))
                        .key(format!("sent-note-comment-{index}"))
                        .font(l.styles.ui_label)
                        .color(t.text)
                        .wrap_anywhere(),
                );
        }
    }
    card.border(1.0, t.card_border).radius(4.0).fill(t.bg)
}

fn sent_comments_column(
    s: &State,
    message_id: &str,
    has_body: bool,
    comments: &[quote::SentComment],
    l: Look,
) -> Option<El> {
    if comments.is_empty() {
        return None;
    }
    const BOUNDED: usize = 5;
    let open = !has_body || comments.len() <= BOUNDED || s.features.sent_quote_more.contains(message_id);
    let shown = if open { comments } else { &comments[..BOUNDED] };
    let mut col_el = col()
        .key("sent-comments")
        .w_full()
        .min_w(0.0)
        .gap(4.0);
    for (index, comment) in shown.iter().enumerate() {
        col_el = col_el.child(sent_comment_card(index, comment, l));
    }
    if !open {
        let id = message_id.to_owned();
        let t = l.theme.t;
        col_el = col_el.child(
            el().key(format!("sent-quotes-show-more-{message_id}"))
                .role("button")
                .label("Show more quotes")
                .min_h(24.0)
                .px(9.0)
                .center()
                .radius(4.0)
                .hover(t.hover)
                .press(t.press)
                .focusable(true)
                .child(text("Show more").font(l.styles.ui_label).color(t.text_secondary))
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.features.sent_quote_more.insert(id.clone());
                }),
        );
    }
    Some(col_el)
}

fn conversation_row(
    s: &State,
    descriptor: &ConversationRow,
    l: Look,
    width: f32,
    markdown_images: &MarkdownImageLookup,
) -> El {
    let row_focused = s.focused_target.as_deref() == Some(descriptor.key.as_str());
    let row_inspected = s.inspect_target.as_deref() == Some(descriptor.key.as_str());
    match &descriptor.kind {
        ConversationRowKind::User { message } => s
            .messages
            .get(*message)
            .and_then(|message| {
                let raw_body = message.text.as_deref()?;
                let metadata = quote::message_metadata(message);
                let sent_comments = metadata.map(quote::parse_comments).unwrap_or_default();
                let display_body = metadata
                    .and_then(quote::display_text)
                    .unwrap_or_else(|| raw_body.to_owned());
                let body = display_body.as_str();
                let message_id = message.id.clone();
                let content_width = (width - 48.0).max(80.0);
                let font_size = s.settings.conversation_size.clamp(10.0, 24.0);
                let is_long = features::prompt_is_long_at(body, content_width, font_size);
                let expanded = s.features.expanded_prompts.contains(&message_id);
                let fold_clip = (is_long && !expanded && !row_inspected)
                    .then(|| l.styles.conversation.line_px() * 8.0);
                let shown = body.to_owned();
                let fold_button = (is_long && !row_inspected).then(|| {
                    let target = descriptor.key.clone();
                    let t = l.theme.t;
                    el().key(format!("prompt-fold-{message_id}"))
                        .role("button")
                        .label(if expanded {
                            "Show less"
                        } else {
                            "Read more"
                        })
                        .min_h(22.0)
                        .px(6.0)
                        .center()
                        .radius(4.0)
                        .hover(t.hover)
                        .focusable(true)
                        .child(
                            text(if expanded { "Show less" } else { "Read more" })
                                .font(l.styles.ui_label)
                                .color(l.theme.accent),
                        )
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            features::toggle_prompt_fold(s, &target);
                        })
                });
                let footer = if sent_comments.is_empty() && fold_button.is_none() {
                    None
                } else {
                    let mut footer = col().w_full().min_w(0.0).gap(6.0);
                    if let Some(comments) = sent_comments_column(
                        s,
                        &message_id,
                        !body.trim().is_empty(),
                        &sent_comments,
                        l,
                    ) {
                        footer = footer.child(comments);
                    }
                    if let Some(button) = fold_button {
                        footer = footer.child(button);
                    }
                    Some(footer)
                };
                Some(bubble(
                    descriptor.key.clone(),
                    "You",
                    &ICON_PERSON,
                    BubbleRole::User,
                    &shown,
                    l,
                    width,
                    s.settings.markdown,
                    markdown_images,
                    row_focused,
                    row_inspected.then_some(&s.inspect_edit),
                    fold_clip,
                    footer,
                ))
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
                    BubbleRole::Assistant,
                    body,
                    l,
                    width,
                    s.settings.markdown,
                    markdown_images,
                    row_focused,
                    row_inspected.then_some(&s.inspect_edit),
                    None,
                    None,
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
                    BubbleRole::Assistant,
                    &body,
                    l,
                    width,
                    s.settings.markdown,
                    markdown_images,
                    row_focused,
                    row_inspected.then_some(&s.inspect_edit),
                    None,
                    None,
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
                let open = s.open_blocks.contains(&descriptor.key) || row_inspected;
                let label = synthetic_label(message);
                let body = synthetic_body(message);
                drawer(
                    descriptor.key.clone(),
                    label,
                    open,
                    AgentStepKind::Synthetic,
                    l,
                    width,
                    s.settings.markdown,
                    markdown_images,
                    None,
                    row_focused,
                    row_inspected.then_some(&s.inspect_edit),
                    move || body,
                )
            })
            .unwrap_or_else(|| el().key(format!("missing-{}", descriptor.key))),
        ConversationRowKind::Subagent { message } => s
            .messages
            .get(*message)
            .map(|message| {
                let open = s.open_blocks.contains(&descriptor.key) || row_inspected;
                let label = subagent_label(message);
                let body = subagent_body(message);
                drawer(
                    descriptor.key.clone(),
                    label,
                    open,
                    AgentStepKind::Subagent,
                    l,
                    width,
                    s.settings.markdown,
                    markdown_images,
                    None,
                    row_focused,
                    row_inspected.then_some(&s.inspect_edit),
                    move || body,
                )
            })
            .unwrap_or_else(|| el().key(format!("missing-{}", descriptor.key))),
        ConversationRowKind::System { message } => s
            .messages
            .get(*message)
            .map(|message| {
                let open = s.open_blocks.contains(&descriptor.key) || row_inspected;
                let label = system_label(message);
                let body = message.text.clone().unwrap_or_default();
                drawer(
                    descriptor.key.clone(),
                    label,
                    open,
                    AgentStepKind::Synthetic,
                    l,
                    width,
                    s.settings.markdown,
                    markdown_images,
                    None,
                    row_focused,
                    row_inspected.then_some(&s.inspect_edit),
                    move || body,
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
                    markdown_images,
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
                    markdown_images,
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
                    markdown_images,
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
                    BubbleRole::Other,
                    &body,
                    l,
                    width,
                    s.settings.markdown,
                    markdown_images,
                    row_focused,
                    row_inspected.then_some(&s.inspect_edit),
                    None,
                    None,
                )
            })
            .unwrap_or_else(|| el().key(format!("missing-{}", descriptor.key))),
        ConversationRowKind::Step {
            message,
            part: part_index,
        } => {
            let open = s.open_blocks.contains(&descriptor.key) || row_inspected;
            s.messages
                .get(*message)
                .and_then(|message| message.content.get(*part_index))
                .and_then(|part| {
                    step_drawer(
                        s,
                        descriptor.key.clone(),
                        PartRef {
                            message: *message,
                            part: *part_index,
                        },
                        part,
                        open,
                        l,
                        width,
                        markdown_images,
                        row_focused,
                        row_inspected.then_some(&s.inspect_edit),
                    )
                })
                .unwrap_or_else(|| el().key(format!("missing-{}", descriptor.key)))
        }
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
            let header = drawer_header(&descriptor.key, label.clone(), open, group_kind, l);
            let mut block =
                drawer_surface(descriptor.key.clone(), group_kind, l).child(header);
            if row_inspected || open {
                block = block.child(drawer_divider(group_kind, l));
            }
            if row_inspected {
                block = block.child(
                    col()
                        .w_full()
                        .min_w(0.0)
                        .pl(DRAWER_BODY_INDENT)
                        .pr(12.0)
                        .pt(2.0)
                        .pb(12.0)
                        .child(inspect_field(&s.inspect_edit, l)),
                );
            } else if open {
                let step_width = (width - DRAWER_BODY_INDENT - 12.0).max(100.0);
                let mut steps = col()
                    .w_full()
                    .min_w(0.0)
                    .gap(4.0)
                    .pl(DRAWER_BODY_INDENT)
                    .pr(12.0)
                    .pt(2.0)
                    .pb(10.0);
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
                    if let Some(step) = step_drawer(
                        s,
                        step_key,
                        *part_ref,
                        part,
                        step_open,
                        l,
                        step_width,
                        markdown_images,
                        step_focused,
                        step_inspected.then_some(&s.inspect_edit),
                    ) {
                        steps = steps.child(step);
                    }
                }
                block = block.child(steps);
            }
            if row_focused {
                block = block.child(focus_ring_overlay(&descriptor.key, 8.0, l));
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
    } else if target_step_parent(&s.messages, &target).is_some() && !s.open_blocks.contains(&target)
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

fn execute_shortcut_action(s: &mut State, action: ShortcutAction, tx: &mut Tx) -> bool {
    match action {
        ShortcutAction::SendMessage => send_prompt(s, tx),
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
        ShortcutAction::NewSession => new_session(s, ""),
        ShortcutAction::ForkSession => fork_focused_or_session(s),
        ShortcutAction::UndoMessage => stage_undo(s),
        ShortcutAction::RedoMessage => clear_redo(s),
        ShortcutAction::CompactSession => compact_current(s),
        ShortcutAction::RenameSession => open_rename_dialog(s, tx),
        ShortcutAction::FindInSession => open_find_dialog(s, "", tx),
        ShortcutAction::OpenTimeline => open_timeline(s),
        ShortcutAction::OpenSessionMenu => open_session_menu(s),
        ShortcutAction::InterruptSession => interrupt_current_session(s),
        ShortcutAction::TogglePromptFold => {
            if let Some(target) = s.focused_target.clone() {
                if !features::toggle_prompt_fold(s, &target) {
                    return false;
                }
            } else {
                return false;
            }
        }
        ShortcutAction::NextTab => {
            if !tabs::cycle_tab_strip(s, 1) {
                return false;
            }
        }
        ShortcutAction::PreviousTab => {
            if !tabs::cycle_tab_strip(s, -1) {
                return false;
            }
        }
        ShortcutAction::NextRecentTab => {
            if !tabs::cycle_recent_tab(s, 1) {
                return false;
            }
        }
        ShortcutAction::PreviousRecentTab => {
            if !tabs::cycle_recent_tab(s, -1) {
                return false;
            }
        }
        ShortcutAction::CloseTab => {
            if !tabs::close_active_tab(s) {
                return false;
            }
        }
        ShortcutAction::OpenCommandPalette => {
            open_command_palette(s, tx);
        }
        ShortcutAction::OpenSearch => {
            search::open_search(s, tx);
        }
        ShortcutAction::OpenFilesPanel => {
            features::open_files_panel(s);
        }
        ShortcutAction::OpenReviewPanel => {
            features::open_review_panel(s);
        }
        ShortcutAction::OpenMediaPanel => {
            open_media_grid(s);
        }
        ShortcutAction::OpenBrainstorm => {
            brainstorm::open_brainstorm(s);
        }
        ShortcutAction::OpenSettings => {
            open_settings(s);
        }
        ShortcutAction::NewDraftTab => {
            tabs::new_draft_tab(s);
        }
        ShortcutAction::ReopenClosedTab => {
            if !tabs::reopen_closed_tab(s) {
                return false;
            }
        }
        ShortcutAction::ReopenClosedWindow => {
            if !tabs::reopen_closed_window(s) {
                return false;
            }
        }
        ShortcutAction::CloseActivePanel => {
            if !panels::close_active(s) {
                return false;
            }
        }
        ShortcutAction::MoveTabLeft => {
            if !tabs::move_active_tab(s, -1) {
                return false;
            }
        }
        ShortcutAction::MoveTabRight => {
            if !tabs::move_active_tab(s, 1) {
                return false;
            }
        }
        ShortcutAction::ExportSession => {
            export_current(s, None);
        }
        ShortcutAction::UsageStatistics => {
            open_stats(s, "");
        }
        ShortcutAction::McpServers => {
            open_mcps(s);
        }
        ShortcutAction::OpenForkDialog => {
            open_fork_dialog(s);
        }
        ShortcutAction::TogglePinCurrentSession => {
            let Some(session_id) = s.open_session.clone() else {
                return false;
            };
            tabs::toggle_pinned(s, &session_id);
        }
        ShortcutAction::ToggleHideCurrentSession => {
            let Some(session_id) = s.open_session.clone() else {
                return false;
            };
            tabs::toggle_hidden(s, &session_id);
        }
        ShortcutAction::ToggleArchiveCurrentSession => {
            let Some(session_id) = s.open_session.clone() else {
                return false;
            };
            let archived = s
                .session
                .as_ref()
                .map(session_is_archived)
                .or_else(|| s.session_meta.get(&session_id).map(|meta| meta.archived))
                .unwrap_or(false);
            archive_session(s, &session_id, !archived);
        }
        ShortcutAction::CyclePanelPlacement => {
            if !panels::cycle_active_panel_placement(s) {
                return false;
            }
        }
        ShortcutAction::UsageLimits => {
            open_usage_limits(s);
        }
    }
    true
}

fn close_command_palette(s: &mut State) {
    s.command_palette_open = false;
    s.command_palette_selected = 0;
    s.command_palette_search = TextEdit::default();
}

fn open_command_palette(s: &mut State, tx: &mut Tx) {
    s.autocomplete.close_popup();
    s.session_options.close_popup();
    s.attachment_menu_open = false;
    s.popup_menu = None;
    clear_inspect(s);
    s.command_palette_open = true;
    s.command_palette_selected = 0;
    s.command_palette_search = TextEdit::default();
    tx.focus_when_shown("command-palette-search", true);
}

fn fuzzy_match_score(query: &str, candidate: &str) -> Option<i32> {
    let query: Vec<char> = query
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    if query.is_empty() {
        return Some(0);
    }
    let candidate_lower: Vec<char> = candidate.chars().flat_map(char::to_lowercase).collect();
    let mut score = 0i32;
    let mut matched = 0usize;
    let mut previous: Option<usize> = None;
    for (index, ch) in candidate_lower.iter().enumerate() {
        if matched >= query.len() {
            break;
        }
        if *ch != query[matched] {
            continue;
        }
        score += 10;
        if previous.is_some_and(|prev| prev + 1 == index) {
            score += 12;
        }
        if index == 0 || !candidate_lower[index - 1].is_alphanumeric() {
            score += 8;
        }
        previous = Some(index);
        matched += 1;
    }
    if matched < query.len() {
        return None;
    }
    let query_text: String = query.iter().collect();
    let candidate_text: String = candidate_lower.iter().collect();
    if candidate_text.contains(&query_text) {
        score += 100;
        if candidate_text.starts_with(&query_text) {
            score += 60;
        }
    }
    score -= candidate.chars().count() as i32 / 4;
    Some(score)
}

fn command_palette_matches(query: &str) -> Vec<ShortcutAction> {
    let mut scored: Vec<(i32, usize, ShortcutAction)> = ShortcutAction::ALL
        .iter()
        .copied()
        .enumerate()
        .filter_map(|(index, action)| {
            fuzzy_match_score(query, action.label()).map(|score| (score, index, action))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, action)| action).collect()
}

fn move_command_palette_selection(s: &mut State, tx: &mut Tx, delta: isize) {
    let count = command_palette_matches(&s.command_palette_search.text).len();
    if count == 0 {
        s.command_palette_selected = 0;
        return;
    }
    let current = s.command_palette_selected.min(count - 1);
    let next = if delta > 0 {
        (current + 1) % count
    } else if current == 0 {
        count - 1
    } else {
        current - 1
    };
    s.command_palette_selected = next;
    let key = format!("command-palette-item-{next}");
    tx.scroll_center_unless_visible_in_instant("command-palette-list", key);
}

fn activate_command_palette_action(s: &mut State, action: ShortcutAction, tx: &mut Tx) {
    close_command_palette(s);
    close_autocomplete(s);
    if !execute_shortcut_action(s, action, tx) {
        tx.focus("composer", true);
    }
}

fn handle_command_palette_key(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    let plain = event.mods.is_empty();
    if plain && event.key == Key::Escape {
        close_command_palette(s);
        tx.focus("composer", true);
        return true;
    }
    if is_ctrl_letter(event, 'p') {
        close_command_palette(s);
        tx.focus("composer", true);
        return true;
    }
    if plain && (event.key == Key::Down || event.key == Key::Up) {
        let delta = if event.key == Key::Down { 1 } else { -1 };
        move_command_palette_selection(s, tx, delta);
        return true;
    }
    if plain && event.key == Key::Enter {
        let matches = command_palette_matches(&s.command_palette_search.text);
        if let Some(action) = matches
            .get(s.command_palette_selected.min(matches.len().saturating_sub(1)))
            .copied()
        {
            activate_command_palette_action(s, action, tx);
        }
        return true;
    }
    // Let the focused search field handle typing and text editing; block everything else
    // from reaching controls or shortcuts behind the palette.
    if tx.text_focused() {
        return false;
    }
    true
}

fn on_key_capture(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    if s.shortcut_capture.is_some() {
        return handle_shortcut_capture_key(s, event);
    }
    if s.features.search.open {
        clear_chord_pending(s);
        return search::handle_key(s, event, tx);
    }
    if s.command_palette_open {
        clear_chord_pending(s);
        return handle_command_palette_key(s, event, tx);
    }
    if s.show_settings
        || s.image_overlay.is_some()
        || s.open_session.is_none()
        || session_modal_open(s)
        || project_dialog_open(s)
    {
        clear_chord_pending(s);
        return false;
    }
    if s.brainstorm.open {
        clear_chord_pending(s);
        if event.key == Key::Escape && event.mods.is_empty() {
            brainstorm::close_brainstorm(s);
            return true;
        }
        return false;
    }
    if event.key == Key::Escape && event.mods.is_empty() {
        if !s.shortcut_chord_pending.is_empty() {
            clear_chord_pending(s);
            return true;
        }
        if let Some(kind) = s.features.floating_panel
            && panels::is_open(s, kind)
        {
            panels::close_panel(s, kind);
            return true;
        }
        for kind in [features::SidePanel::Find, features::SidePanel::Timeline] {
            if panels::is_open(s, kind)
                && panels::placement(s, kind) != panels::PanelPlacement::Overlay
            {
                panels::close_panel(s, kind);
                return true;
            }
        }
    }
    if s.features.inbox_edit.is_some() && event.key == Key::Escape && event.mods.is_empty() {
        features::cancel_inbox_edit(s, tx);
        return true;
    }
    if s.inspect_target.is_some() && event.key == Key::Escape {
        clear_inspect(s);
        tx.focus("messages-scroll", false);
        return true;
    }
    if s.attachment_menu_open && event.key == Key::Escape && event.mods.is_empty() {
        s.attachment_menu_open = false;
        tx.focus("composer", true);
        return true;
    }
    if s.session_options.popup.is_some() && event.key == Key::Escape && event.mods.is_empty() {
        s.session_options.close_popup();
        tx.focus("composer", true);
        return true;
    }
    if s.autocomplete.trigger.is_some() && handle_autocomplete_key(s, event) {
        clear_chord_pending(s);
        return true;
    }
    if is_ctrl_letter(event, 'p') {
        clear_chord_pending(s);
        open_command_palette(s, tx);
        return true;
    }
    let action = match match_shortcut_event(s, event, tx) {
        ShortcutMatch::Action(action) => action,
        ShortcutMatch::Prefix => return true,
        ShortcutMatch::None => return false,
    };
    if action != ShortcutAction::SendMessage {
        close_autocomplete(s);
    }
    if !execute_shortcut_action(s, action, tx) {
        return false;
    }
    true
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
    let markdown_images = s.markdown_image_lookup();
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
                Some(descriptor) => {
                    conversation_row(s, descriptor, l, text_width, &markdown_images)
                }
                None => el(),
            },
        );
    scroll
        .selection_menu(
            |_s: &State, ctx: &SelectionMenuContext, menu: PopupMenu| {
                if ctx.text().trim().is_empty() {
                    menu
                } else {
                    menu.item(PopupItem::new("quote-selection", "Quote in composer"))
                }
            },
            |s: &mut State, id: &str, ctx: &SelectionMenuContext, tx: &mut Tx| {
                if id == "quote-selection" {
                    quote_text(s, tx, ctx.text());
                }
            },
        )
        .child(rows)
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
                if !catalog_ready || (!trigger.query.is_empty() && s.autocomplete.files_pending) {
                    "Searching…"
                } else if s.autocomplete.files_failed {
                    "Could not search files. Keep typing to try again."
                } else {
                    "No matching files, agents, references, or skills"
                }
            }
        };
        return Some(
            panel.child(
                el().key("autocomplete-empty")
                    .min_h(28.0)
                    .px(8.0)
                    .center_y()
                    .child(
                        text(message.to_owned())
                            .font(l.styles.ui_label)
                            .color(t.text_secondary),
                    ),
            ),
        );
    }
    let selected = s.autocomplete.selected.min(candidates.len() - 1);
    for (index, candidate) in candidates.iter().enumerate() {
        let kind = match candidate.kind {
            AutocompleteCandidateKind::Command => "command",
            AutocompleteCandidateKind::BuiltinCommand => "builtin",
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
            .child(text(kind).font(l.styles.ui_label).color(l.theme.accent));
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

fn model_star_button(index: usize, favorite: bool, provider_id: String, id: String, l: Look) -> El {
    let t = l.theme.t;
    el().key(format!("composer-model-star-{index}"))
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
        el().key("composer-option-empty")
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
            for agent in s
                .session_options
                .agents
                .iter()
                .filter(|agent| !agent.hidden && agent.mode.as_deref() != Some("subagent"))
            {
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
                model.enabled && model.kind.as_deref().is_none_or(|kind| kind == "chat")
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
                let star = model_star_button(index, favorite, provider_id.clone(), id.clone(), l);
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
        .child(col().w_full().min_w(0.0).gap(2.0).children(items));
    Some(content.child(list))
}

fn composer_option_chip(
    key: &str,
    label: &str,
    icon_glyph: &'static Icon,
    value: String,
    open: bool,
    l: Look,
    compact: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = l.theme.t;
    let accessible = format!("{label}: {value}");
    let mut chip = row()
        .key(key)
        .role("button")
        .label(accessible)
        .min_w(0.0)
        .min_h(26.0)
        .px(8.0)
        .gap(5.0)
        .center_y()
        .radius(6.0)
        .fill(if open { t.press } else { t.control_track })
        .preserve_focus_on_press(true)
        .hit();
    if compact {
        chip = chip.child(icon(icon_glyph, 14.0).color(t.text_secondary));
    } else {
        chip = chip.child(text(label).font(l.styles.ui_label).color(t.text_secondary));
    }
    chip.child(
        text(value)
            .font(l.styles.ui_label)
            .color(t.text)
            .max_lines(1)
            .truncate(),
    )
    .child(icon(&ICON_ARROW_RIGHT, 12.0).color(if open {
        l.theme.accent
    } else {
        t.text_secondary
    }))
    .on_press(on_press)
}

fn composer_options_bar(s: &State, l: Look, compact: bool) -> El {
    let popup = s.session_options.popup;
    let agent = composer_option_chip(
        "composer-agent",
        "Agent",
        &ICON_PERSON,
        agent_display_label(s),
        popup == Some(ComposerOptionPicker::Agent),
        l,
        compact,
        |s: &mut State, _tx: &mut Tx| toggle_composer_option_popup(s, ComposerOptionPicker::Agent),
    )
    .max_w(if compact { 160.0 } else { 200.0 });
    let model = composer_option_chip(
        "composer-model",
        "Model",
        &ICON_CPU,
        model_display_label(s),
        popup == Some(ComposerOptionPicker::Model),
        l,
        compact,
        |s: &mut State, tx: &mut Tx| {
            toggle_composer_option_popup(s, ComposerOptionPicker::Model);
            if s.session_options.popup == Some(ComposerOptionPicker::Model) {
                tx.focus_when_shown("composer-model-search", false);
            }
        },
    )
    .max_w(if compact { 220.0 } else { 360.0 });
    let thinking = composer_option_chip(
        "composer-thinking",
        "Thinking",
        &ICON_THINKING,
        thinking_display_label(s),
        popup == Some(ComposerOptionPicker::Thinking),
        l,
        compact,
        |s: &mut State, _tx: &mut Tx| {
            toggle_composer_option_popup(s, ComposerOptionPicker::Thinking)
        },
    )
    .max_w(if compact { 140.0 } else { 180.0 });
    let delivery = features::delivery_chip(s, l, compact);
    if compact {
        let chips = row()
            .key("composer-options-content")
            .gap(6.0)
            .center_y()
            .child(agent)
            .child(model)
            .child(thinking)
            .child(delivery);
        return row()
            .key("composer-options")
            .w_full()
            .min_w(0.0)
            .px(12.0)
            .pb(10.0)
            .child(
                row()
                    .key("composer-options-scroll")
                    .w_full()
                    .min_w(0.0)
                    .h(30.0)
                    .scroll_x()
                    .child(chips),
            );
    }
    row()
        .key("composer-options")
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .pb(10.0)
        .gap(6.0)
        .center_y()
        .child(agent)
        .child(model)
        .child(thinking)
        .child(delivery)
}

fn composer_attachment_option(
    key: &str,
    label: &str,
    detail: &str,
    glyph: &'static Icon,
    l: Look,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = l.theme.t;
    row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .w_full()
        .min_w(0.0)
        .min_h(38.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .preserve_focus_on_press(true)
        .hit()
        .child(icon(glyph, 16.0).color(t.text_secondary))
        .child(
            text(label.to_owned())
                .font(l.styles.ui_body)
                .color(t.text)
                .min_w(60.0)
                .max_lines(1)
                .truncate(),
        )
        .child(
            text(detail.to_owned())
                .font(l.styles.ui_label)
                .color(t.text_secondary)
                .grow(1.0)
                .min_w(0.0)
                .max_lines(1)
                .truncate(),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| on_press(s, tx))
}

fn composer_attachment_popup(s: &State, l: Look, fallback_width: f32) -> Option<El> {
    if !s.attachment_menu_open {
        return None;
    }
    let t = l.theme.t;
    let width = rune::memo::layout_with("composer-attachment", |rect| rect[2].to_bits())
        .map(f32::from_bits)
        .filter(|width| width.is_finite() && *width > 0.0)
        .unwrap_or(260.0)
        .max(260.0)
        .min(fallback_width.max(260.0));
    let panel = col()
        .key("composer-attachment-popup")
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
        .anchored_fit("composer-attachment", Side::Top, Align::Start, 6.0)
        .child(composer_attachment_option(
            "composer-attachment-files",
            "Files",
            "Choose any file",
            &ICON_FOLDER,
            l,
            |s, tx| open_attachment_picker(s, tx, false),
        ))
        .child(composer_attachment_option(
            "composer-attachment-images",
            "Images",
            "Choose photos or screenshots",
            &ICON_PICTURE,
            l,
            |s, tx| open_attachment_picker(s, tx, true),
        ));
    Some(panel)
}

fn composer_quotes_bar(s: &State, l: Look) -> Option<El> {
    if s.features.comments.is_empty() {
        return None;
    }
    let t = l.theme.t;
    let mut cards = Vec::new();
    for (index, pending) in s.features.comments.iter().enumerate() {
        let title = match &pending.kind {
            quote::PendingKind::Quote { text, .. } => text
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(80)
                .collect::<String>(),
            quote::PendingKind::File { path, lines, .. } => match lines {
                Some((start, end)) if start != end => format!("{path}:{start}-{end}"),
                Some((start, _)) => format!("{path}:{start}"),
                None => path.clone(),
            },
        };
        let remove = el()
            .key(format!("composer-quote-remove-{index}"))
            .role("button")
            .label(format!("Remove comment {title}"))
            .size(18.0, 18.0)
            .center()
            .radius(4.0)
            .fill(Color::TRANSPARENT)
            .hover(t.hover)
            .press(t.press)
            .focusable(true)
            .child(icon(&ICON_CLOSE, 11.0).color(t.text_secondary))
            .on_press(move |s: &mut State| {
                if index < s.features.comments.len() {
                    s.features.comments.remove(index);
                }
            });
        let input = text_input(&pending.comment, l.styles.ui_label)
            .key(format!("composer-quote-comment-{index}"))
            .label(format!("Comment on {title}"))
            .placeholder("Add a comment…", t.text_secondary)
            .color(t.text)
            .single_line()
            .w_full()
            .min_w(0.0)
            .min_h(28.0)
            .padding(6.0)
            .radius(5.0)
            .fill(t.bg)
            .border(1.0, t.card_border)
            .on_edit(move |s: &mut State| &mut s.features.comments[index].comment);
        cards.push(
            col()
                .key(format!("composer-quote-{index}"))
                .w_full()
                .min_w(0.0)
                .padding(6.0)
                .gap(4.0)
                .radius(6.0)
                .fill(t.control_track)
                .border(1.0, t.card_border)
                .child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .gap(6.0)
                        .center_y()
                        .child(
                            text(if pending.is_quote() {
                                "Quote"
                            } else {
                                "File comment"
                            })
                            .font(l.styles.ui_label)
                            .color(l.theme.accent),
                        )
                        .child(
                            text(title)
                                .font(l.styles.ui_label)
                                .color(t.text)
                                .grow(1.0)
                                .min_w(0.0)
                                .max_lines(1)
                                .truncate(),
                        )
                        .child(remove),
                )
                .child(input),
        );
    }
    Some(
        col()
            .key("composer-quotes")
            .w_full()
            .min_w(0.0)
            .px(12.0)
            .pt(10.0)
            .gap(6.0)
            .child(
                text(format!("Quoting ({})", s.features.comments.len()))
                    .font(l.styles.ui_label)
                    .color(t.text_secondary),
            )
            .children(cards),
    )
}

fn composer_attachment_bar(s: &State, l: Look) -> Option<El> {
    if s.composer_files.is_empty() && s.attachment_loading == 0 {
        return None;
    }
    let t = l.theme.t;
    let mut chips = Vec::new();
    for (index, attachment) in s.composer_files.iter().enumerate() {
        let name = attachment
            .file
            .name
            .clone()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| attachment.file.uri.clone());
        let remove = el()
            .key(format!("composer-attachment-remove-{index}"))
            .role("button")
            .label(format!("Remove {name}"))
            .size(18.0, 18.0)
            .center()
            .radius(4.0)
            .fill(Color::TRANSPARENT)
            .hover(t.hover)
            .press(t.press)
            .focusable(true)
            .child(icon(&ICON_CLOSE, 11.0).color(t.text_secondary))
            .on_press(move |s: &mut State| {
                if index < s.composer_files.len() {
                    let removed = s.composer_files.remove(index);
                    share::forget_attachment(s, &removed.file.uri);
                }
            });
        chips.push(
            row()
                .key(format!("composer-attachment-{index}"))
                .min_h(26.0)
                .px(8.0)
                .gap(5.0)
                .center_y()
                .radius(6.0)
                .fill(t.control_track)
                .child(
                    icon(
                        if attachment.is_image {
                            &ICON_PICTURE
                        } else {
                            &ICON_FOLDER
                        },
                        13.0,
                    )
                    .color(t.text_secondary),
                )
                .child(
                    text(name)
                        .font(l.styles.ui_label)
                        .color(t.text)
                        .max_w(180.0)
                        .max_lines(1)
                        .truncate(),
                )
                .child(remove),
        );
    }
    if s.attachment_loading > 0 {
        chips.push(
            row()
                .key("composer-attachment-loading")
                .min_h(26.0)
                .px(8.0)
                .center_y()
                .radius(6.0)
                .fill(t.control_track)
                .child(
                    text("Attaching…")
                        .font(l.styles.ui_label)
                        .color(t.text_secondary),
                ),
        );
    }
    Some(
        row()
            .key("composer-attachments")
            .w_full()
            .min_w(0.0)
            .px(12.0)
            .pt(10.0)
            .child(
                row()
                    .key("composer-attachments-scroll")
                    .w_full()
                    .min_w(0.0)
                    .h(28.0)
                    .scroll_x()
                    .child(
                        row()
                            .key("composer-attachments-content")
                            .gap(6.0)
                            .center_y()
                            .children(chips),
                    ),
            ),
    )
}

fn syncing_conveyor(l: Look) -> El {
    row()
        .key("sync-conveyor")
        .role("progressbar")
        .label("Syncing with server")
        .w_full()
        .h(3.0)
        .fill(l.theme.accent.alpha(0.16))
        .clip_soft(0.0)
        .child(
            el().key("sync-conveyor-fill")
                .h_full()
                .w_frac(0.25)
                .radius(1.5)
                .fill(l.theme.accent)
                .looping(
                    LoopSpec::slide(1.4, [-1.0, 0.0], [4.0, 0.0])
                        .easing(Easing::LINEAR)
                        .essential(true),
                ),
        )
}

fn composer(s: &State, l: Look, compact: bool) -> El {
    let t = l.theme.t;
    let spans =
        Highlighter::builtin().shared_spans(Some("markdown"), &s.composer.text, &l.theme.syntax, 0);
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
    let action_size = (l.styles.composer.line_px() + 22.0)
        .max(l.styles.ui_label.line_px() + 22.0)
        .max(40.0);
    let attach = el()
        .key("composer-attachment")
        .role("button")
        .label("Attach files".to_owned())
        .size(action_size, action_size)
        .center()
        .radius(8.0)
        .fill(if s.attachment_menu_open {
            t.press
        } else {
            t.control_track
        })
        .hover(t.hover)
        .press(t.press)
        .preserve_focus_on_press(true)
        .focusable(true)
        .hit()
        .child(icon(&ICON_PLUS, 18.0).color(if s.attachment_menu_open {
                l.theme.accent
            } else {
                t.text_secondary
        }))
        .on_press(|s: &mut State, _tx: &mut Tx| toggle_attachment_menu(s));
    let send = el()
        .key("send")
        .role("button")
        .label("Send".to_owned())
        .size(action_size, action_size)
        .center()
        .radius(8.0)
        .fill(l.theme.accent)
        .hover(t.press)
        .press(t.press)
        .preserve_focus_on_press(true)
        .focusable(true)
        .hit()
        .child(icon(&ICON_SEND, 18.0).key("send-icon").color(t.bg))
        .on_press(|s: &mut State, tx: &mut Tx| send_prompt(s, tx));
    let composer_row = row()
        .key("composer-row")
        .w_full()
        .gap(8.0)
        .padding(12.0)
        .center_y()
        .fill(t.card)
        .child(attach)
        .child(field)
        .child(send);
    let mut shell = col().key("composer-shell").w_full().min_w(0.0).fill(t.card);
    if let Some(outbox) = features::outbox_strip(s, l) {
        shell = shell.child(outbox);
    }
    if let Some(banner) = features::editing_inbox_banner(s, l) {
        shell = shell.child(banner);
    }
    if let Some(quotes) = composer_quotes_bar(s, l) {
        shell = shell.child(quotes);
    }
    if let Some(attachments) = composer_attachment_bar(s, l) {
        shell = shell.child(attachments);
    }
    shell = shell
        .child(composer_row)
        .child(composer_options_bar(s, l, compact));
    let mut stack = col().key("composer-stack").w_full().min_w(0.0);
    if is_syncing(s) {
        stack = stack.child(syncing_conveyor(l));
    }
    stack.child(shell)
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

fn session_header_button(
    key: &str,
    label: &str,
    glyph: &'static Icon,
    l: Look,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = l.theme.t;
    el().key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .size(32.0, 32.0)
        .center()
        .radius(6.0)
        .fill(Color::TRANSPARENT)
        .hover(t.hover)
        .press(t.press)
        .focusable(true)
        .child(icon(glyph, 16.0).color(t.text_secondary))
        .on_press(move |s: &mut State, tx: &mut Tx| on_press(s, tx))
}

fn session_worktree_name(s: &State) -> Option<String> {
    let session = s.session.as_ref()?;
    let project = s
        .projects
        .iter()
        .find(|project| project.id == session.project_id)?;
    if session.location.directory == project.canonical {
        return None;
    }
    Some(
        Path::new(&session.location.directory)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| session.location.directory.clone()),
    )
}

fn session_notice_banner(notice: &str, l: Look) -> El {
    let t = l.theme.t;
    let close = el()
        .key("session-notice-close")
        .role("button")
        .label("Dismiss notice".to_owned())
        .size(24.0, 24.0)
        .center()
        .radius(5.0)
        .fill(Color::TRANSPARENT)
        .hover(t.hover)
        .press(t.press)
        .focusable(true)
        .child(icon(&ICON_CLOSE, 13.0).color(t.text_secondary))
        .on_press(|s: &mut State| s.notice = None);
    row()
        .key("session-notice")
        .w_full()
        .min_w(0.0)
        .px(24.0)
        .py(6.0)
        .gap(8.0)
        .center_y()
        .fill(l.theme.accent.alpha(0.10))
        .child(
            text(notice.to_owned())
                .font(l.styles.ui_label)
                .color(t.text)
                .grow(1.0)
                .min_w(0.0)
                .wrap_anywhere(),
        )
        .child(close)
}

fn session_view(s: &State, session_id: &str, l: Look, width: f32, compact: bool) -> El {
    let t = l.theme.t;
    let title = s
        .session
        .as_ref()
        .and_then(|session| session.title.clone())
        .unwrap_or_else(|| session_id.to_owned());
    let worktree_name = session_worktree_name(s);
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
    let brainstorm_button = session_header_button(
        "session-brainstorm-button",
        "Brainstorming workspace",
        &ICON_BRAINSTORM,
        l,
        |s, _tx| brainstorm::open_brainstorm(s),
    );
    let media_button = session_header_button(
        "session-media-button",
        "Session media",
        &ICON_PICTURE,
        l,
        |s, _tx| open_media_grid(s),
    );
    let find_button = session_header_button(
        "session-find-button",
        "Find in session",
        &ICON_SEARCH,
        l,
        |s, tx| open_find_dialog(s, "", tx),
    );
    let timeline_button = session_header_button(
        "session-timeline-button",
        "Timeline",
        &ICON_CLOCK,
        l,
        |s, _tx| open_timeline(s),
    );
    let files_button = session_header_button(
        "session-files-button",
        "Project files",
        &ICON_FOLDER,
        l,
        |s, _tx| features::open_files_panel(s),
    );
    let review_button = session_header_button(
        "session-review-button",
        "Review changes",
        &ICON_WRITE,
        l,
        |s, _tx| features::open_review_panel(s),
    );
    let menu_button = session_header_button(
        "session-menu-button",
        "Session actions",
        &ICON_MORE,
        l,
        |s, _tx| open_session_menu(s),
    );
    let mut title_group = row()
        .key("session-title-group")
        .grow(1.0)
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            text(title)
                .key("session-title-text")
                .font(l.styles.ui_title)
                .color(t.text)
                .min_w(0.0)
                .max_lines(1)
                .truncate(),
        );
    if let Some(worktree_name) = worktree_name {
        title_group = title_group.child(
            row()
                .key("session-worktree-badge")
                .gap(4.0)
                .center_y()
                .px(7.0)
                .py(2.0)
                .radius(5.0)
                .fill(t.bg)
                .border(1.0, t.card_border)
                .child(icon(&ICON_WORKTREE, 12.0).color(t.text_secondary))
                .child(
                    text(worktree_name)
                        .key("session-worktree-name")
                        .font(l.styles.ui_label)
                        .color(t.text_secondary)
                        .max_lines(1),
                ),
        );
    }
    let header = if compact {
        row()
            .key("conversation-header")
            .w_full()
            .min_h(52.0)
            .px(12.0)
            .py(12.0)
            .gap(8.0)
            .center_y()
            .fill(t.card)
            .child(session_header_button(
                "mobile-sessions-button",
                "Sessions",
                &ICON_CHEVRON_LEFT,
                l,
                |s, _tx| s.mobile_drawer_open = true,
            ))
            .child(title_group)
            .child(usage)
            .child(files_button)
            .child(review_button)
            .child(brainstorm_button)
            .child(media_button)
            .child(menu_button)
    } else {
        row()
            .key("conversation-header")
            .w_full()
            .min_h(52.0)
            .px(24.0)
            .py(12.0)
            .gap(8.0)
            .center_y()
            .fill(t.card)
            .child(title_group)
            .child(usage)
            .child(files_button)
            .child(review_button)
            .child(brainstorm_button)
            .child(media_button)
            .child(find_button)
            .child(timeline_button)
            .child(menu_button)
    };
    let mut root = col()
        .key("convo")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(t.bg);
    if let Some(tabs_bar) = tabs::tabs_bar(s, l, width) {
        root = root.child(tabs_bar);
    }
    root = root.child(header);
    if let Some(message_id) = session_revert_message_id(s) {
        let banner_key = format!(
            "{}:{}",
            s.open_session.as_deref().unwrap_or(""),
            message_id
        );
        if s.features.dismissed_revert_banner.as_deref() != Some(banner_key.as_str()) {
            let redo = dialog_button("session-revert-redo", "Redo", false, l, |s, _tx| {
                clear_redo(s)
            });
            let dismiss_key = banner_key.clone();
            let dismiss = el()
                .key("session-revert-dismiss")
                .role("button")
                .label("Dismiss undo banner")
                .size(24.0, 24.0)
                .center()
                .radius(5.0)
                .fill(Color::TRANSPARENT)
                .hover(t.hover)
                .press(t.press)
                .focusable(true)
                .child(icon(&ICON_CLOSE, 13.0).color(t.text_secondary))
                .on_press(move |s: &mut State| {
                    s.features.dismissed_revert_banner = Some(dismiss_key.clone());
                });
            root = root.child(
                row()
                    .key("session-revert-banner")
                    .w_full()
                    .min_w(0.0)
                    .px(24.0)
                    .py(6.0)
                    .gap(10.0)
                    .center_y()
                    .fill(warning_color(l.theme.dark).alpha(0.12))
                    .child(icon(&ICON_CLOCK, 14.0).color(warning_color(l.theme.dark)))
                    .child(
                        text(format!(
                            "Undo staged before message {} · /redo restores messages",
                            truncate_chars(&message_id, 24)
                        ))
                        .font(l.styles.ui_label)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .max_lines(1),
                    )
                    .child(redo)
                    .child(dismiss),
            );
        }
    }
    if let Some(notice) = &s.notice {
        root = root.child(session_notice_banner(notice, l));
    }
    root = root.child(messages_view(s, l, width));
    if session_is_running(s, session_id) {
        root = root.child(agent_working_indicator(l, compact));
    }
    if let Some(cards) = features::prompt_cards(s, l, session_id, width) {
        root = root.child(cards);
    }
    if let Some(inbox) = features::inbox_strip(s, l, session_id) {
        root = root.child(inbox);
    }
    root.child(composer(s, l, compact))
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

fn shortcut_capture_overlay(s: &State, l: Look, ww: f32, wh: f32) -> Option<El> {
    let capture = s.shortcut_capture.as_ref()?;
    let action = capture.action;
    let t = l.theme.t;
    let warning = warning_color(l.theme.dark);
    let candidate = if capture.chords.is_empty() {
        None
    } else {
        Some(ShortcutBinding::from_sequence(capture.chords.clone()))
    };
    let conflicts = candidate
        .as_ref()
        .map(|binding| shortcut_conflicts_for(s, action, binding))
        .unwrap_or_default();
    let current = s.compiled_shortcuts[action.index()]
        .as_ref()
        .map(ShortcutBinding::label)
        .filter(|label| !label.is_empty())
        .unwrap_or_else(|| "Unbound".to_owned());
    let width = (ww - 48.0).max(300.0).min(560.0);
    let x = ((ww - width) * 0.5).max(16.0);
    let y = (wh * 0.20).max(32.0).min((wh - 300.0).max(32.0));

    let mut preview = row()
        .key("shortcut-capture-preview")
        .w_full()
        .min_w(0.0)
        .min_h(64.0)
        .padding(12.0)
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .radius(8.0)
        .fill(t.bg)
        .border(
            1.0,
            if !conflicts.is_empty() {
                warning
            } else {
                l.theme.accent.alpha(0.5)
            },
        );
    if capture.chords.is_empty() {
        preview = preview.child(
            text("Press a key combination or chord sequence…")
                .font(l.styles.ui_body)
                .color(t.text_secondary),
        );
    } else {
        for (index, chord) in capture.chords.iter().enumerate() {
            if index > 0 {
                preview = preview.child(
                    text("then")
                        .font(l.styles.ui_label)
                        .color(t.text_secondary),
                );
            }
            preview = preview.child(
                el().key(format!("shortcut-capture-chord-{index}"))
                    .min_h(30.0)
                    .px(10.0)
                    .py(4.0)
                    .center()
                    .radius(6.0)
                    .fill(t.card)
                    .border(1.0, t.card_border)
                    .child(
                        text(chord.label())
                            .font(l.styles.ui_label)
                            .color(t.text)
                            .max_lines(1),
                    ),
            );
        }
    }

    let mut card = col()
        .key("shortcut-capture-card")
        .role("dialog")
        .label("Record shortcut")
        .absolute(x, y)
        .w(width)
        .min_w(0.0)
        .padding(16.0)
        .gap(12.0)
        .radius(12.0)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(8.0, 24.0, t.shadow)
        .shadow(0.0, 1.0, t.edge)
        .hit()
        .on_background_press(|_: &mut State, _: &mut Tx| {})
        .child(
            text("Record shortcut")
                .font(l.styles.ui_title)
                .color(t.text)
                .w_full(),
        )
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(
                    text(action.label())
                        .font(l.styles.ui_body)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .max_lines(1)
                        .truncate(),
                )
                .child(
                    text(format!("Current: {current}"))
                        .font(l.styles.ui_label)
                        .color(t.text_secondary)
                        .max_lines(1),
                ),
        )
        .child(preview);
    if !conflicts.is_empty() {
        card = card.child(
            row()
                .key("shortcut-capture-conflict")
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .center_y()
                .child(icon(&ICON_WARNING, 14.0).color(warning))
                .child(
                    text(format!("Collides with {}", conflict_names(&conflicts)))
                        .font(l.styles.ui_label)
                        .color(warning)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap_anywhere(),
                ),
        );
    }
    card = card
        .child(
            text("Press keys, then Enter or Save. Backspace removes the last chord; Esc cancels.")
                .font(l.styles.ui_label)
                .color(t.text_secondary)
                .w_full()
                .min_w(0.0)
                .wrap_anywhere(),
        )
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(settings_button(
                    "shortcut-capture-clear",
                    "Clear",
                    false,
                    l,
                    move |s, _tx| save_shortcut_binding(s, action, None),
                ))
                .child(settings_button(
                    "shortcut-capture-default",
                    "Default",
                    false,
                    l,
                    move |s, _tx| reset_shortcut_action(s, action),
                ))
                .child(el().grow(1.0))
                .child(settings_button(
                    "shortcut-capture-cancel",
                    "Cancel",
                    false,
                    l,
                    |s, _tx| cancel_shortcut_capture(s),
                ))
                .child(settings_button(
                    "shortcut-capture-save",
                    "Save",
                    !capture.chords.is_empty(),
                    l,
                    |s, _tx| save_shortcut_capture(s),
                )),
        );

    let mut root = el()
        .key("shortcut-capture-overlay")
        .role("dialog")
        .label("Record shortcut")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .focusable(true)
        .no_focus_ring()
        .instant_changes()
        .transition(Transition::none())
        .modal_tx(true, |s: &mut State, _| cancel_shortcut_capture(s));
    root = root.child(
        el().key("shortcut-capture-backdrop")
            .absolute(0.0, 0.0)
            .w(ww)
            .h(wh)
            .fill(Color::BLACK.alpha(0.45))
            .on_background_press(|s: &mut State, _: &mut Tx| cancel_shortcut_capture(s))
            .transition(Transition::none()),
    );
    root = root.child(card);
    Some(root)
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
            card = card.child(el().h(1.0).mx(12.0).fill(t.separator).a11y_hidden());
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

fn settings_row(key: &str, label: &str, control: El, l: Look, compact: bool) -> El {
    let t = l.theme.t;
    if compact {
        return col()
            .key(format!("settings-row-{key}"))
            .w_full()
            .min_w(0.0)
            .px(12.0)
            .py(10.0)
            .gap(6.0)
            .child(text(label).font(l.styles.ui_body).color(t.text))
            .child(control);
    }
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
    el().key(key.into())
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
        .border(
            1.0,
            if selected {
                l.theme.accent
            } else {
                t.card_border
            },
        )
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
    control_width: f32,
) -> El {
    let current_id = current.unwrap_or(DEFAULT_FONT_ID);
    let current_label = current.unwrap_or(default_label);
    rune_kit::Combobox::new(key, state, options, move |s: &mut State| access(s))
        .label(label)
        .current(Some(current_id))
        .current_label(Some(current_label))
        .placeholder(default_label)
        .search_placeholder("Search installed fonts…")
        .width(control_width)
        .placement(rune_kit::Placement::BottomEnd)
        .on_choose(move |s: &mut State, chosen: &str, tx: &mut Tx| {
            access(s).close();
            let value = (chosen != DEFAULT_FONT_ID).then(|| chosen.to_owned());
            choose(s, value, tx);
        })
        .build(kit, overlays)
}

fn settings_view(s: &State, l: Look, width: f32, compact: bool, overlays: &mut Vec<El>) -> El {
    let t = l.theme.t;
    let kit = settings_kit(l);
    let control_width = if compact {
        (width - 64.0).max(160.0)
    } else {
        0.0
    };
    let font_control_width = if compact { control_width } else { 220.0 };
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
    .width(if compact { control_width } else { 280.0 })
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
            s.settings.theme_mode == ThemeMode::Dark,
            l,
            |s, tx| {
                s.settings.theme_mode = ThemeMode::Dark;
                s.settings.dark = true;
                apply_settings_changes(s, tx);
            },
        ))
        .child(settings_button(
            "theme-light",
            "Light",
            s.settings.theme_mode == ThemeMode::Light,
            l,
            |s, tx| {
                s.settings.theme_mode = ThemeMode::Light;
                s.settings.dark = false;
                apply_settings_changes(s, tx);
            },
        ))
        .child(settings_button(
            "theme-system",
            "System",
            s.settings.theme_mode == ThemeMode::System,
            l,
            |s, tx| {
                s.settings.theme_mode = ThemeMode::System;
                apply_settings_changes(s, tx);
            },
        ));
    let reload = settings_button("themes-reload", "Reload", false, l, |s, tx| {
        reload_themes(s, tx)
    });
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
        settings_row("theme-scheme-row", "Color scheme", scheme, l, compact),
        settings_row("theme-file-row", "Theme file", theme_picker, l, compact),
        settings_row("themes-reload-row", "Theme folder", reload, l, compact),
        settings_row(
            "markdown-mode-row",
            "Markdown rendering",
            markdown_mode,
            l,
            compact,
        ),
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
            compact,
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
            compact,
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
            compact,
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
        font_control_width,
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
        font_control_width,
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
        font_control_width,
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
        font_control_width,
    );
    let font_rows = vec![
        settings_row("ui-font-row", "UI font", ui_font, l, compact),
        settings_row(
            "composer-font-row",
            "Composer font",
            composer_font,
            l,
            compact,
        ),
        settings_row(
            "conversation-font-row",
            "Conversation font",
            conversation_font,
            l,
            compact,
        ),
        settings_row("mono-font-row", "Monospace font", mono_font, l, compact),
    ];

    let mut shortcut_rows = Vec::new();
    if !compact {
        let warning = warning_color(l.theme.dark);
        let mut conflict_pairs: Vec<(ShortcutAction, ShortcutAction)> = Vec::new();
        for (index, left) in ShortcutAction::ALL.iter().copied().enumerate() {
            let Some(left_binding) = s.compiled_shortcuts[left.index()].as_ref() else {
                continue;
            };
            for right in ShortcutAction::ALL.iter().copied().skip(index + 1) {
                if let Some(right_binding) = s.compiled_shortcuts[right.index()].as_ref()
                    && shortcuts_conflict(left_binding, right_binding)
                {
                    conflict_pairs.push((left, right));
                }
            }
        }
        if !conflict_pairs.is_empty() {
            let summary = conflict_pairs
                .iter()
                .map(|(left, right)| format!("{} ↔ {}", left.label(), right.label()))
                .collect::<Vec<_>>()
                .join(" · ");
            let noun = if conflict_pairs.len() == 1 {
                "collision"
            } else {
                "collisions"
            };
            shortcut_rows.push(
                row()
                    .key("shortcut-collisions-summary")
                    .w_full()
                    .min_w(0.0)
                    .px(12.0)
                    .py(8.0)
                    .gap(8.0)
                    .center_y()
                    .fill(warning.alpha(0.10))
                    .child(icon(&ICON_WARNING, 14.0).color(warning))
                    .child(
                        text(format!(
                            "{} shortcut {noun}: {summary}",
                            conflict_pairs.len()
                        ))
                        .font(l.styles.ui_label)
                        .color(warning)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap_anywhere(),
                    ),
            );
        }
        for action in ShortcutAction::ALL {
            let binding = s.compiled_shortcuts[action.index()].as_ref();
            let conflicts = binding
                .map(|binding| shortcut_conflicts_for(s, action, binding))
                .unwrap_or_default();
            let has_conflict = !conflicts.is_empty();
            let recording = s
                .shortcut_capture
                .as_ref()
                .is_some_and(|capture| capture.action == action);
            let binding_label = binding
                .map(ShortcutBinding::label)
                .filter(|label| !label.is_empty())
                .unwrap_or_else(|| "Unbound".to_owned());
            let default_label = match ShortcutBinding::parse(action.default_spec()) {
                Ok(binding) if binding.is_empty() => "Unbound".to_owned(),
                Ok(binding) => binding.label(),
                Err(_) => action.default_spec().to_owned(),
            };
            let mut field = row()
                .key(format!("shortcut-{}", action.id()))
                .role("button")
                .label(format!("Record shortcut for {}", action.label()))
                .w(240.0)
                .min_h(34.0)
                .px(10.0)
                .py(5.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .fill(if recording {
                    l.theme.accent.alpha(0.18)
                } else {
                    t.bg
                })
                .border(
                    1.0,
                    if has_conflict {
                        warning
                    } else if recording {
                        l.theme.accent
                    } else {
                        t.card_border
                    },
                )
                .hover(t.hover)
                .press(t.press)
                .focusable(true)
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    start_shortcut_capture(s, action);
                })
                .child(
                    text(binding_label)
                        .font(l.styles.ui_label)
                        .color(if binding.is_none() {
                            t.text_secondary
                        } else {
                            t.text
                        })
                        .grow(1.0)
                        .min_w(0.0)
                        .max_lines(1)
                        .truncate(),
                )
                .child(
                    text(if recording { "Recording…" } else { "Record" })
                        .font(l.styles.ui_label)
                        .color(if recording {
                            l.theme.accent
                        } else {
                            t.text_secondary
                        }),
                );
            if has_conflict {
                field = field.fill(warning.alpha(0.08));
            }
            let mut control = col().w(240.0).gap(2.0).child(field);
            if has_conflict {
                control = control.child(
                    text(format!("Collides with {}", conflict_names(&conflicts)))
                        .key(format!("shortcut-collision-{}", action.id()))
                        .font(l.styles.ui_label)
                        .color(warning)
                        .w_full()
                        .min_w(0.0)
                        .wrap_anywhere(),
                );
            }
            let mut row_el = row()
                .key(format!("shortcut-row-{}", action.id()))
                .w_full()
                .min_w(0.0)
                .min_h(44.0)
                .px(12.0)
                .py(8.0)
                .radius(6.0)
                .gap(12.0)
                .center_y()
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(text(action.label()).font(l.styles.ui_body).color(t.text))
                        .child(
                            text(format!("Default: {default_label}"))
                                .font(l.styles.ui_label)
                                .color(t.text_secondary),
                        ),
                )
                .child(control);
            if has_conflict {
                row_el = row_el.fill(warning.alpha(0.06));
            }
            shortcut_rows.push(row_el);
        }
    }
    let reset = settings_button("settings-reset", "Reset to defaults", false, l, |s, tx| {
        reset_settings(s, tx)
    });
    let saved_path = text(format!("Saved to {}", settings_path().display()))
        .font(l.styles.ui_label)
        .color(t.text_secondary)
        .grow(1.0)
        .min_w(0.0)
        .wrap_anywhere();
    let footer = if compact {
        col()
            .key("settings-footer")
            .w_full()
            .min_w(0.0)
            .gap(8.0)
            .child(reset)
            .child(saved_path)
    } else {
        row()
            .key("settings-footer")
            .w_full()
            .gap(12.0)
            .center_y()
            .child(reset)
            .child(saved_path)
    };

    let mut panel_options = row()
        .key("panel-placement-options")
        .gap(6.0)
        .flex_wrap();
    for mode in panels::PanelPlacement::ALL {
        let selected = s.settings.panel_placement == mode;
        panel_options = panel_options.child(settings_button(
            format!("panel-placement-{}", mode.id()),
            mode.label(),
            selected,
            l,
            move |s, tx| {
                s.settings.panel_placement = mode;
                apply_settings_changes(s, tx);
            },
        ));
    }
    let panel_rows = vec![settings_row(
        "panel-placement-row",
        "Default opening format",
        panel_options,
        l,
        compact,
    )];
    let mut content = col()
        .key("settings-content")
        .w_full()
        .min_w(0.0)
        .padding(if compact { 16.0 } else { 24.0 })
        .gap(16.0)
        .child(settings_section(
            "appearance",
            "Appearance",
            appearance_rows,
            l,
        ))
        .child(settings_section("panels", "Panels", panel_rows, l))
        .child(settings_section("text-size", "Text size", size_rows, l))
        .child(settings_section("fonts", "Fonts", font_rows, l));
    if !compact {
        let pair_row = settings_row(
            "pair-device-row",
            "Pair another device",
            settings_button("pair-button", "Pair device", false, l, |s, _tx| {
                close_session_dialogs(s);
                s.show_pair = true;
            }),
            l,
            compact,
        );
        content = content.child(settings_section(
            "device-pairing",
            "Device pairing",
            vec![pair_row],
            l,
        ));
        content = content.child(settings_section("shortcuts", "Shortcuts", shortcut_rows, l));
    }
    content = content.child(footer);
    let mut root = col()
        .key("settings-view")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(t.bg);
    if !compact {
        root = root.child(
            row()
                .w_full()
                .min_h(52.0)
                .px(24.0)
                .py(12.0)
                .center_y()
                .fill(t.card)
                .child(
                    text("Settings")
                        .font(l.styles.ui_title)
                        .color(t.text)
                        .max_lines(1),
                ),
        );
    }
    root.child(
        col()
            .key("settings-scroll")
            .w(width)
            .min_w(0.0)
            .shrink()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(content),
    )
}

fn collapse_text(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn dialog_list_row(key: String, title: String, detail: String, l: Look) -> El {
    let t = l.theme.t;
    let mut row_el = row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .min_h(34.0)
        .px(10.0)
        .py(6.0)
        .gap(10.0)
        .center_y()
        .radius(6.0)
        .hover(t.hover)
        .press(t.press)
        .focusable(true)
        .preserve_focus_on_press(true)
        .hit()
        .child(
            text(title)
                .font(l.styles.ui_body)
                .color(t.text)
                .max_lines(1)
                .truncate(),
        );
    if !detail.is_empty() {
        row_el = row_el.child(
            text(detail)
                .font(l.styles.ui_label)
                .color(t.text_secondary)
                .grow(1.0)
                .min_w(0.0)
                .max_lines(1)
                .truncate(),
        );
    } else {
        row_el = row_el.child(el().grow(1.0));
    }
    row_el
}

fn dialog_button(
    key: &str,
    label: &str,
    accent: bool,
    l: Look,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = l.theme.t;
    el().key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .min_h(30.0)
        .px(12.0)
        .py(5.0)
        .center()
        .radius(6.0)
        .fill(if accent { l.theme.accent } else { t.card })
        .border(
            1.0,
            if accent {
                l.theme.accent
            } else {
                t.card_border
            },
        )
        .hover(t.hover)
        .press(t.press)
        .focusable(true)
        .child(
            text(label.to_owned())
                .font(l.styles.ui_label)
                .color(if accent { t.bg } else { t.text }),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| on_press(s, tx))
}

fn modal_root(key: &str, label: &str, _l: Look, ww: f32, wh: f32) -> El {
    let mut root = el()
        .key(key.to_owned())
        .role("dialog")
        .label(label.to_owned())
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .focusable(true)
        .no_focus_ring()
        .instant_changes()
        .transition(Transition::none())
        .modal_tx(true, |s: &mut State, _| close_session_dialogs(s));
    root = root.child(
        el().key(format!("{key}-backdrop"))
            .absolute(0.0, 0.0)
            .w(ww)
            .h(wh)
            .fill(Color::BLACK.alpha(0.80))
            .on_background_press(close_session_dialogs)
            .transition(Transition::none()),
    );
    root
}

fn modal_panel(key: &str, l: Look, ww: f32, wh: f32, width: f32, height: f32) -> El {
    let t = l.theme.t;
    let panel_w = width.min((ww - 48.0).max(240.0));
    let panel_h = height.min((wh - 48.0).max(180.0));
    let x = ((ww - panel_w) * 0.5).max(0.0);
    let y = ((wh - panel_h) * 0.5).max(0.0);
    col()
        .key(key.to_owned())
        .absolute(x, y)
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
        .on_background_press(|_: &mut State, _: &mut Tx| {})
}

fn modal_header(
    key: &str,
    title: &str,
    l: Look,
    close_key: &str,
    on_close: impl Fn(&mut State) + 'static,
) -> El {
    let t = l.theme.t;
    row()
        .key(format!("{key}-header"))
        .w_full()
        .min_w(0.0)
        .min_h(32.0)
        .gap(8.0)
        .center_y()
        .child(
            text(title.to_owned())
                .font(l.styles.ui_title)
                .color(t.text)
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            el().key(close_key.to_owned())
                .role("button")
                .label("Close".to_owned())
                .size(30.0, 30.0)
                .center()
                .radius(6.0)
                .fill(Color::TRANSPARENT)
                .hover(t.hover)
                .press(t.press)
                .focusable(true)
                .child(icon(&ICON_CLOSE, 15.0).color(t.text))
                .on_press(move |s: &mut State| on_close(s)),
        )
}

#[derive(Clone)]
struct FindResult {
    target: String,
    title: String,
    snippet: String,
}

fn find_results(messages: &[SessionMessage], query: &str) -> Vec<FindResult> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let mut results = Vec::new();
    for descriptor in conversation_descriptors(messages) {
        let Some(body) = focus_target_body(messages, &descriptor.key) else {
            continue;
        };
        if body.trim().is_empty() || !body.to_lowercase().contains(&query) {
            continue;
        }
        let title = match &descriptor.kind {
            ConversationRowKind::User { .. } => "You".to_owned(),
            ConversationRowKind::AssistantText { .. }
            | ConversationRowKind::AssistantOther { .. } => "Assistant".to_owned(),
            ConversationRowKind::Step { message, part } => messages
                .get(*message)
                .and_then(|message| message.content.get(*part))
                .map(|part| match part.kind {
                    ContentKind::Reasoning => "Thinking".to_owned(),
                    ContentKind::Tool => tool_label(part),
                    _ => "Step".to_owned(),
                })
                .unwrap_or_else(|| "Step".to_owned()),
            ConversationRowKind::Group { label, .. } => label.clone(),
            ConversationRowKind::Synthetic { .. } => "Synthetic".to_owned(),
            ConversationRowKind::Subagent { .. } => "Subagent".to_owned(),
            ConversationRowKind::System { .. } => "System".to_owned(),
            ConversationRowKind::Skill { .. } => "Skill".to_owned(),
            ConversationRowKind::Shell { .. } => "Shell".to_owned(),
            ConversationRowKind::AgentSwitched { .. } => "Agent".to_owned(),
            ConversationRowKind::ModelSwitched { .. } => "Model".to_owned(),
            ConversationRowKind::LocationSwitched { .. } => "Location".to_owned(),
            ConversationRowKind::Compaction { .. } => "Compaction".to_owned(),
            ConversationRowKind::Idle { .. } => "Turn".to_owned(),
            ConversationRowKind::Other { .. } => "Message".to_owned(),
            ConversationRowKind::Images { .. } => continue,
        };
        let collapsed = collapse_text(&body);
        results.push(FindResult {
            target: descriptor.key,
            title,
            snippet: truncate_chars(&collapsed, 180),
        });
        if results.len() >= 100 {
            break;
        }
    }
    results
}

fn user_message_entries(messages: &[SessionMessage]) -> Vec<(String, String)> {
    messages
        .iter()
        .filter(|message| message.kind == MessageKind::User)
        .filter_map(|message| {
            let text = message.text.as_deref()?.trim();
            if text.is_empty() {
                return None;
            }
            Some((
                message.id.clone(),
                truncate_chars(&collapse_text(text), 120),
            ))
        })
        .collect()
}

fn jump_to_target(s: &mut State, tx: &mut Tx, target: String) {
    close_session_dialogs(s);
    set_focused_message(s, tx, target);
}

fn jump_to_find_result(s: &mut State, tx: &mut Tx, target: String) {
    jump_to_target(s, tx, target);
}

fn jump_first_find_result(s: &mut State, tx: &mut Tx) {
    let query = s.find_edit.text.clone();
    let Some(target) = find_results(&s.messages, &query)
        .first()
        .map(|item| item.target.clone())
    else {
        return;
    };
    jump_to_target(s, tx, target);
}

fn fork_from_dialog(s: &mut State, before: Option<String>) {
    let target = s
        .fork_dialog_session
        .take()
        .or_else(|| s.open_session.clone());
    close_session_dialogs(s);
    let Some(session_id) = target else {
        return;
    };
    fork_session(s, session_id, before);
}

fn format_number(value: f64) -> String {
    if !value.is_finite() {
        return "0".to_owned();
    }
    if value.abs() >= 1_000_000.0 {
        format!("{:.1}M", value / 1_000_000.0)
    } else if value.abs() >= 1_000.0 {
        format!("{:.1}k", value / 1_000.0)
    } else {
        format!("{value:.0}")
    }
}

fn format_cost(value: f64) -> String {
    if value.abs() >= 100.0 {
        format!("${value:.0}")
    } else {
        format!("${value:.2}")
    }
}

fn format_utc(ms: f64) -> String {
    if !ms.is_finite() || ms <= 0.0 {
        return "—".to_owned();
    }
    let total_seconds = (ms / 1000.0).floor() as i64;
    let days = total_seconds.div_euclid(86_400);
    let seconds = total_seconds.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        seconds / 3_600,
        (seconds % 3_600) / 60
    )
}

fn stats_row(key: &str, label: &str, value: String, l: Look) -> El {
    let t = l.theme.t;
    row()
        .key(format!("stats-row-{key}"))
        .w_full()
        .min_w(0.0)
        .min_h(30.0)
        .px(10.0)
        .gap(12.0)
        .center_y()
        .justify_between()
        .child(
            text(label.to_owned())
                .font(l.styles.ui_label)
                .color(t.text_secondary),
        )
        .child(text(value).font(l.styles.ui_body).color(t.text))
}

fn stats_section(key: &str, title: &str, rows: Vec<El>, l: Look) -> El {
    let t = l.theme.t;
    col()
        .key(format!("stats-section-{key}"))
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(
            text(title.to_owned())
                .font(l.styles.ui_section)
                .color(t.text_secondary)
                .ml(4.0),
        )
        .child(
            col()
                .w_full()
                .min_w(0.0)
                .padding(4.0)
                .gap(2.0)
                .radius(8.0)
                .fill(t.bg)
                .border(1.0, t.card_border)
                .children(rows),
        )
}

fn stats_overlay(s: &State, l: Look, ww: f32, wh: f32) -> Option<El> {
    if !s.show_stats {
        return None;
    }
    let t = l.theme.t;
    let mut root = modal_root("session-stats-overlay", "Usage statistics", l, ww, wh);
    let panel = modal_panel(
        "session-stats-dialog",
        l,
        ww,
        wh,
        (ww - 120.0).max(320.0).min(720.0),
        (wh - 80.0).max(220.0).min(720.0),
    );
    let header = modal_header(
        "session-stats",
        "Usage statistics",
        l,
        "session-stats-close",
        |s| s.show_stats = false,
    );
    let mut panel = panel.child(header);
    if s.stats_loading {
        panel = panel.child(note("Loading usage statistics…", l));
    } else if let Some(error) = &s.stats_error {
        panel = panel.child(note(error, l));
    } else if let Some(stats) = &s.stats {
        let scope = s
            .stats_scope
            .as_ref()
            .and_then(|id| s.projects.iter().find(|project| project.id == *id))
            .map(project_label)
            .unwrap_or_else(|| {
                s.stats_scope
                    .clone()
                    .unwrap_or_else(|| "All projects".to_owned())
            });
        let scope_text = if s.stats_scope.is_some() {
            format!("Project · {scope}")
        } else {
            "All projects".to_owned()
        };
        let overview = vec![
            stats_row("sessions", "Sessions", format!("{}", stats.sessions), l),
            stats_row("subagents", "Subagents", format!("{}", stats.subagents), l),
            stats_row("prompts", "Prompts", format!("{}", stats.prompts), l),
            stats_row("steps", "Steps", format!("{}", stats.steps), l),
            stats_row(
                "active-days",
                "Active days",
                format!("{}", stats.active_days),
                l,
            ),
            stats_row("streak", "Streak", format!("{} days", stats.streak), l),
            stats_row("cost", "Cost", format_cost(stats.cost), l),
        ];
        let token_rows = vec![
            stats_row("input", "Input", format_number(stats.tokens.input), l),
            stats_row("output", "Output", format_number(stats.tokens.output), l),
            stats_row(
                "reasoning",
                "Reasoning",
                format_number(stats.tokens.reasoning),
                l,
            ),
            stats_row(
                "cache-read",
                "Cache read",
                format_number(stats.tokens.cache.read),
                l,
            ),
            stats_row(
                "cache-write",
                "Cache write",
                format_number(stats.tokens.cache.write),
                l,
            ),
        ];
        let mut content = col()
            .key("session-stats-content")
            .w_full()
            .min_w(0.0)
            .gap(12.0)
            .child(
                text(format!(
                    "{scope_text} · {} – {}",
                    format_utc(stats.range.from),
                    format_utc(stats.range.to)
                ))
                .font(l.styles.ui_label)
                .color(t.text_secondary),
            )
            .child(stats_section("overview", "Overview", overview, l))
            .child(stats_section("tokens", "Tokens", token_rows, l));
        if !stats.models.is_empty() {
            let mut model_rows = Vec::new();
            for (index, usage) in stats.models.iter().enumerate() {
                let total = usage.tokens.input
                    + usage.tokens.output
                    + usage.tokens.reasoning
                    + usage.tokens.cache.read
                    + usage.tokens.cache.write;
                let label = format!("{}/{}", usage.model.provider_id, usage.model.id);
                model_rows.push(stats_row(
                    &format!("model-{index}"),
                    &label,
                    format!(
                        "{} steps · {} tokens · {}",
                        usage.steps,
                        format_number(total),
                        format_cost(usage.cost)
                    ),
                    l,
                ));
            }
            content = content.child(stats_section("models", "Models", model_rows, l));
        }
        if !stats.activity.is_empty() {
            let mut activity_rows = Vec::new();
            for (index, day) in stats.activity.iter().rev().take(14).enumerate() {
                activity_rows.push(stats_row(
                    &format!("activity-{index}"),
                    &day.date,
                    format!("{} steps", day.steps),
                    l,
                ));
            }
            content = content.child(stats_section(
                "activity",
                "Recent activity",
                activity_rows,
                l,
            ));
        }
        panel = panel.child(
            col()
                .key("session-stats-scroll")
                .w_full()
                .min_w(0.0)
                .shrink()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(content),
        );
    } else {
        panel = panel.child(note("No usage statistics available", l));
    }
    root = root.child(panel);
    Some(root)
}

fn format_percent(value: f64) -> String {
    if !value.is_finite() {
        return "0%".to_owned();
    }
    if (value - value.round()).abs() < 0.05 {
        format!("{}%", value.round() as i64)
    } else {
        format!("{value:.1}%")
    }
}

fn usage_meter_text(meter: &UsageLimitsMeter) -> String {
    format!(
        "{} of limit used{} · resets {}",
        format_percent(meter.percent),
        if meter.limited { " · limit reached" } else { "" },
        format_utc(meter.resets_at)
    )
}

fn usage_limits_overlay(s: &State, l: Look, ww: f32, wh: f32) -> Option<El> {
    if !s.show_usage_limits {
        return None;
    }
    let t = l.theme.t;
    let mut root = modal_root("usage-limits-overlay", "Plan usage", l, ww, wh);
    let panel = modal_panel(
        "usage-limits-dialog",
        l,
        ww,
        wh,
        (ww - 120.0).max(320.0).min(620.0),
        (wh - 100.0).max(220.0).min(620.0),
    );
    let header = modal_header(
        "usage-limits",
        "Plan usage",
        l,
        "usage-limits-close",
        |s| s.show_usage_limits = false,
    );
    let mut panel = panel.child(header);
    if s.usage_limits_loading {
        panel = panel.child(note("Loading plan usage…", l));
    } else if let Some(error) = &s.usage_limits_error {
        panel = panel.child(note(error, l));
    } else if let Some(info) = &s.usage_limits {
        let workspace_name = info
            .workspace
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty());
        let workspace_text = match workspace_name {
            Some(name) => format!("Workspace · {name} · {}", info.workspace.id),
            None => format!("Workspace · {}", info.workspace.id),
        };
        let mut content = col()
            .key("usage-limits-content")
            .w_full()
            .min_w(0.0)
            .gap(12.0)
            .child(
                text(workspace_text)
                    .font(l.styles.ui_label)
                    .color(t.text_secondary)
                    .w_full()
                    .min_w(0.0)
                    .wrap_anywhere(),
            );
        if let Some(go) = &info.go {
            let rows = vec![
                stats_row(
                    "usage-rolling",
                    "Rolling",
                    usage_meter_text(&go.rolling),
                    l,
                ),
                stats_row("usage-weekly", "Weekly", usage_meter_text(&go.weekly), l),
                stats_row(
                    "usage-monthly",
                    "Monthly",
                    usage_meter_text(&go.monthly),
                    l,
                ),
            ];
            content = content.child(stats_section("usage-go", "OpenCode Go", rows, l));
        } else {
            content = content.child(note(
                "No OpenCode Go allowance reported for this workspace",
                l,
            ));
        }
        if !info.budgets.is_empty() {
            let rows = info
                .budgets
                .iter()
                .enumerate()
                .map(|(index, budget)| {
                    stats_row(
                        &format!("usage-budget-{index}"),
                        &format!("Budget {}", index + 1),
                        format!(
                            "{} spent of {} · resets {}",
                            format_cost(budget.spent),
                            format_cost(budget.limit),
                            format_utc(budget.resets_at)
                        ),
                        l,
                    )
                })
                .collect();
            content = content.child(stats_section("usage-budgets", "Console budgets", rows, l));
        }
        panel = panel.child(
            col()
                .key("usage-limits-scroll")
                .w_full()
                .min_w(0.0)
                .shrink()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(content),
        );
    } else {
        panel = panel.child(note(
            "Not signed in to an OpenCode Console workspace",
            l,
        ));
    }
    root = root.child(panel);
    Some(root)
}

fn mcp_status_label(status: &opencode_sdk::McpStatus) -> String {
    match status.status.as_str() {
        "connected" => "connected".to_owned(),
        "pending" => "pending".to_owned(),
        "disabled" => "disabled".to_owned(),
        "failed" => match &status.error {
            Some(error) if !error.is_empty() => format!("failed: {error}"),
            _ => "failed".to_owned(),
        },
        "needs_auth" => match &status.error {
            Some(error) if !error.is_empty() => format!("needs authentication: {error}"),
            _ => "needs authentication".to_owned(),
        },
        other => other.to_owned(),
    }
}

fn mcp_status_color(status: &opencode_sdk::McpStatus, l: Look) -> Color {
    match status.status.as_str() {
        "connected" => rune::oklch(if l.theme.dark { 0.78 } else { 0.48 }, 0.14, 145.0),
        "failed" => error_color(l.theme.dark),
        "needs_auth" | "pending" => warning_color(l.theme.dark),
        _ => l.theme.t.text_secondary,
    }
}

fn mcps_overlay(s: &State, l: Look, ww: f32, wh: f32) -> Option<El> {
    if !s.show_mcps {
        return None;
    }
    let t = l.theme.t;
    let mut root = modal_root("session-mcps-overlay", "MCP servers", l, ww, wh);
    let panel = modal_panel(
        "session-mcps-dialog",
        l,
        ww,
        wh,
        (ww - 160.0).max(320.0).min(620.0),
        (wh - 100.0).max(220.0).min(600.0),
    );
    let header = modal_header(
        "session-mcps",
        "MCP servers",
        l,
        "session-mcps-close",
        |s| s.show_mcps = false,
    );
    let mut panel = panel.child(header);
    if s.mcps_loading {
        panel = panel.child(note("Loading MCP servers…", l));
    } else if let Some(error) = &s.mcps_error {
        panel = panel.child(note(error, l));
    } else if let Some(servers) = &s.mcp_servers {
        if servers.is_empty() {
            panel = panel.child(note("No MCP servers configured", l));
        } else {
            let list = col()
                .key("session-mcps-list")
                .w_full()
                .min_w(0.0)
                .gap(4.0)
                .children(servers.iter().enumerate().map(|(index, server)| {
                    let color = mcp_status_color(&server.status, l);
                    let mut item = col()
                        .key(format!("mcp-server-{index}"))
                        .w_full()
                        .min_w(0.0)
                        .padding(10.0)
                        .gap(3.0)
                        .radius(6.0)
                        .fill(t.bg)
                        .border(1.0, t.card_border)
                        .child(
                            row()
                                .w_full()
                                .min_w(0.0)
                                .gap(8.0)
                                .center_y()
                                .child(
                                    text(server.name.clone())
                                        .font(l.styles.ui_body)
                                        .color(t.text)
                                        .grow(1.0)
                                        .min_w(0.0)
                                        .max_lines(1)
                                        .truncate(),
                                )
                                .child(
                                    text(mcp_status_label(&server.status))
                                        .font(l.styles.ui_label)
                                        .color(color),
                                ),
                        );
                    if let Some(title) = &server.title
                        && !title.trim().is_empty()
                    {
                        item = item.child(
                            text(title.clone())
                                .font(l.styles.ui_label)
                                .color(t.text_secondary)
                                .wrap_anywhere()
                                .w_full()
                                .min_w(0.0),
                        );
                    }
                    if let Some(integration) = &server.integration_id
                        && !integration.trim().is_empty()
                    {
                        item = item.child(
                            text(format!("Integration · {integration}"))
                                .font(l.styles.ui_label)
                                .color(t.text_secondary)
                                .wrap_anywhere()
                                .w_full()
                                .min_w(0.0),
                        );
                    }
                    item
                }));
            panel = panel.child(
                col()
                    .key("session-mcps-scroll")
                    .w_full()
                    .min_w(0.0)
                    .shrink()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .child(list),
            );
        }
    } else {
        panel = panel.child(note("No MCP servers configured", l));
    }
    root = root.child(panel);
    Some(root)
}

fn project_create_overlay(s: &State, l: Look, ww: f32, wh: f32) -> Option<El> {
    if !s.project_create_open {
        return None;
    }
    let t = l.theme.t;
    let mut root = modal_root("project-create-overlay", "New project", l, ww, wh);
    let panel = modal_panel(
        "project-create-dialog",
        l,
        ww,
        wh,
        (ww - 120.0).max(320.0).min(560.0),
        460.0,
    );
    let header = modal_header(
        "project-create",
        "New project",
        l,
        "project-create-close",
        |s| close_project_create_dialog(s),
    );
    let path_input = text_input(&s.project_create_path, l.styles.ui_body)
        .key("project-create-path")
        .label("Directory path")
        .placeholder("Server directory path", t.text_secondary)
        .color(t.text)
        .single_line()
        .grow(1.0)
        .min_w(0.0)
        .h(34.0)
        .padding(8.0)
        .radius(6.0)
        .fill(t.bg)
        .border(1.0, t.card_border)
        .on_edit(|s: &mut State| &mut s.project_create_path)
        .on_submit(|s: &mut State, _tx: &mut Tx| browse_project_path_input(s));
    let nav = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(path_input)
        .child(dialog_button(
            "project-create-up",
            "Up",
            false,
            l,
            |s, _tx| {
                if let Some(parent) = parent_directory(&s.project_create_browse_path) {
                    start_browse_project_directory(s, parent);
                }
            },
        ))
        .child(dialog_button(
            "project-create-go",
            "Go",
            false,
            l,
            |s, _tx| browse_project_path_input(s),
        ));
    let mut list = col()
        .key("project-create-list")
        .w_full()
        .min_w(0.0)
        .gap(2.0);
    if s.project_create_loading_path.is_some() {
        list = list.child(note("Loading…", l).key("project-create-loading"));
    }
    if s.project_create_entries.is_empty()
        && s.project_create_loading_path.is_none()
        && s.project_create_error.is_none()
    {
        list = list.child(note("No subdirectories", l).key("project-create-empty"));
    }
    for (index, entry) in s.project_create_entries.iter().enumerate() {
        let name = directory_name(&entry.path);
        let label = if name.is_empty() {
            entry.path.clone()
        } else {
            name
        };
        let child_path = join_directory_child(&s.project_create_browse_path, &entry.path);
        list = list.child(
            row()
                .key(format!("project-create-dir-{index}"))
                .role("button")
                .label(format!("Open {label}"))
                .w_full()
                .min_w(0.0)
                .min_h(34.0)
                .px(8.0)
                .py(5.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .press(t.press)
                .focusable(true)
                .preserve_focus_on_press(true)
                .child(icon(&ICON_FOLDER, 14.0).color(t.text_secondary))
                .child(
                    text(label)
                        .font(l.styles.ui_body)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .max_lines(1)
                        .truncate(),
                )
                .child(icon(&ICON_CHEVRON_RIGHT, 12.0).color(t.text_secondary))
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    start_browse_project_directory(s, child_path.clone());
                }),
        );
    }
    let mut content = col()
        .key("project-create-content")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .shrink()
        .grow(1.0)
        .min_h(0.0)
        .child(
            text("Browse directories on the server and select where to create the project. A new session opens in the selected directory.")
                .font(l.styles.ui_label)
                .color(t.text_secondary)
                .wrap_anywhere()
                .w_full()
                .min_w(0.0),
        )
        .child(nav);
    if let Some(error) = &s.project_create_error {
        content = content.child(
            text(error.clone())
                .key("project-create-error")
                .font(l.styles.ui_label)
                .color(error_color(l.theme.dark))
                .wrap_anywhere()
                .w_full()
                .min_w(0.0),
        );
    }
    content = content.child(
        col()
            .key("project-create-dir-scroll")
            .w_full()
            .min_w(0.0)
            .shrink()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(list),
    );
    let buttons = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(el().grow(1.0))
        .child(dialog_button(
            "project-create-cancel",
            "Cancel",
            false,
            l,
            |s, _tx| close_project_create_dialog(s),
        ))
        .child(dialog_button(
            "project-create-confirm",
            "Create project",
            true,
            l,
            confirm_create_project,
        ));
    let panel = panel.child(header).child(content).child(buttons);
    root = root.child(panel);
    Some(root)
}

fn worktree_create_overlay(s: &State, l: Look, ww: f32, wh: f32) -> Option<El> {
    if !s.worktree_create_open {
        return None;
    }
    let t = l.theme.t;
    let mut root = modal_root("worktree-create-overlay", "Name worktree", l, ww, wh);
    let panel = modal_panel(
        "worktree-create-dialog",
        l,
        ww,
        wh,
        (ww - 120.0).max(320.0).min(440.0),
        230.0,
    );
    let header = modal_header(
        "worktree-create",
        "Name worktree",
        l,
        "worktree-create-close",
        |s| {
            s.worktree_create_open = false;
            s.worktree_create_error = None;
        },
    );
    let project_text = s
        .worktree_create_project
        .as_ref()
        .and_then(|project_id| {
            s.projects
                .iter()
                .find(|project| project.id == *project_id)
                .map(project_label)
        })
        .unwrap_or_default();
    let name = text_input(&s.worktree_create_name, l.styles.ui_body)
        .key("worktree-create-name")
        .label("Worktree name")
        .placeholder("Worktree name", t.text_secondary)
        .color(t.text)
        .single_line()
        .w_full()
        .min_w(0.0)
        .h(34.0)
        .padding(8.0)
        .radius(6.0)
        .fill(t.bg)
        .border(1.0, t.card_border)
        .on_edit(|s: &mut State| &mut s.worktree_create_name)
        .on_submit(|s: &mut State, tx: &mut Tx| confirm_create_worktree(s, tx));
    let mut content = col()
        .key("worktree-create-content")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .shrink()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default());
    if !project_text.is_empty() {
        content = content.child(
            text(project_text)
                .font(l.styles.ui_label)
                .color(t.text_secondary)
                .wrap_anywhere()
                .w_full()
                .min_w(0.0),
        );
    }
    content = content.child(name).child(
        text("Leave blank to generate a name. A new blank session opens in the worktree.")
            .font(l.styles.ui_label)
            .color(t.text_secondary)
            .wrap_anywhere()
            .w_full()
            .min_w(0.0),
    );
    if let Some(error) = &s.worktree_create_error {
        content = content.child(
            text(error.clone())
                .font(l.styles.ui_label)
                .color(error_color(l.theme.dark))
                .wrap_anywhere()
                .w_full()
                .min_w(0.0),
        );
    }
    let buttons = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(dialog_button(
            "worktree-create-generate",
            "Generate name",
            false,
            l,
            |s, tx| {
                let name = generate_worktree_name();
                let end = name.len();
                s.worktree_create_name = TextEdit::new(name);
                s.worktree_create_name.set_caret(end);
                tx.focus("worktree-create-name", false);
            },
        ))
        .child(el().grow(1.0))
        .child(dialog_button(
            "worktree-create-cancel",
            "Cancel",
            false,
            l,
            |s, _tx| {
                s.worktree_create_open = false;
                s.worktree_create_error = None;
            },
        ))
        .child(dialog_button(
            "worktree-create-confirm",
            "Create worktree",
            true,
            l,
            confirm_create_worktree,
        ));
    let panel = panel.child(header).child(content).child(buttons);
    root = root.child(panel);
    Some(root)
}

fn worktree_remove_overlay(s: &State, l: Look, ww: f32, wh: f32) -> Option<El> {
    if !s.worktree_remove_open {
        return None;
    }
    let t = l.theme.t;
    let mut root = modal_root("worktree-remove-overlay", "Remove worktree", l, ww, wh);
    let panel = modal_panel(
        "worktree-remove-dialog",
        l,
        ww,
        wh,
        (ww - 120.0).max(340.0).min(500.0),
        290.0,
    );
    let header = modal_header(
        "worktree-remove",
        "Remove worktree",
        l,
        "worktree-remove-close",
        close_worktree_remove_dialog,
    );
    let directory = s.worktree_remove_directory.clone().unwrap_or_default();
    let mut content = col()
        .key("worktree-remove-content")
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .shrink()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(
            text("Remove this worktree and its saved inventory entry?")
                .font(l.styles.ui_body)
                .color(t.text)
                .wrap_anywhere()
                .w_full()
                .min_w(0.0),
        )
        .child(
            text(directory)
                .font(l.styles.ui_label)
                .color(t.text_secondary)
                .wrap_anywhere()
                .w_full()
                .min_w(0.0),
        );
    if s.worktree_remove_force {
        content = content.child(
            text("This worktree has local changes. Force removal will discard them.")
                .font(l.styles.ui_label)
                .color(warning_color(l.theme.dark))
                .wrap_anywhere()
                .w_full()
                .min_w(0.0),
        );
    }
    if let Some(error) = &s.worktree_remove_error {
        content = content.child(
            text(error.clone())
                .font(l.styles.ui_label)
                .color(error_color(l.theme.dark))
                .wrap_anywhere()
                .w_full()
                .min_w(0.0),
        );
    }
    let buttons = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .justify_end()
        .child(dialog_button(
            "worktree-remove-cancel",
            "Cancel",
            false,
            l,
            |s, _tx| close_worktree_remove_dialog(s),
        ))
        .child(dialog_button(
            "worktree-remove-confirm",
            if s.worktree_remove_force {
                "Force remove"
            } else {
                "Remove"
            },
            true,
            l,
            confirm_remove_worktree,
        ));
    let panel = panel.child(header).child(content).child(buttons);
    root = root.child(panel);
    Some(root)
}

fn close_worktree_remove_dialog(s: &mut State) {
    s.worktree_remove_open = false;
    s.worktree_remove_project = None;
    s.worktree_remove_directory = None;
    s.worktree_remove_force = false;
    s.worktree_remove_error = None;
}

fn worktree_dialog_overlay(s: &State, l: Look, ww: f32, wh: f32) -> Option<El> {
    if let Some(overlay) = worktree_create_overlay(s, l, ww, wh) {
        return Some(overlay);
    }
    worktree_remove_overlay(s, l, ww, wh)
}

fn rename_overlay(s: &State, l: Look, ww: f32, wh: f32) -> Option<El> {
    if !s.rename_open {
        return None;
    }
    let t = l.theme.t;
    let mut root = modal_root("session-rename-overlay", "Rename session", l, ww, wh);
    let panel = modal_panel("session-rename-dialog", l, ww, wh, 460.0, 190.0);
    let header = modal_header(
        "session-rename",
        "Rename session",
        l,
        "session-rename-close",
        |s| s.rename_open = false,
    );
    let input = text_input(&s.rename_edit, l.styles.ui_body)
        .key("session-rename-input")
        .label("Session title")
        .placeholder("Session title", t.text_secondary)
        .color(t.text)
        .single_line()
        .w_full()
        .min_w(0.0)
        .h(34.0)
        .padding(8.0)
        .radius(6.0)
        .fill(t.bg)
        .border(1.0, t.card_border)
        .on_edit(|s: &mut State| &mut s.rename_edit)
        .on_submit(|s: &mut State, tx: &mut Tx| confirm_rename(s, tx));
    let buttons = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .justify_end()
        .child(dialog_button(
            "session-rename-cancel",
            "Cancel",
            false,
            l,
            |s, _tx| s.rename_open = false,
        ))
        .child(dialog_button(
            "session-rename-confirm",
            "Rename",
            true,
            l,
            confirm_rename,
        ));
    let panel = panel.child(header).child(input).child(buttons);
    root = root.child(panel);
    Some(root)
}

fn fork_overlay(s: &State, l: Look, ww: f32, wh: f32) -> Option<El> {
    if !s.fork_dialog_open {
        return None;
    }
    let t = l.theme.t;
    let mut root = modal_root("session-fork-overlay", "Fork session", l, ww, wh);
    let panel = modal_panel(
        "session-fork-dialog",
        l,
        ww,
        wh,
        (ww - 160.0).max(320.0).min(560.0),
        (wh - 100.0).max(240.0).min(600.0),
    );
    let header = modal_header(
        "session-fork",
        "Fork session",
        l,
        "session-fork-close",
        |s| {
            s.fork_dialog_open = false;
            s.fork_dialog_session = None;
            s.fork_dialog_messages.clear();
        },
    );
    let mut list = col()
        .key("session-fork-list")
        .w_full()
        .min_w(0.0)
        .gap(2.0)
        .child(
            dialog_list_row(
                "session-fork-full".to_owned(),
                "Full session".to_owned(),
                "Copy complete history".to_owned(),
                l,
            )
            .on_press(|s: &mut State, _tx: &mut Tx| fork_from_dialog(s, None)),
        );
    let target_is_open = s
        .fork_dialog_session
        .as_deref()
        .is_none_or(|target| s.open_session.as_deref() == Some(target));
    let entries = if target_is_open {
        user_message_entries(&s.messages)
    } else {
        user_message_entries(&s.fork_dialog_messages)
    };
    let loading = !target_is_open
        && s.fork_dialog_session.as_deref().is_some_and(|target| {
            s.pending
                .values()
                .any(|request| matches!(request, Request::Messages(id) if id == target))
        });
    if loading {
        list = list.child(
            text("Loading messages…")
                .key("session-fork-loading")
                .font(l.styles.ui_label)
                .color(t.text_secondary)
                .px(12.0)
                .py(8.0),
        );
    }
    for (index, (message_id, snippet)) in entries.into_iter().rev().enumerate() {
        list = list.child(
            dialog_list_row(
                format!("session-fork-message-{index}"),
                "Before message".to_owned(),
                snippet,
                l,
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                fork_from_dialog(s, Some(message_id.clone()))
            }),
        );
    }
    let panel = panel.child(header).child(
        col()
            .key("session-fork-scroll")
            .w_full()
            .min_w(0.0)
            .shrink()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(list),
    );
    root = root.child(panel);
    Some(root)
}

fn session_menu_overlay(s: &State, l: Look, ww: f32, wh: f32) -> Option<El> {
    if !s.session_menu_open {
        return None;
    }
    let t = l.theme.t;
    let mut root = modal_root("session-menu-overlay", "Session actions", l, ww, wh);
    let panel = modal_panel(
        "session-menu-dialog",
        l,
        ww,
        wh,
        360.0,
        (wh - 80.0).max(260.0).min(640.0),
    );
    let header = modal_header(
        "session-menu",
        "Session actions",
        l,
        "session-menu-close",
        |s| s.session_menu_open = false,
    );
    let focused_message = focused_target_message_id(s);
    let has_revert = session_revert_message_id(s).is_some();
    let mut items: Vec<(&str, String, El)> = Vec::new();
    items.push((
        "new",
        "New session".to_owned(),
        dialog_list_row(
            "session-menu-new".to_owned(),
            "New session".to_owned(),
            "In this project".to_owned(),
            l,
        )
        .on_press(|s: &mut State, _tx: &mut Tx| {
            close_session_dialogs(s);
            new_session(s, "");
        }),
    ));
    items.push((
        "fork",
        "Fork session".to_owned(),
        dialog_list_row(
            "session-menu-fork".to_owned(),
            "Fork session…".to_owned(),
            "Choose a boundary".to_owned(),
            l,
        )
        .on_press(|s: &mut State, _tx: &mut Tx| {
            close_session_dialogs(s);
            s.fork_dialog_open = true;
        }),
    ));
    if let Some(message) = &focused_message {
        items.push((
            "fork-focused",
            "Fork from focused message".to_owned(),
            dialog_list_row(
                "session-menu-fork-focused".to_owned(),
                "Fork from focused message".to_owned(),
                truncate_chars(message, 20),
                l,
            )
            .on_press(|s: &mut State, _tx: &mut Tx| {
                close_session_dialogs(s);
                fork_focused_or_session(s);
            }),
        ));
    }
    items.push((
        "rename",
        "Rename session".to_owned(),
        dialog_list_row(
            "session-menu-rename".to_owned(),
            "Rename session".to_owned(),
            String::new(),
            l,
        )
        .on_press(|s: &mut State, tx: &mut Tx| open_rename_dialog(s, tx)),
    ));
    items.push((
        "undo",
        "Undo previous message".to_owned(),
        dialog_list_row(
            "session-menu-undo".to_owned(),
            "Undo previous message".to_owned(),
            String::new(),
            l,
        )
        .on_press(|s: &mut State, _tx: &mut Tx| {
            close_session_dialogs(s);
            stage_undo(s);
        }),
    ));
    items.push((
        "redo",
        "Redo".to_owned(),
        dialog_list_row(
            "session-menu-redo".to_owned(),
            "Redo".to_owned(),
            if has_revert {
                "Restore messages".to_owned()
            } else {
                String::new()
            },
            l,
        )
        .on_press(|s: &mut State, _tx: &mut Tx| {
            close_session_dialogs(s);
            clear_redo(s);
        }),
    ));
    items.push((
        "compact",
        "Compact session".to_owned(),
        dialog_list_row(
            "session-menu-compact".to_owned(),
            "Compact session".to_owned(),
            String::new(),
            l,
        )
        .on_press(|s: &mut State, _tx: &mut Tx| {
            close_session_dialogs(s);
            compact_current(s);
        }),
    ));
    items.push((
        "export",
        "Export session".to_owned(),
        dialog_list_row(
            "session-menu-export".to_owned(),
            "Export session".to_owned(),
            String::new(),
            l,
        )
        .on_press(|s: &mut State, _tx: &mut Tx| {
            close_session_dialogs(s);
            export_current(s, None);
        }),
    ));
    items.push((
        "timeline",
        "Timeline".to_owned(),
        dialog_list_row(
            "session-menu-timeline".to_owned(),
            "Timeline".to_owned(),
            String::new(),
            l,
        )
        .on_press(|s: &mut State, _tx: &mut Tx| open_timeline(s)),
    ));
    items.push((
        "find",
        "Find in session".to_owned(),
        dialog_list_row(
            "session-menu-find".to_owned(),
            "Find in session".to_owned(),
            String::new(),
            l,
        )
        .on_press(|s: &mut State, tx: &mut Tx| open_find_dialog(s, "", tx)),
    ));
    items.push((
        "stats",
        "Usage statistics".to_owned(),
        dialog_list_row(
            "session-menu-stats".to_owned(),
            "Usage statistics".to_owned(),
            String::new(),
            l,
        )
        .on_press(|s: &mut State, _tx: &mut Tx| open_stats(s, "")),
    ));
    items.push((
        "mcps",
        "MCP servers".to_owned(),
        dialog_list_row(
            "session-menu-mcps".to_owned(),
            "MCP servers".to_owned(),
            String::new(),
            l,
        )
        .on_press(|s: &mut State, _tx: &mut Tx| open_mcps(s)),
    ));
    items.push((
        "files",
        "Project files".to_owned(),
        dialog_list_row(
            "session-menu-files".to_owned(),
            "Project files".to_owned(),
            "Tree, previews and media".to_owned(),
            l,
        )
        .on_press(|s: &mut State, _tx: &mut Tx| features::open_files_panel(s)),
    ));
    items.push((
        "review",
        "Review changes".to_owned(),
        dialog_list_row(
            "session-menu-review".to_owned(),
            "Review changes".to_owned(),
            "Diffs, line comments, apply/revert".to_owned(),
            l,
        )
        .on_press(|s: &mut State, _tx: &mut Tx| features::open_review_panel(s)),
    ));
    items.push((
        "search",
        "Search sessions and commands".to_owned(),
        dialog_list_row(
            "session-menu-search".to_owned(),
            "Search".to_owned(),
            "Sessions, commands, projects, archived".to_owned(),
            l,
        )
        .on_press(|s: &mut State, tx: &mut Tx| search::open_search(s, tx)),
    ));
    items.push((
        "reopen-tab",
        "Reopen closed tab".to_owned(),
        dialog_list_row(
            "session-menu-reopen-tab".to_owned(),
            "Reopen closed tab".to_owned(),
            String::new(),
            l,
        )
        .on_press(|s: &mut State, _tx: &mut Tx| {
            let _ = tabs::reopen_closed_tab(s);
        }),
    ));
    items.push((
        "reopen-window",
        "Reopen closed window".to_owned(),
        dialog_list_row(
            "session-menu-reopen-window".to_owned(),
            "Reopen closed window".to_owned(),
            String::new(),
            l,
        )
        .on_press(|s: &mut State, _tx: &mut Tx| {
            let _ = tabs::reopen_closed_window(s);
        }),
    ));
    let _ = (t, &items);
    let list = col()
        .key("session-menu-list")
        .w_full()
        .min_w(0.0)
        .gap(2.0)
        .children(items.into_iter().map(|(_, _, el)| el));
    let panel = panel.child(header).child(
        col()
            .key("session-menu-scroll")
            .w_full()
            .min_w(0.0)
            .shrink()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(list),
    );
    root = root.child(panel);
    Some(root)
}

fn command_palette_overlay(s: &State, l: Look, ww: f32, wh: f32) -> Option<El> {
    if !s.command_palette_open {
        return None;
    }
    let t = l.theme.t;
    let matches = command_palette_matches(&s.command_palette_search.text);
    let selected = s
        .command_palette_selected
        .min(matches.len().saturating_sub(1));
    let panel_width = (ww - 48.0).max(280.0).min(480.0);
    let panel_height = (matches.len().max(1) as f32 * 34.0 + 56.0)
        .min((wh - 120.0).max(160.0))
        .min(600.0);
    let x = ((ww - panel_width) * 0.5).max(16.0);
    let y = (wh * 0.10).max(16.0);
    let mut root = el()
        .key("command-palette-overlay")
        .role("dialog")
        .label("Command palette")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .focusable(true)
        .no_focus_ring()
        .instant_changes()
        .transition(Transition::none())
        .modal_tx(true, |s: &mut State, _| close_command_palette(s));
    root = root.child(
        el().key("command-palette-backdrop")
            .absolute(0.0, 0.0)
            .w(ww)
            .h(wh)
            .fill(Color::BLACK.alpha(0.35))
            .on_background_press(|s: &mut State, tx: &mut Tx| {
                close_command_palette(s);
                tx.focus("composer", true);
            })
            .transition(Transition::none()),
    );
    let search = text_input(&s.command_palette_search, l.styles.ui_body)
        .key("command-palette-search")
        .label("Search actions")
        .placeholder("Search actions…", t.text_secondary)
        .color(t.text)
        .single_line()
        .w_full()
        .min_w(0.0)
        .h(34.0)
        .padding(8.0)
        .radius(6.0)
        .fill(t.bg)
        .border(1.0, t.card_border)
        .on_edit(|s: &mut State| &mut s.command_palette_search)
        .on_input_change(|s: &mut State, _tx: &mut Tx| {
            s.command_palette_selected = 0;
        })
        .on_submit(|s: &mut State, tx: &mut Tx| {
            let matches = command_palette_matches(&s.command_palette_search.text);
            if let Some(action) = matches
                .get(s.command_palette_selected.min(matches.len().saturating_sub(1)))
                .copied()
            {
                activate_command_palette_action(s, action, tx);
            }
        });
    let mut list = col()
        .key("command-palette-list")
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default());
    if matches.is_empty() {
        list = list.child(note("No matching actions", l));
    }
    for (index, action) in matches.iter().copied().enumerate() {
        let keybind = s.compiled_shortcuts[action.index()]
            .as_ref()
            .map(ShortcutBinding::label)
            .filter(|label| !label.is_empty());
        let label = match &keybind {
            Some(keybind) => format!("{} · {keybind}", action.label()),
            None => action.label().to_owned(),
        };
        let focus_key = format!("command-palette-item-{index}");
        let mut item = row()
            .key(focus_key.clone())
            .role("button")
            .label(label)
            .w_full()
            .min_w(0.0)
            .min_h(32.0)
            .px(8.0)
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .fill(if index == selected {
                t.hover
            } else {
                Color::TRANSPARENT
            })
            .focusable(true)
            .preserve_focus_on_press(true)
            .hit()
            .child(
                text(action.label())
                    .font(l.styles.ui_body)
                    .color(t.text)
                    .max_lines(1)
                    .truncate(),
            )
            .child(el().grow(1.0));
        if let Some(keybind) = keybind {
            item = item.child(
                text(keybind)
                    .font(l.styles.ui_label)
                    .color(t.text_secondary)
                    .max_lines(1),
            );
        }
        item = item
            .on_focus_change(move |s: &mut State, focused, _tx| {
                if focused && s.command_palette_open {
                    s.command_palette_selected = index;
                }
            })
            .on_hover_change(move |s: &mut State, hovered, _tx| {
                if hovered && s.command_palette_open && s.command_palette_selected != index {
                    s.command_palette_selected = index;
                }
            })
            .on_press(move |s: &mut State, tx: &mut Tx| {
                activate_command_palette_action(s, action, tx);
            });
        list = list.child(item);
    }
    let panel = col()
        .key("command-palette")
        .role("dialog")
        .label("Command palette")
        .absolute(x, y)
        .w(panel_width)
        .h(panel_height)
        .min_w(0.0)
        .min_h(0.0)
        .padding(6.0)
        .gap(6.0)
        .radius(10.0)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(8.0, 24.0, t.shadow)
        .shadow(0.0, 1.0, t.edge)
        .preserve_focus_on_press(true)
        .hit()
        .on_background_press(|_: &mut State, _: &mut Tx| {})
        .child(search)
        .child(list);
    root = root.child(panel);
    Some(root)
}

fn session_dialog_overlay(s: &State, l: Look, ww: f32, wh: f32) -> Option<El> {
    if let Some(overlay) = search::search_overlay(s, l, ww, wh) {
        return Some(overlay);
    }
    if let Some(overlay) = command_palette_overlay(s, l, ww, wh) {
        return Some(overlay);
    }
    if let Some(overlay) = rename_overlay(s, l, ww, wh) {
        return Some(overlay);
    }
    if let Some(overlay) = fork_overlay(s, l, ww, wh) {
        return Some(overlay);
    }
    if let Some(overlay) = stats_overlay(s, l, ww, wh) {
        return Some(overlay);
    }
    if let Some(overlay) = usage_limits_overlay(s, l, ww, wh) {
        return Some(overlay);
    }
    if let Some(overlay) = mcps_overlay(s, l, ww, wh) {
        return Some(overlay);
    }
    session_menu_overlay(s, l, ww, wh)
}

fn servers_overlay(s: &State, l: Look, ww: f32, wh: f32) -> Option<El> {
    if !s.show_servers {
        return None;
    }
    let t = l.theme.t;
    let mut root = modal_root("servers-overlay", "Servers", l, ww, wh);
    let panel = modal_panel(
        "servers-dialog",
        l,
        ww,
        wh,
        (ww - 120.0).max(320.0).min(460.0),
        (wh - 80.0).max(320.0).min(560.0),
    );
    let header = modal_header("servers", "Servers", l, "servers-close", |s| {
        s.show_servers = false;
        s.server_form_open = false;
        s.server_form_editing = None;
        s.mobile_connect_error = None;
    });
    let mut panel = panel.child(header);
    if s.server_form_open {
        let field = |key: &str, label: &str, placeholder: &str, edit: &TextEdit| {
            text_input(edit, l.styles.ui_body)
                .key(key.to_owned())
                .label(label.to_owned())
                .placeholder(placeholder.to_owned(), t.text_secondary)
                .color(t.text)
                .single_line()
                .w_full()
                .min_w(0.0)
                .min_h(36.0)
                .padding(8.0)
                .radius(6.0)
                .fill(t.bg)
                .border(1.0, t.card_border)
        };
        let host = field("server-host", "Server host", "Host or IP", &s.mobile_host)
            .on_edit(|s: &mut State| &mut s.mobile_host);
        let port = field("server-port", "Port", "4096", &s.mobile_port)
            .on_edit(|s: &mut State| &mut s.mobile_port);
        let password = field(
            "server-password",
            "Password",
            "Server password",
            &s.mobile_password,
        )
        .secure()
        .on_edit(|s: &mut State| &mut s.mobile_password)
        .on_submit(|s: &mut State, _tx: &mut Tx| {
            s.connect_server_form();
        });
        panel = panel.child(host).child(port).child(password);
        if let Some(error) = &s.mobile_connect_error {
            panel = panel.child(
                text(error.clone())
                    .key("server-form-error")
                    .font(l.styles.ui_label)
                    .color(error_color(l.theme.dark))
                    .wrap_anywhere()
                    .w_full()
                    .min_w(0.0),
            );
        }
        let title = if s.server_form_editing.is_some() {
            "Edit server"
        } else {
            "Add server"
        };
        panel = panel.child(text(title).font(l.styles.ui_label).color(t.text_secondary));
        let buttons = row()
            .w_full()
            .min_w(0.0)
            .gap(8.0)
            .justify_end()
            .child(dialog_button(
                "server-form-cancel",
                "Cancel",
                false,
                l,
                |s, _tx| {
                    s.server_form_open = false;
                    s.server_form_editing = None;
                    s.mobile_connect_error = None;
                },
            ))
            .child(dialog_button("server-save", "Save", true, l, |s, _tx| {
                s.connect_server_form();
            }));
        panel = panel.child(buttons);
    } else {
        let can_delete = s.server_entries.len() > 1;
        let mut list = col().key("servers-list").w_full().min_w(0.0).gap(4.0);
        for (index, entry) in s.server_entries.iter().enumerate() {
            let profile = &entry.profile;
            let active = index == s.active_server;
            let id = profile.id.clone();
            let edit_id = profile.id.clone();
            let delete_id = profile.id.clone();
            let mut row_el = row()
                .key(format!("server-item-{}", profile.id))
                .role("button")
                .label(format!("Switch to {}", profile.display_name()))
                .w_full()
                .min_w(0.0)
                .min_h(40.0)
                .px(10.0)
                .py(6.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .fill(if active { t.hover } else { t.bg })
                .border(
                    1.0,
                    if active {
                        l.theme.accent
                    } else {
                        t.card_border
                    },
                )
                .hover(t.hover)
                .press(t.press)
                .focusable(true)
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text(profile.display_name())
                                .font(l.styles.ui_body)
                                .color(t.text)
                                .max_lines(1),
                        )
                        .child(
                            text(if active {
                                format!("{} · Active", profile.endpoint_label())
                            } else {
                                profile.endpoint_label()
                            })
                            .font(l.styles.ui_label)
                            .color(t.text_secondary)
                            .max_lines(1),
                        ),
                )
                .child(
                    el().key(format!("server-edit-{}", profile.id))
                        .role("button")
                        .label(format!("Edit {}", profile.display_name()))
                        .min_h(28.0)
                        .px(8.0)
                        .center()
                        .radius(5.0)
                        .fill(t.card)
                        .border(1.0, t.card_border)
                        .child(text("Edit").font(l.styles.ui_label).color(t.text))
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            s.show_servers = true;
                            s.open_edit_server_form(&edit_id);
                        }),
                );
            if can_delete {
                row_el = row_el.child(
                    el().key(format!("server-delete-{}", profile.id))
                        .role("button")
                        .label(format!("Delete {}", profile.display_name()))
                        .min_h(28.0)
                        .px(8.0)
                        .center()
                        .radius(5.0)
                        .fill(t.card)
                        .border(1.0, t.card_border)
                        .child(text("Delete").font(l.styles.ui_label).color(t.text))
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            s.remove_server_profile(&delete_id);
                        }),
                );
            }
            list = list.child(row_el.on_press(move |s: &mut State, _tx: &mut Tx| {
                if let Some(index) = s
                    .server_entries
                    .iter()
                    .position(|entry| entry.profile.id == id)
                {
                    if index != s.active_server {
                        s.switch_server(index);
                    }
                    if s.runtime_waker.is_some() && !s.workers_started {
                        s.workers_started = true;
                    }
                    if s.workers_started {
                        s.start_active_workers();
                    }
                }
                s.show_servers = false;
                s.server_form_open = false;
                s.server_form_editing = None;
            }));
        }
        list = list.child(
            el().key("server-add")
                .role("button")
                .label("Add server")
                .w_full()
                .min_w(0.0)
                .min_h(36.0)
                .center()
                .radius(6.0)
                .fill(t.card)
                .border(1.0, t.card_border)
                .hover(t.hover)
                .press(t.press)
                .focusable(true)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(icon(&ICON_PLUS, 15.0).color(t.text))
                        .child(text("Add server").font(l.styles.ui_label).color(t.text)),
                )
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.show_servers = true;
                    s.open_add_server_form();
                }),
        );
        if let Some(error) = &s.server_save_error {
            list = list.child(
                text(error.clone())
                    .key("server-error")
                    .font(l.styles.ui_label)
                    .color(error_color(l.theme.dark))
                    .wrap_anywhere()
                    .w_full()
                    .min_w(0.0),
            );
        }
        panel = panel.child(
            col()
                .key("servers-scroll")
                .w_full()
                .min_w(0.0)
                .shrink()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(list),
        );
    }
    root = root.child(panel);
    Some(root)
}

fn pair_overlay(s: &State, l: Look, ww: f32, wh: f32) -> Option<El> {
    if !s.show_pair {
        return None;
    }
    let t = l.theme.t;
    let mut root = modal_root("pair-overlay", "Pair device", l, ww, wh);
    let panel = modal_panel(
        "pair-dialog",
        l,
        ww,
        wh,
        (ww - 120.0).max(320.0).min(420.0),
        (wh - 80.0).max(360.0).min(560.0),
    );
    let header = modal_header("pair", "Pair device", l, "pair-close", |s| {
        s.show_pair = false;
    });
    let mut panel = panel.child(header).child(
        text("Scan this code with EchoChamber on Android to fill in the server connection.")
            .key("pair-instructions")
            .font(l.styles.ui_body)
            .color(t.text_secondary)
            .selectable(true)
            .selection_color(selection_highlight(l))
            .wrap_anywhere()
            .w_full()
            .min_w(0.0),
    );
    match (&s.pair_qr, &s.server_credentials) {
        (Some(pixels), Some(credentials)) => {
            panel = panel
                .child(
                    row().w_full().min_w(0.0).justify_center().child(
                            col()
                                .key("pair-qr-card")
                                .padding(10.0)
                                .radius(10.0)
                                .fill(Color::WHITE)
                                .border(1.0, t.card_border)
                                .child(
                                el().key("pair-qr")
                                        .size(250.0, 250.0)
                                        .pixels(pixels)
                                        .image_filter(ImageFilter::Nearest),
                                ),
                        ),
                )
                .child(
                    col()
                        .key("pair-credentials")
                        .w_full()
                        .min_w(0.0)
                        .padding(10.0)
                        .gap(4.0)
                        .radius(8.0)
                        .fill(t.bg)
                        .border(1.0, t.card_border)
                        .child(
                            text(
                                credentials
                                    .origins
                                    .iter()
                                    .map(|origin| format!("{}:{}", origin.host, origin.port))
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                            )
                            .key("pair-origins")
                            .font(l.styles.ui_label)
                            .color(t.text)
                            .selectable(true)
                            .selection_color(selection_highlight(l))
                            .wrap_anywhere()
                            .w_full()
                            .min_w(0.0),
                        )
                        .child(
                            text(if credentials.password.is_empty() {
                                    "Password: (none)".to_owned()
                                } else {
                                    format!("Password: {}", credentials.password)
                            })
                            .key("pair-password")
                            .font(l.styles.ui_label)
                            .color(t.text_secondary)
                            .selectable(true)
                            .selection_color(selection_highlight(l))
                            .wrap_anywhere()
                            .w_full()
                            .min_w(0.0),
                        ),
                );
        }
        _ => {
            let message = s
                .pair_qr_error
                .clone()
                .unwrap_or_else(|| "Server credentials are unavailable.".to_owned());
            panel = panel.child(
                text(message)
                    .key("pair-error")
                    .font(l.styles.ui_label)
                    .color(t.text_secondary)
                    .selectable(true)
                    .selection_color(selection_highlight(l))
                    .wrap_anywhere()
                    .w_full()
                    .min_w(0.0),
            );
        }
    }
    let buttons = row().w_full().min_w(0.0).justify_end().child(dialog_button(
        "pair-done",
        "Close",
        false,
        l,
        |s, _tx| {
            s.show_pair = false;
        },
    ));
    panel = panel.child(buttons);
    root = root.child(panel);
    Some(root)
}

fn sidebar_panel(s: &State, l: Look, width: f32, mobile: bool) -> El {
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
    let visible_running: Vec<Session> = s
        .running
        .iter()
        .filter(|session| {
            let project_id = s
                .session_meta
                .get(&session.id)
                .map(|meta| meta.project_id.as_str())
                .unwrap_or(session.project_id.as_str());
            !project_is_archived(s, project_id)
                && session.time.archived.is_none()
                && !tabs::is_hidden(s, &session.id)
        })
        .cloned()
        .collect();
    if let Some(pinned) = tabs::pinned_section(s, l) {
        sidebar_scroll = sidebar_scroll.child(pinned);
    }
    if let Some(sections) = tabs::sections_section(s, l) {
        sidebar_scroll = sidebar_scroll.child(sections);
    }
    sidebar_scroll = sidebar_scroll.child(running_sessions(
        s,
        &visible_running,
        &s.collapsed_session_children,
        l,
    ));
    sidebar_scroll = sidebar_scroll.child(catch_up_sessions(s, l));
    if let Some(recent) = tabs::recent_section(s, l) {
        sidebar_scroll = sidebar_scroll.child(recent);
    }
    sidebar_scroll = sidebar_scroll.child(projects_list(s, l));
    sidebar_scroll = sidebar_scroll.child(archived_list(s, l));
    if let Some(hidden) = tabs::hidden_section(s, l) {
        sidebar_scroll = sidebar_scroll.child(hidden);
    }
    if !s.pending.is_empty() && s.running.is_empty() && s.projects.is_empty() {
        sidebar_scroll = sidebar_scroll.child(note("Loading…", l).key("sidebar-loading"));
    }
    if let Some(error) = &s.error {
        sidebar_scroll = sidebar_scroll.child(note(error, l).key("sidebar-error"));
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
                .child(icon(&ICON_GEAR, 15.0).color(if s.show_settings {
                    l.theme.accent
                } else {
                    t.text_secondary
                }))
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
                finish_shortcut_editing(s);
                s.show_settings = false;
            } else {
                open_settings(s);
            }
        });
    let mut sidebar = col()
        .key("sidebar")
        .w(width)
        .h_full()
        .padding(8.0)
        .gap(2.0)
        .fill(t.card);
    if mobile {
        sidebar = sidebar.child(
            row()
                .key("mobile-drawer-close")
                .w_full()
                .min_h(40.0)
                .px(10.0)
                .center_y()
                .radius(6.0)
                .child(
                    text("Close")
                        .font(l.styles.ui_body)
                        .color(t.text_secondary)
                        .grow(1.0)
                        .min_w(0.0),
                )
                .on_press(|s: &mut State| s.mobile_drawer_open = false),
        );
    }
    if !mobile {
        let profile = s.active_profile();
        let title = profile.display_name();
        let detail = if profile.name.trim().is_empty() {
            "Active server".to_owned()
        } else {
            profile.endpoint_label()
        };
        sidebar = sidebar.child(
            row()
                .key("server-switcher")
                .w_full()
                .min_h(44.0)
                .px(10.0)
                .py(6.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .fill(Color::TRANSPARENT)
                .hover(t.hover)
                .press(t.press)
                .focusable(true)
                .role("button")
                .label("Switch server")
                .child(icon(&ICON_CPU, 15.0).color(t.text_secondary))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(1.0)
                        .child(
                            text(title)
                                .font(l.styles.ui_body)
                                .color(t.text)
                                .max_lines(1),
                        )
                        .child(
                            text(detail)
                                .font(l.styles.ui_label)
                                .color(t.text_secondary)
                                .max_lines(1),
                        ),
                )
                .child(icon(&ICON_CHEVRON_RIGHT, 12.0).color(t.text_secondary))
                .on_press(|s: &mut State| {
                    s.show_servers = true;
                    s.server_form_open = false;
                    s.server_form_editing = None;
                    s.mobile_connect_error = None;
                }),
        );
    }
    let mut sidebar_actions = row()
        .key("sidebar-actions")
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .px(2.0)
        .pb(4.0)
        .child(
            el().key("sidebar-search")
                .role("button")
                .label("Search sessions and commands")
                .min_h(28.0)
                .grow(1.0)
                .center()
                .radius(5.0)
                .fill(t.bg)
                .border(1.0, t.card_border)
                .hover(t.hover)
                .focusable(true)
                .child(
                    row()
                        .gap(5.0)
                        .center_y()
                        .child(icon(&ICON_SEARCH, 12.0).color(t.text_secondary))
                        .child(text("Search").font(l.styles.ui_label).color(t.text)),
                )
                .on_press(|s: &mut State, tx: &mut Tx| search::open_search(s, tx)),
        )
        .child(
            el().key("sidebar-new-draft")
                .role("button")
                .label("New draft tab")
                .size(28.0, 28.0)
                .center()
                .radius(5.0)
                .fill(t.bg)
                .border(1.0, t.card_border)
                .hover(t.hover)
                .focusable(true)
                .child(icon(&ICON_PLUS, 13.0).color(t.text_secondary))
                .on_press(|s: &mut State, _tx: &mut Tx| tabs::new_draft_tab(s)),
        );
    if !s.features.tabs.recently_closed.is_empty() || !s.features.tabs.closed_windows.is_empty() {
        sidebar_actions = sidebar_actions.child(
            el().key("sidebar-reopen")
                .role("button")
                .label("Reopen closed tab or window")
                .size(28.0, 28.0)
                .center()
                .radius(5.0)
                .fill(t.bg)
                .border(1.0, t.card_border)
                .hover(t.hover)
                .focusable(true)
                .child(icon(&ICON_REFRESH, 13.0).color(t.text_secondary))
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    if !tabs::reopen_closed_tab(s) {
                        let _ = tabs::reopen_closed_window(s);
                    }
                }),
        );
    }
    sidebar = sidebar.child(sidebar_actions);
    sidebar = sidebar.child(sidebar_scroll);
    sidebar = sidebar.child(settings_nav);
    if mobile {
        sidebar = sidebar.child(
            row()
                .key("mobile-server-nav")
                .w_full()
                .min_h(36.0)
                .px(10.0)
                .center_y()
                .radius(6.0)
                .child(
                    text("Server connection")
                        .font(l.styles.ui_body)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0),
                )
                .on_press(|s: &mut State| {
                    s.mobile_drawer_open = false;
                    s.mobile_server_form = false;
                    s.mobile_server_settings = true;
                    s.mobile_connect_error = None;
                    s.server_save_error = None;
                }),
        );
    }
    sidebar
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    s.sync_system_dark(cx.system_dark());
    let l = s.look();
    let t = l.theme.t;
    let sidebar = sidebar_panel(s, l, 220.0, false);

    let (window_width, window_height) = cx.window_size();
    let mut overlays = Vec::new();
    let main = if s.show_settings {
        settings_view(s, l, window_width - 220.0, false, &mut overlays)
    } else if s.brainstorm.open {
        brainstorm::brainstorm_view(s, l, false)
    } else {
        let side_kind = s.features.side_panel;
        let panel_open = side_kind != features::SidePanel::None
            && s.open_session.is_some()
            && panels::is_open(s, side_kind);
        let panel_width = if panel_open {
            panels::sidebar_width(s, window_width)
        } else {
            0.0
        };
        match &s.open_session {
            Some(session_id) => {
                let convo_width = (window_width - 220.0 - panel_width).max(320.0);
                let active_panel_tab = tabs::active_panel_tab(s);
                let convo = if let Some(kind) = active_panel_tab {
                    panels::tab_view(s, l, kind, convo_width)
                } else {
                    session_view(s, session_id, l, convo_width, false)
                };
                if panel_open {
                    let panel = panels::sidebar_panel(s, l, side_kind, panel_width);
                    row()
                        .key("session-workspace")
                        .grow(1.0)
                        .min_w(0.0)
                        .h_full()
                        .child(convo)
                        .child(panels::resize_handle(
                            l,
                            panels::sidebar_max_width(window_width),
                        ))
                        .child(panel)
                } else {
                    convo
                }
            }
            None => el().key("main").grow(1.0).h_full(),
        }
    };
    if !s.show_settings
        && !s.brainstorm.open
        && !session_modal_open(s)
        && !project_dialog_open(s)
        && s.open_session.is_some()
        && let Some(popup) = autocomplete_popup(s, l, (window_width - 220.0 - 120.0).max(260.0))
    {
        overlays.push(popup);
    }
    if !s.show_settings
        && !s.brainstorm.open
        && !session_modal_open(s)
        && !project_dialog_open(s)
        && s.open_session.is_some()
        && let Some(popup) = composer_options_popup(s, l, (window_width - 220.0 - 48.0).max(240.0))
    {
        overlays.push(popup);
    }
    if !s.show_settings
        && !s.brainstorm.open
        && !session_modal_open(s)
        && !project_dialog_open(s)
        && s.open_session.is_some()
        && let Some(popup) =
            composer_attachment_popup(s, l, (window_width - 220.0 - 48.0).max(260.0))
    {
        overlays.push(popup);
    }
    if !s.show_settings && !s.brainstorm.open {
        if let Some(kind) = s.features.floating_panel
            && let Some(overlay) =
                panels::floating_view(s, l, window_width, window_height, kind)
        {
            overlays.push(overlay);
        }
        if let Some(kind) = s.features.overlay_panel
            && let Some(overlay) = panels::overlay_view(s, l, window_width, window_height, kind)
        {
            overlays.push(overlay);
        }
    }
    if let Some(overlay) = image_overlay_view(s, l, window_width, window_height) {
        overlays.push(overlay);
    }
    if let Some(overlay) = share::share_target_overlay(s, l, window_width, window_height) {
        overlays.push(overlay);
    }
    if let Some(overlay) = session_dialog_overlay(s, l, window_width, window_height) {
        overlays.push(overlay);
    }
    if let Some(overlay) = servers_overlay(s, l, window_width, window_height) {
        overlays.push(overlay);
    }
    if let Some(overlay) = pair_overlay(s, l, window_width, window_height) {
        overlays.push(overlay);
    }
    if let Some(overlay) = project_create_overlay(s, l, window_width, window_height) {
        overlays.push(overlay);
    }
    if let Some(overlay) = worktree_dialog_overlay(s, l, window_width, window_height) {
        overlays.push(overlay);
    }
    if let Some(overlay) = shortcut_capture_overlay(s, l, window_width, window_height) {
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

fn new_desktop_state(local_credentials: ServerCredentials) -> State {
    let mut store = servers::load_store();
    let local_origin = ServerOrigin::new(HOST, PORT).expect("desktop loopback origin");
    let local_password = local_credentials.password.clone();
    if let Some(index) = store
        .profiles
        .iter()
        .position(|profile| profile.id == "local")
    {
        let name = store.profiles[index].name.clone();
        store.profiles[index] = ServerProfile::new(
            "local",
            if name.is_empty() {
                "Local".to_owned()
            } else {
                name
            },
            [local_origin],
            local_password,
        )
        .expect("desktop local profile is valid");
    } else {
        store.profiles.insert(
            0,
            ServerProfile::new("local", "Local", [local_origin], local_password)
                .expect("desktop local profile is valid"),
        );
    }
    let active = store
        .active
        .as_deref()
        .and_then(|id| store.profiles.iter().position(|profile| profile.id == id))
        .unwrap_or(0);
    let mut state = State::from_profiles(store.profiles, active, None);
    state.set_server_credentials(local_credentials);
    state
}

/// Launches the desktop client using the local OpenCode server on `127.0.0.1:4096`.
pub fn run_desktop() {
    start_desktop_notifications();
    rune::set_app_icon(include_bytes!("../../icon.png").to_vec())
        .expect("embedded app icon must be a valid PNG");
    let password = std::env::var("OPENCODE_SERVER_PASSWORD")
        .ok()
        .or_else(opencode_sdk::local_service_password)
        .expect("OPENCODE_SERVER_PASSWORD is not set and opencode/service.json has no password");
    let pair_hosts = pair::advertised_pair_hosts(opencode_sdk::local_service_hostname().as_deref());
    let origins = pair_hosts
        .into_iter()
        .map(|host| ServerOrigin::new(host, PORT))
        .collect::<Result<Vec<_>, _>>()
        .expect("advertised pairing hosts must be valid");
    let credentials = ServerCredentials::new(origins, password.clone())
        .expect("pairing credentials must be valid");
    AppSpec {
        setup: Some(setup),
        poll: Some(poll),
        ..AppSpec::without_init("EchoChamber", (960.0, 640.0), view)
    }
    .with_init(move || new_desktop_state(credentials))
    .on_key_capture(on_key_capture)
    .on_popup_menu(on_popup_menu)
    .on_share(share::receive_shared_content)
    .run();
}

#[cfg(test)]
mod headless_tests;
