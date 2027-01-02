//! Headless end-to-end tests driven through Rune's windowless `Runtime`.
//!
//! These use the real app `view`, `poll`, key-capture, and popup-menu wiring, but seed state
//! directly instead of opening an OpenCode server connection and never touch the real user
//! configuration directory.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_sdk::{
    AgentInfo, CommandInfo, FileSystemEntry, FileSystemKind, MessageTime, ProjectTime,
    PromptMention, ReferenceInfo, SessionContextUsage, SessionContextWindow, SessionFork,
    SessionLocation, SessionTime, SkillInfo, TokenCache, TokenUsage,
};
use rune::{Env, FileHandle, Key, KeyEvent, Mods, PhysicalInput, Runtime};

use super::*;

static TEST_LOCK: Mutex<()> = Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Temporary config root installed in `TEST_CONFIG_HOME` for one test thread.
struct TestConfig {
    root: PathBuf,
}

impl TestConfig {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "echochamber-headless-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp config root");
        TEST_CONFIG_HOME.with(|slot| *slot.borrow_mut() = Some(root.clone()));
        Self { root }
    }

    fn settings_path(&self) -> PathBuf {
        self.root.join("echochamber").join("settings.json")
    }

    fn settings(&self) -> Value {
        let text = fs::read_to_string(self.settings_path()).expect("settings file was saved");
        serde_json::from_str(&text).expect("valid settings json")
    }
}

impl Drop for TestConfig {
    fn drop(&mut self) {
        TEST_CONFIG_HOME.with(|slot| *slot.borrow_mut() = None);
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn runtime(size: (f32, f32)) -> Runtime<State> {
    let client = OpencodeClient::new_with_password(HOST, PORT, "headless-test-password");
    let app = AppSpec {
        // Leave `setup` unset: it starts the HTTP worker pool, and `headless_runtime` would run
        // it. Tests inject synthetic worker results through the state's result channel instead.
        setup: None,
        poll: Some(poll),
        ..AppSpec::without_init("EchoChamber", size, view)
    }
    .with_init(move || State::new(EchochamberClient::new(client)))
    .on_key_capture(on_key_capture)
    .on_popup_menu(on_popup_menu);
    let mut rt = app.headless_runtime(size, Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

/// Feeds a worker result into the app and lets `poll` ingest it on the next frame.
fn deliver(rt: &mut Runtime<State>, request: Request, result: Result<Payload, String>) {
    let res_tx = rt
        .state
        .services
        .as_ref()
        .expect("services remain available when headless_runtime skips setup")
        .res_tx
        .clone();
    let id = rt.state.next_id;
    rt.state.next_id += 1;
    res_tx
        .send(Res {
            cmd: Cmd { id, request },
            result,
        })
        .expect("send worker result");
    rt.frame(0.0);
}

fn key(rt: &mut Runtime<State>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn alt(rt: &mut Runtime<State>, ch: char) {
    alt_key(rt, Key::Text(ch.to_string()));
}

fn alt_key(rt: &mut Runtime<State>, key_code: Key) {
    key(
        rt,
        key_code,
        Mods {
            alt: true,
            ..Mods::default()
        },
    );
}

fn alt_shift(rt: &mut Runtime<State>, ch: char) {
    key(
        rt,
        Key::Text(ch.to_string()),
        Mods {
            alt: true,
            shift: true,
            ..Mods::default()
        },
    );
}

fn ctrl(rt: &mut Runtime<State>, key_code: Key) {
    key(
        rt,
        key_code,
        Mods {
            ctrl: true,
            ..Mods::default()
        },
    );
}

fn focused_key(rt: &Runtime<State>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|element| element.focused)
        .and_then(|element| element.key)
}

fn project(id: &str, name: &str) -> Project {
    Project {
        id: id.to_owned(),
        canonical: format!("/tmp/{id}"),
        vcs: Some("git".to_owned()),
        name: Some(name.to_owned()),
        icon: None,
        commands: None,
        time: ProjectTime {
            created: 0,
            updated: 0,
            active: 0,
            archived: None,
        },
        sandboxes: Vec::new(),
    }
}

fn session(id: &str, title: &str) -> Session {
    Session {
        id: id.to_owned(),
        project_id: "p1".to_owned(),
        parent_id: None,
        fork: None,
        title: Some(title.to_owned()),
        agent: None,
        model: None,
        outcome: None,
        cost: 0.0,
        tokens: TokenUsage {
            input: 0.0,
            output: 0.0,
            reasoning: 0.0,
            cache: TokenCache {
                read: 0.0,
                write: 0.0,
            },
        },
        time: SessionTime {
            created: 0.0,
            updated: 0.0,
            busy: None,
            idle: Some(1.0),
            viewed: None,
            archived: None,
        },
        location: SessionLocation {
            directory: "/tmp/p1".to_owned(),
            workspace_id: None,
        },
        subpath: None,
        extra: serde_json::Map::new(),
    }
}

fn user_message(id: &str, text: &str) -> SessionMessage {
    SessionMessage {
        id: id.to_owned(),
        time: MessageTime::default(),
        kind: MessageKind::User,
        text: Some(text.to_owned()),
        content: Vec::new(),
        extra: serde_json::Map::new(),
    }
}

fn part(kind: ContentKind, text: Option<&str>) -> MessageContent {
    MessageContent {
        kind,
        text: text.map(str::to_owned),
        extra: serde_json::Map::new(),
    }
}

fn assistant_message(id: &str, content: Vec<MessageContent>) -> SessionMessage {
    SessionMessage {
        id: id.to_owned(),
        time: MessageTime::default(),
        kind: MessageKind::Assistant,
        text: None,
        content,
        extra: serde_json::Map::new(),
    }
}

fn seed_conversation(rt: &mut Runtime<State>) {
    let mut tool = part(ContentKind::Tool, Some("tool output"));
    tool.extra
        .insert("name".to_owned(), Value::String("read".to_owned()));
    let messages = vec![
        user_message("u1", "question one"),
        assistant_message(
            "a1",
            vec![part(ContentKind::Text, Some("answer\nsecond line"))],
        ),
        assistant_message(
            "a2",
            vec![part(ContentKind::Reasoning, Some("thinking body")), tool],
        ),
    ];
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = None;
        s.messages.clear();
        s.focused_target = None;
        s.inspect_target = None;
        s.open_blocks.clear();
        s.composer = TextEdit::default();
        s.autocomplete = AutocompleteState::default();
        s.composer_mentions.clear();
        s.pending.clear();
    });
    deliver(
        rt,
        Request::Session("s1".to_owned()),
        Ok(Payload::Session(Box::new(session("s1", "Headless chat")))),
    );
    deliver(
        rt,
        Request::Messages("s1".to_owned()),
        Ok(Payload::Messages {
            session_id: "s1".to_owned(),
            messages,
            next_cursor: None,
        }),
    );
}

fn project_order(rt: &Runtime<State>) -> Vec<String> {
    ordered_projects(&rt.state)
        .into_iter()
        .map(|project| project.id.clone())
        .collect()
}

fn right_click(rt: &mut Runtime<State>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is visible"));
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
}

#[test]
fn headless_conversation_focus_copy_inspect_quote_and_send() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1000.0, 1200.0));
    seed_conversation(&mut rt);

    // alt+c focuses the conversation on its last target: the reasoning/tool group.
    alt(&mut rt, 'c');
    assert_eq!(rt.state.focused_target.as_deref(), Some("a2:0"));

    // Groups are not copyable: ctrl+c is consumed without a clipboard write.
    ctrl(&mut rt, Key::Command('c'));
    assert!(rt.take_copy_request().is_none());

    // Moving to the previous target focuses the assistant text and copies exactly its body.
    alt_key(&mut rt, Key::Up);
    assert_eq!(rt.state.focused_target.as_deref(), Some("assistant-a1:0"));
    ctrl(&mut rt, Key::Command('c'));
    assert_eq!(
        rt.take_copy_request().as_deref(),
        Some("answer\nsecond line")
    );

    // Ctrl+I opens read-only in-place inspection focused on the inspector field.
    ctrl(&mut rt, Key::Command('i'));
    assert_eq!(rt.state.inspect_target.as_deref(), Some("assistant-a1:0"));
    assert_eq!(rt.state.inspect_edit.text, "answer\nsecond line");
    assert_eq!(focused_key(&rt).as_deref(), Some("inspect-field"));
    key(&mut rt, Key::Escape, Mods::default());
    assert!(rt.state.inspect_target.is_none());
    assert!(rt.state.inspect_edit.text.is_empty());

    // Alt+Q quotes the focused multiline message into a composer quote card.
    alt(&mut rt, 'q');
    assert_eq!(rt.state.composer.text, "");
    assert_eq!(rt.state.features.comments.len(), 1);
    assert!(matches!(
        &rt.state.features.comments[0].kind,
        crate::quote::PendingKind::Quote { text, .. } if text == "answer\nsecond line"
    ));
    assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
    rt.frame(0.0);
    assert!(rt.find("composer-quote-0").is_some());

    // Enter inserts a newline; Ctrl+Enter sends the typed words with quote metadata.
    rt.paste("draft");
    rt.frame(0.0);
    key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.composer.text, "draft\n");
    ctrl(&mut rt, Key::Enter);
    assert!(rt.state.composer.text.is_empty());
    assert!(rt.state.features.comments.is_empty());
    assert!(
        rt.state.pending.values().any(|request| {
            matches!(
                request,
                Request::Prompt { session, input }
                    if session == "s1"
                        && input.text == "> answer\n> second line\n\ndraft"
                        && input.metadata.as_ref().is_some_and(|metadata| {
                            metadata.get("displayText").and_then(Value::as_str) == Some("draft")
                                && metadata
                                    .get("comments")
                                    .and_then(Value::as_array)
                                    .is_some_and(|comments| comments.len() == 1)
                        })
            )
        }),
        "ctrl+enter should enqueue the prompt with the quote text and metadata comments"
    );

    // Opening the group with alt+right focuses its first step; quoting it uses the step body.
    alt(&mut rt, 'c');
    alt_key(&mut rt, Key::Right);
    assert!(rt.state.open_blocks.contains("a2:0"));
    assert_eq!(rt.state.focused_target.as_deref(), Some("a2:0/step-0"));
    alt(&mut rt, 'q');
    assert_eq!(rt.state.composer.text, "");
    assert!(matches!(
        &rt.state.features.comments.last().map(|c| &c.kind),
        Some(crate::quote::PendingKind::Quote { text, .. }) if text == "thinking body"
    ));

    // Refocusing the conversation then alt+left on an open step closes the parent group.
    alt(&mut rt, 'c');
    alt_key(&mut rt, Key::Left);
    assert!(!rt.state.open_blocks.contains("a2:0"));
}

#[test]
fn headless_pair_overlay_shows_qr_and_closes() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1000.0, 900.0));
    let credentials = ServerCredentials::new(
        [
            ServerOrigin::new("192.168.1.20", PORT).expect("origin"),
            ServerOrigin::new("100.64.1.2", PORT).expect("origin"),
        ],
        "secret/password",
    )
    .expect("credentials");
    rt.update(|s, _| s.set_server_credentials(credentials.clone()));
    rt.frame(0.0);

    assert!(rt.find("pair-button").is_none());
    rt.click("settings-nav");
    assert!(rt.state.show_settings);
    assert!(rt.find("pair-button").is_some());
    rt.click("pair-button");
    assert!(rt.state.show_pair);
    assert!(rt.find("pair-overlay").is_some());
    assert!(rt.find("pair-qr").is_some());
    assert!(rt.find("pair-credentials").is_some());
    assert!(rt.find("pair-close").is_some());

    key(&mut rt, Key::Escape, Mods::default());
    assert!(!rt.state.show_pair);
    assert!(rt.find("pair-overlay").is_none());

    rt.click("pair-button");
    assert!(rt.state.show_pair);
    rt.click("pair-close");
    assert!(!rt.state.show_pair);
    assert!(rt.find("pair-overlay").is_none());

    rt.click("pair-button");
    rt.click("pair-done");
    assert!(!rt.state.show_pair);
}

#[test]
fn headless_settings_toggle_shortcut_rebind_and_use() {
    let _lock = lock();
    let config = TestConfig::new();
    let mut rt = runtime((1100.0, 2400.0));

    rt.click("settings-nav");
    assert!(rt.state.show_settings);
    assert!(rt.find("settings-view").is_some());

    rt.click("theme-light");
    assert!(!rt.state.settings.dark);
    assert_eq!(config.settings()["dark"], false);

    rt.click("markdown-mode-render");
    assert_eq!(rt.state.settings.markdown, MarkdownMode::Render);
    assert_eq!(config.settings()["markdown"], "render");

    // Rebind "Quote in composer" with the key recorder.
    rt.click("shortcut-quote_message");
    assert!(rt.state.shortcut_capture.is_some());
    assert!(rt.find("shortcut-capture-overlay").is_some());
    ctrl(&mut rt, Key::Text("q".into()));
    rt.frame(0.0);
    assert_eq!(
        rt.state
            .shortcut_capture
            .as_ref()
            .expect("capturing shortcut")
            .chords
            .len(),
        1
    );
    key(&mut rt, Key::Enter, Mods::default());
    assert!(rt.state.shortcut_capture.is_none());
    assert_eq!(
        rt.state
            .settings
            .shortcuts
            .spec(ShortcutAction::QuoteMessage),
        "ctrl+q"
    );
    assert_eq!(config.settings()["shortcuts"]["quote_message"], "ctrl+q");

    // Closing settings persists the view state.
    rt.click("settings-nav");
    assert!(!rt.state.show_settings);

    // The rebound shortcut drives the conversation; the old alt+q no longer quotes.
    seed_conversation(&mut rt);
    alt(&mut rt, 'c');
    alt_key(&mut rt, Key::Up);
    alt(&mut rt, 'q');
    assert!(rt.state.composer.text.is_empty());
    assert!(rt.state.features.comments.is_empty());
    ctrl(&mut rt, Key::Text("q".into()));
    assert_eq!(rt.state.composer.text, "");
    assert!(matches!(
        &rt.state.features.comments[0].kind,
        crate::quote::PendingKind::Quote { text, .. } if text == "answer\nsecond line"
    ));
}

#[test]
fn headless_system_theme_follows_system_dark_mode() {
    let _lock = lock();
    let config = TestConfig::new();
    let mut rt = runtime((1100.0, 1100.0));

    rt.click("settings-nav");
    assert!(rt.find("theme-system").is_some());
    assert!(rt.state.look().theme.dark, "headless starts in system dark");

    rt.click("theme-system");
    assert_eq!(rt.state.settings.theme_mode, ThemeMode::System);
    assert_eq!(config.settings()["theme_mode"], "system");
    assert!(rt.state.look().theme.dark);

    // System preference changes flow through the rendered theme live.
    rt.set_system_dark(false);
    rt.frame(0.0);
    assert!(!rt.state.look().theme.dark);
    assert!(rt.find("theme-system").is_some());

    // Explicit modes stay independent of the system preference.
    rt.click("theme-dark");
    rt.set_system_dark(false);
    rt.frame(0.0);
    assert!(rt.state.look().theme.dark);
    assert_eq!(config.settings()["theme_mode"], "dark");
    assert_eq!(config.settings()["dark"], true);

    rt.click("theme-light");
    rt.set_system_dark(true);
    rt.frame(0.0);
    assert!(!rt.state.look().theme.dark);
    assert_eq!(config.settings()["theme_mode"], "light");
    assert_eq!(config.settings()["dark"], false);

    // Legacy settings without theme_mode keep their light/dark preference.
    let legacy_light = settings_from_value(&serde_json::json!({ "dark": false }));
    assert_eq!(legacy_light.theme_mode, ThemeMode::Light);
    let legacy_dark = settings_from_value(&serde_json::json!({ "dark": true }));
    assert_eq!(legacy_dark.theme_mode, ThemeMode::Dark);
    let auto = settings_from_value(&serde_json::json!({ "theme_mode": "system" }));
    assert_eq!(auto.theme_mode, ThemeMode::System);
}

#[test]
fn headless_projects_sort_by_activity_and_pin_through_context_menu() {
    let _lock = lock();
    let config = TestConfig::new();
    let mut rt = runtime((900.0, 1000.0));

    rt.update(|s, _| {
        s.projects.clear();
        s.project_latest_finished.clear();
        s.settings.pinned_projects.clear();
        s.expanded_projects.clear();
    });
    deliver(
        &mut rt,
        Request::Projects,
        Ok(Payload::Projects {
            projects: vec![
                project("p1", "Beta"),
                project("p2", "Beta"),
                project("p3", "Gamma"),
                project("p4", "Delta"),
                project("p5", "alpha"),
            ],
            latest_finished: [("p1", 100.0), ("p2", 300.0), ("p3", 200.0), ("p5", 300.0)]
                .into_iter()
                .map(|(id, latest)| (id.to_owned(), latest))
                .collect(),
            session_meta: HashMap::new(),
        }),
    );

    // Latest finished session descending, then label case-insensitively, then id; never-run last.
    assert_eq!(project_order(&rt), ["p5", "p2", "p3", "p1", "p4"]);
    let row_y = |rt: &Runtime<State>, id: &str| {
        rt.find(&format!("project-{id}"))
            .unwrap_or_else(|| panic!("project-{id} visible"))
            .1
    };
    assert!(row_y(&rt, "p5") < row_y(&rt, "p2"));
    assert!(row_y(&rt, "p2") < row_y(&rt, "p3"));
    assert!(row_y(&rt, "p3") < row_y(&rt, "p1"));
    assert!(row_y(&rt, "p1") < row_y(&rt, "p4"));

    // Right-click opens the context menu; choosing Pin persists and moves the project first.
    right_click(&mut rt, "project-p3");
    assert!(
        rt.state
            .popup_menu
            .as_ref()
            .is_some_and(|menu| menu.is_open())
    );
    assert!(rt.find("context-menu-item-toggle-pin").is_some());
    rt.click("context-menu-item-toggle-pin");
    assert_eq!(rt.state.settings.pinned_projects, ["p3"]);
    assert_eq!(
        config.settings()["pinned_projects"],
        serde_json::json!(["p3"])
    );
    assert!(rt.find("project-pin-p3").is_some());
    assert_eq!(project_order(&rt), ["p3", "p5", "p2", "p1", "p4"]);

    // Pinned projects keep pinning order ahead of activity-sorted unpinned projects.
    right_click(&mut rt, "project-p1");
    rt.click("context-menu-item-toggle-pin");
    assert_eq!(rt.state.settings.pinned_projects, ["p3", "p1"]);
    assert_eq!(project_order(&rt), ["p3", "p1", "p5", "p2", "p4"]);

    // Unpinning removes the pin and returns the project to activity order.
    right_click(&mut rt, "project-p3");
    rt.click("context-menu-item-toggle-pin");
    assert_eq!(rt.state.settings.pinned_projects, ["p1"]);
    assert!(rt.find("project-pin-p3").is_none());
    assert_eq!(project_order(&rt), ["p1", "p5", "p2", "p3", "p4"]);
    assert_eq!(
        config.settings()["pinned_projects"],
        serde_json::json!(["p1"])
    );

    // A fresh runtime loads the saved pin list from settings.
    drop(rt);
    let mut reloaded = runtime((900.0, 1000.0));
    reloaded.frame(0.0);
    assert_eq!(reloaded.state.settings.pinned_projects, ["p1"]);
}

#[test]
fn headless_project_archive_menu_moves_project_to_archived_section() {
    let _lock = lock();
    let config = TestConfig::new();
    let mut rt = runtime((900.0, 1200.0));
    let mut session_meta = HashMap::new();
    session_meta.insert(
        "s1".to_owned(),
        SessionMeta {
            is_subagent: false,
            project_id: "p1".to_owned(),
            title: Some("Alpha chat".to_owned()),
            idle: Some(100.0),
            viewed: None,
            archived: false,
        },
    );
    rt.update(|s, _| {
        s.projects.clear();
        s.expanded_projects.clear();
        s.archived_open = false;
        s.settings.pinned_projects = vec!["p1".to_owned()];
        s.settings.archived_projects.clear();
        s.session_meta.clear();
        s.unread_projects.clear();
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Alpha chat"));
        s.composer = TextEdit::new("alpha draft");
        s.composer_buffers.clear();
        s.pending.clear();
    });
    deliver(
        &mut rt,
        Request::Projects,
        Ok(Payload::Projects {
            projects: vec![project("p1", "Alpha"), project("p2", "Beta")],
            latest_finished: HashMap::new(),
            session_meta,
        }),
    );
    assert!(rt.find("project-p1").is_some());
    assert!(rt.find("catch-up-session-s1").is_some());
    assert!(rt.find("archived-section-toggle").is_some());
    assert!(!rt.state.archived_open);
    assert!(rt.find("archived-project-p1").is_none());

    right_click(&mut rt, "project-p1");
    assert!(rt.find("context-menu-item-archive-project").is_some());
    assert!(rt.find("context-menu-item-delete-project").is_none());
    rt.click("context-menu-item-archive-project");
    rt.frame(0.0);

    assert!(rt.find("project-p1").is_none());
    assert!(rt.find("project-p2").is_some());
    assert!(rt.find("catch-up-session-s1").is_none());
    assert_eq!(rt.state.settings.archived_projects, ["p1"]);
    assert_eq!(
        config.settings()["archived_projects"],
        serde_json::json!(["p1"])
    );
    assert!(rt.state.settings.pinned_projects.is_empty());
    assert!(rt.state.open_session.is_none());
    assert!(rt.state.composer.text.is_empty());
    assert!(
        !rt.state
            .pending
            .values()
            .any(|request| matches!(request, Request::DeleteSession { .. })),
        "project archive must not delete server sessions"
    );
    assert!(rt.find("archived-project-p1").is_none());

    // The archived section is closed by default; opening it reveals the archived project.
    rt.click("archived-section-toggle");
    rt.frame(0.0);
    assert!(rt.state.archived_open);
    assert!(rt.find("archived-project-p1").is_some());
    assert!(rt.find("project-p2").is_some());

    // Refreshing projects keeps the project in the archived section and out of active Projects.
    let mut session_meta = HashMap::new();
    session_meta.insert(
        "s1".to_owned(),
        SessionMeta {
            is_subagent: false,
            project_id: "p1".to_owned(),
            title: Some("Alpha chat".to_owned()),
            idle: Some(100.0),
            viewed: None,
            archived: false,
        },
    );
    deliver(
        &mut rt,
        Request::Projects,
        Ok(Payload::Projects {
            projects: vec![project("p1", "Alpha"), project("p2", "Beta")],
            latest_finished: HashMap::new(),
            session_meta,
        }),
    );
    assert!(rt.find("project-p1").is_none());
    assert!(rt.find("archived-project-p1").is_some());
    assert!(rt.find("project-p2").is_some());
    assert!(rt.find("catch-up-session-s1").is_none());

    // Using the project again brings it back into active Projects.
    rt.update(|s, _| s.pending.clear());
    deliver_event(
        &mut rt,
        server_event(
            "evt-project-reuse",
            "session.created",
            serde_json::json!({ "sessionID": "s2", "projectID": "p1" }),
        ),
    );
    assert!(rt.state.settings.archived_projects.is_empty());
    assert_eq!(
        config.settings()["archived_projects"],
        serde_json::json!([])
    );
    rt.frame(0.0);
    assert!(rt.find("project-p1").is_some());
    assert!(rt.find("archived-project-p1").is_none());
}

#[test]
fn headless_session_archive_moves_to_archived_section_and_unarchives() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((900.0, 1200.0));
    rt.update(|s, _| {
        s.projects = vec![project("p1", "Alpha")];
        s.expanded_projects.clear();
        s.expanded_projects.insert("p1".to_owned());
        s.archived_open = true;
        s.settings.archived_projects.clear();
        s.session_meta.clear();
        s.unread_projects.clear();
        s.project_sessions.clear();
        s.project_worktrees.clear();
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Alpha chat"));
        s.composer = TextEdit::new("draft");
        s.composer_buffers.clear();
        s.pending.clear();
    });
    let mut session_meta = HashMap::new();
    session_meta.insert(
        "s1".to_owned(),
        SessionMeta {
            is_subagent: false,
            project_id: "p1".to_owned(),
            title: Some("Alpha chat".to_owned()),
            idle: Some(100.0),
            viewed: None,
            archived: false,
        },
    );
    deliver(
        &mut rt,
        Request::Projects,
        Ok(Payload::Projects {
            projects: vec![project("p1", "Alpha")],
            latest_finished: HashMap::new(),
            session_meta,
        }),
    );
    deliver(
        &mut rt,
        Request::ProjectSessions {
            project_id: "p1".to_owned(),
            directory: "/tmp/p1".to_owned(),
        },
        Ok(Payload::ProjectSessions {
            project_id: "p1".to_owned(),
            sessions: vec![ProjectSession {
                session: session("s1", "Alpha chat"),
                latest_user: None,
            }],
        }),
    );
    deliver(
        &mut rt,
        Request::ProjectWorktrees {
            project_id: "p1".to_owned(),
        },
        Ok(Payload::ProjectWorktrees {
            project_id: "p1".to_owned(),
            worktrees: Vec::new(),
        }),
    );
    assert!(rt.find("project-session-p1-s1").is_some());
    assert!(rt.find("archived-session-s1").is_none());

    right_click(&mut rt, "project-session-p1-s1");
    assert!(rt.find("context-menu-item-archive-session").is_some());
    rt.click("context-menu-item-archive-session");
    rt.frame(0.0);
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::SetSessionArchived {
            session,
            archived: true
        } if session == "s1"
    )));
    deliver(
        &mut rt,
        Request::SetSessionArchived {
            session: "s1".to_owned(),
            archived: true,
        },
        Ok(Payload::SessionArchiveUpdated {
            session_id: "s1".to_owned(),
            archived: true,
        }),
    );
    rt.update(|s, _| s.pending.clear());
    assert!(rt.find("project-session-p1-s1").is_none());
    assert!(rt.find("archived-session-s1").is_some());
    assert!(rt.state.open_session.is_none());
    assert_eq!(
        rt.state.composer_buffers.get("s1").map(|b| b.edit.text.as_str()),
        Some("draft")
    );
    assert!(rt.state.session_meta.get("s1").is_some_and(|meta| meta.archived));

    // Unarchive from the archived row puts the session back into its project.
    right_click(&mut rt, "archived-session-s1");
    assert!(rt.find("context-menu-item-unarchive-session").is_some());
    rt.click("context-menu-item-unarchive-session");
    rt.frame(0.0);
    deliver(
        &mut rt,
        Request::SetSessionArchived {
            session: "s1".to_owned(),
            archived: false,
        },
        Ok(Payload::SessionArchiveUpdated {
            session_id: "s1".to_owned(),
            archived: false,
        }),
    );
    rt.update(|s, _| s.pending.clear());
    assert!(rt.find("archived-session-s1").is_none());
    assert!(rt.find("project-session-p1-s1").is_some());
    assert!(rt.state.session_meta.get("s1").is_some_and(|meta| !meta.archived));
}

fn paste_text(rt: &mut Runtime<State>, text: &str) {
    rt.paste(text);
    rt.frame(0.0);
}

fn autocomplete_catalog(
    directory: Option<String>,
    commands: Vec<CommandInfo>,
    agents: Vec<AgentInfo>,
    skills: Vec<SkillInfo>,
    references: Vec<ReferenceInfo>,
) -> Payload {
    Payload::AutocompleteCatalog {
        directory,
        commands,
        agents,
        skills,
        references,
    }
}

#[test]
fn headless_autocomplete_mentions_and_prompt_attachments() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1100.0, 1400.0));
    seed_conversation(&mut rt);
    alt(&mut rt, 'e');

    paste_text(&mut rt, "@");
    let trigger = rt
        .state
        .autocomplete
        .trigger
        .as_ref()
        .expect("mention popup opens");
    assert_eq!(trigger.mode, AutocompleteMode::Mention);
    assert_eq!(trigger.query, "");
    let directory = Some("/tmp/p1".to_owned());
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::AutocompleteCatalog { directory: dir } if dir == &directory
        )
    }));
    assert!(rt.find("autocomplete").is_some());
    let (composer_rect, _) = rt
        .presented("composer")
        .expect("composer field is presented");
    let (popup_rect, _) = rt
        .presented("autocomplete")
        .expect("autocomplete popup is presented");
    assert!(
        popup_rect[1] + popup_rect[3] <= composer_rect[1] + 0.5,
        "suggestion popup sits above the composer: popup={popup_rect:?} composer={composer_rect:?}"
    );
    assert!(
        (popup_rect[0] - composer_rect[0]).abs() < 1.0,
        "suggestion popup aligns with the composer left edge"
    );
    assert!(
        (popup_rect[2] - composer_rect[2]).abs() < 1.0,
        "suggestion popup matches the composer width: popup={popup_rect:?} composer={composer_rect:?}"
    );
    let (messages_before, _) = rt
        .presented("messages-scroll")
        .expect("messages are presented");

    deliver(
        &mut rt,
        Request::AutocompleteCatalog {
            directory: directory.clone(),
        },
        Ok(autocomplete_catalog(
            directory.clone(),
            vec![CommandInfo {
                name: "review".to_owned(),
                description: Some("review changes".to_owned()),
            }],
            vec![
                AgentInfo {
                    id: "explore".to_owned(),
                    name: "Explore".to_owned(),
                    description: Some("Explore code".to_owned()),
                    mode: Some("subagent".to_owned()),
                    hidden: false,
                },
                AgentInfo {
                    id: "build".to_owned(),
                    name: "Build".to_owned(),
                    description: None,
                    mode: Some("primary".to_owned()),
                    hidden: false,
                },
                AgentInfo {
                    id: "secret".to_owned(),
                    name: "Secret".to_owned(),
                    description: None,
                    mode: Some("subagent".to_owned()),
                    hidden: true,
                },
            ],
            vec![SkillInfo {
                id: "report".to_owned(),
                name: Some("Report".to_owned()),
                description: Some("Make report".to_owned()),
            }],
            vec![
                ReferenceInfo {
                    name: "design".to_owned(),
                    path: "/tmp/p1/design".to_owned(),
                    description: Some("Design docs".to_owned()),
                    hidden: false,
                },
                ReferenceInfo {
                    name: "secret-ref".to_owned(),
                    path: "/tmp/p1/secret".to_owned(),
                    description: None,
                    hidden: true,
                },
            ],
        )),
    );

    // Skills and non-hidden subagents are offered; primary and hidden agents are not.
    let labels: Vec<String> = autocomplete_candidates(&rt.state)
        .into_iter()
        .map(|candidate| candidate.display)
        .collect();
    assert_eq!(labels, ["@report", "@explore", "@design"]);
    assert!(rt.find("autocomplete-item-0").is_some());
    assert!(rt.find("autocomplete-item-1").is_some());
    assert!(rt.find("autocomplete-item-2").is_some());
    assert!(rt.find("autocomplete-item-3").is_none());
    let (messages_after, _) = rt
        .presented("messages-scroll")
        .expect("messages are presented");
    assert_eq!(
        messages_before, messages_after,
        "popup floats over the conversation without shrinking it"
    );

    // Typing narrows agents/skills and asks the server for workspace files.
    paste_text(&mut rt, "exp");
    assert_eq!(rt.state.autocomplete.trigger.as_ref().unwrap().query, "exp");
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::AutocompleteFiles { directory: dir, query }
                if dir == &directory && query == "exp"
        )
    }));
    let candidates = autocomplete_candidates(&rt.state);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].name, "explore");

    deliver(
        &mut rt,
        Request::AutocompleteFiles {
            directory: directory.clone(),
            query: "exp".to_owned(),
        },
        Ok(Payload::AutocompleteFiles {
            directory: directory.clone(),
            query: "exp".to_owned(),
            entries: vec![
                FileSystemEntry {
                    path: "src/explore.rs".to_owned(),
                    kind: FileSystemKind::File,
                },
                FileSystemEntry {
                    path: "src/exp/".to_owned(),
                    kind: FileSystemKind::Directory,
                },
            ],
        }),
    );
    let displays: Vec<String> = autocomplete_candidates(&rt.state)
        .into_iter()
        .map(|candidate| candidate.display)
        .collect();
    assert_eq!(displays, ["@explore", "src/explore.rs", "src/exp/"]);

    // Down selects the first server file; Enter completes it and closes the popup.
    key(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.autocomplete.selected, 1);
    key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.composer.text, "@src/explore.rs ");
    assert!(rt.state.autocomplete.trigger.is_none());
    assert_eq!(rt.state.composer_mentions.len(), 1);
    assert_eq!(rt.state.composer_mentions[0].token, "@src/explore.rs");

    // Ctrl+Enter sends the structured file mention alongside the prompt text.
    rt.update(|s, _| s.pending.clear());
    ctrl(&mut rt, Key::Enter);
    assert!(rt.state.composer.text.is_empty());
    let prompt = rt
        .state
        .pending
        .values()
        .find_map(|request| match request {
            Request::Prompt { session, input } if session == "s1" => Some(input.clone()),
            _ => None,
        })
        .expect("prompt request");
    assert_eq!(prompt.text, "@src/explore.rs");
    assert_eq!(prompt.files.len(), 1);
    assert_eq!(prompt.files[0].uri, "file:///tmp/p1/src/explore.rs");
    assert_eq!(prompt.files[0].name.as_deref(), Some("src/explore.rs"));
    assert_eq!(
        prompt.files[0].mention,
        Some(PromptMention {
            start: 0,
            end: 15,
            text: "@src/explore.rs".to_owned(),
        })
    );
    assert!(prompt.agents.is_empty());
    assert!(prompt.skills.is_empty());

    // Selecting a skill records its attachment; the catalog remains cached for the directory.
    rt.update(|s, _| s.pending.clear());
    paste_text(&mut rt, "@report");
    deliver(
        &mut rt,
        Request::AutocompleteFiles {
            directory: directory.clone(),
            query: "report".to_owned(),
        },
        Ok(Payload::AutocompleteFiles {
            directory: directory.clone(),
            query: "report".to_owned(),
            entries: Vec::new(),
        }),
    );
    let candidates = autocomplete_candidates(&rt.state);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].display, "@report");
    key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.composer.text, "@report ");
    rt.update(|s, _| s.pending.clear());
    ctrl(&mut rt, Key::Enter);
    let prompt = rt
        .state
        .pending
        .values()
        .find_map(|request| match request {
            Request::Prompt { session, input } if session == "s1" => Some(input.clone()),
            _ => None,
        })
        .expect("prompt request");
    assert_eq!(prompt.text, "@report");
    assert!(prompt.files.is_empty());
    assert_eq!(prompt.skills.len(), 1);
    assert_eq!(prompt.skills[0].id, "report");
    assert_eq!(
        prompt.skills[0].mention,
        Some(PromptMention {
            start: 0,
            end: 7,
            text: "@report".to_owned(),
        })
    );

    // Bare @ lists cached skills and agents; Down picks a subagent mention.
    rt.update(|s, _| s.pending.clear());
    paste_text(&mut rt, "@");
    assert_eq!(autocomplete_candidates(&rt.state)[1].display, "@explore");
    key(&mut rt, Key::Down, Mods::default());
    key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.composer.text, "@explore ");
    rt.update(|s, _| s.pending.clear());
    ctrl(&mut rt, Key::Enter);
    let prompt = rt
        .state
        .pending
        .values()
        .find_map(|request| match request {
            Request::Prompt { session, input } if session == "s1" => Some(input.clone()),
            _ => None,
        })
        .expect("prompt request");
    assert_eq!(prompt.text, "@explore");
    assert_eq!(prompt.agents.len(), 1);
    assert_eq!(prompt.agents[0].name, "explore");
    assert_eq!(
        prompt.agents[0].mention,
        Some(PromptMention {
            start: 0,
            end: 8,
            text: "@explore".to_owned(),
        })
    );
}

#[test]
fn headless_autocomplete_commands_navigation_and_execution() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1000.0, 1200.0));
    seed_conversation(&mut rt);
    alt(&mut rt, 'e');

    paste_text(&mut rt, "/");
    let trigger = rt
        .state
        .autocomplete
        .trigger
        .as_ref()
        .expect("command popup opens");
    assert_eq!(trigger.mode, AutocompleteMode::Command);
    assert_eq!(trigger.query, "");
    let directory = Some("/tmp/p1".to_owned());
    deliver(
        &mut rt,
        Request::AutocompleteCatalog {
            directory: directory.clone(),
        },
        Ok(autocomplete_catalog(
            directory.clone(),
            vec![
                CommandInfo {
                    name: "review".to_owned(),
                    description: Some("review changes".to_owned()),
                },
                CommandInfo {
                    name: "init".to_owned(),
                    description: Some("guided setup".to_owned()),
                },
            ],
            Vec::new(),
            Vec::new(),
            Vec::new(),
        )),
    );
    let displays: Vec<String> = autocomplete_candidates(&rt.state)
        .into_iter()
        .map(|candidate| candidate.display)
        .collect();
    assert_eq!(
        displays,
        [
            "/brainstorm",
            "/compact",
            "/export",
            "/find",
            "/fork",
            "/mcps",
            "/new",
            "/redo",
            "/rename",
            "/stats",
            "/timeline",
            "/undo",
            "/init",
        ]
    );

    // Up wraps to the end; Down wraps to the start; Ctrl+P/Ctrl+N mirror Up/Down.
    let last = displays.len() - 1;
    key(&mut rt, Key::Up, Mods::default());
    assert_eq!(rt.state.autocomplete.selected, last);
    key(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.autocomplete.selected, 0);
    ctrl(&mut rt, Key::Command('p'));
    assert_eq!(rt.state.autocomplete.selected, last);
    ctrl(&mut rt, Key::Command('n'));
    assert_eq!(rt.state.autocomplete.selected, 0);

    // Query filters commands by name and Enter completes the selected command.
    paste_text(&mut rt, "review");
    let candidates = autocomplete_candidates(&rt.state);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].display, "/review");
    key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.composer.text, "/review ");
    assert!(rt.state.autocomplete.trigger.is_none());

    // Arguments stay in the prompt body and Ctrl+Enter runs the server command.
    paste_text(&mut rt, "commit");
    rt.update(|s, _| s.pending.clear());
    ctrl(&mut rt, Key::Enter);
    assert!(rt.state.composer.text.is_empty());
    let command = rt
        .state
        .pending
        .values()
        .find_map(|request| match request {
            Request::Command { session, input } if session == "s1" => Some(input.clone()),
            _ => None,
        })
        .expect("command request");
    assert_eq!(command.name, "review");
    assert_eq!(command.text, "commit");
    assert!(command.files.is_empty());

    // Escape dismisses the popup without editing text; the next keystroke reopens it.
    rt.update(|s, _| s.pending.clear());
    paste_text(&mut rt, "/");
    assert!(rt.state.autocomplete.trigger.is_some());
    key(&mut rt, Key::Escape, Mods::default());
    assert!(rt.state.autocomplete.trigger.is_none());
    assert_eq!(rt.state.composer.text, "/");
    paste_text(&mut rt, "i");
    let trigger = rt
        .state
        .autocomplete
        .trigger
        .clone()
        .expect("reopened after typing");
    assert_eq!(trigger.query, "i");
    let candidates = autocomplete_candidates(&rt.state);
    assert_eq!(candidates[0].display, "/init");
    key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.composer.text, "/init ");
}

fn model_info(id: &str, provider_id: &str, name: &str, variants: &[&str]) -> ModelInfo {
    ModelInfo {
        id: id.to_owned(),
        model_id: id.to_owned(),
        provider_id: provider_id.to_owned(),
        name: name.to_owned(),
        kind: Some("chat".to_owned()),
        variants: variants
            .iter()
            .map(|id| opencode_sdk::ModelVariant {
                id: (*id).to_owned(),
            })
            .collect(),
        enabled: true,
    }
}

#[test]
fn headless_composer_agent_model_and_thinking_pickers() {
    let _lock = lock();
    let config = TestConfig::new();
    let mut rt = runtime((1100.0, 1200.0));
    seed_conversation(&mut rt);
    rt.update(|s, _| {
        let session = s.session.as_mut().expect("seeded session");
        session.agent = Some("build".to_owned());
        session.model = Some(ModelRef {
            id: "muse-ember-1.1".to_owned(),
            provider_id: "opencode-go".to_owned(),
            variant: Some("high".to_owned()),
        });
    });
    rt.frame(0.0);

    // Loading the session queues the agent/model/provider catalog for its directory.
    let directory = Some("/tmp/p1".to_owned());
    assert!(rt.state.pending.values().any(|request| {
        matches!(request, Request::SessionOptions { directory: dir } if dir == &directory)
    }));
    deliver(
        &mut rt,
        Request::SessionOptions {
            directory: directory.clone(),
        },
        Ok(Payload::SessionOptions {
            directory: directory.clone(),
            agents: vec![
                AgentInfo {
                    id: "build".to_owned(),
                    name: "Build".to_owned(),
                    description: Some("Default agent".to_owned()),
                    mode: Some("primary".to_owned()),
                    hidden: false,
                },
                AgentInfo {
                    id: "plan".to_owned(),
                    name: "Plan".to_owned(),
                    description: Some("Plan changes".to_owned()),
                    mode: Some("primary".to_owned()),
                    hidden: false,
                },
                AgentInfo {
                    id: "explore".to_owned(),
                    name: "Explore".to_owned(),
                    description: None,
                    mode: Some("subagent".to_owned()),
                    hidden: false,
                },
                AgentInfo {
                    id: "compaction".to_owned(),
                    name: "Compaction".to_owned(),
                    description: None,
                    mode: Some("primary".to_owned()),
                    hidden: true,
                },
            ],
            models: vec![
                model_info(
                    "muse-ember-1.1",
                    "opencode-go",
                    "Muse Ember 1.1",
                    &["low", "high", "max"],
                ),
                model_info(
                    "claude-opus-5",
                    "opencode",
                    "Claude Opus 5",
                    &["low", "high"],
                ),
                ModelInfo {
                    enabled: false,
                    ..model_info("disabled", "opencode", "Disabled", &[])
                },
            ],
            default_model: Some(model_info(
                "deepseek-v4.1-flash",
                "opencode-go",
                "DeepSeek V4.1 Flash",
                &["low", "high"],
            )),
            providers: vec![
                ProviderInfo {
                    id: "opencode-go".to_owned(),
                    name: "OpenCode Go".to_owned(),
                },
                ProviderInfo {
                    id: "opencode".to_owned(),
                    name: "OpenCode API".to_owned(),
                },
            ],
        }),
    );

    // The selector bar sits below the composer row and shows the session values.
    let (composer, _) = rt.presented("composer").expect("composer field");
    let (options, _) = rt
        .presented("composer-options")
        .expect("composer options bar");
    assert!(options[1] >= composer[1] + composer[3] - 0.5);
    assert!(rt.find("composer-agent").is_some());
    assert!(rt.find("composer-model").is_some());
    assert!(rt.find("composer-thinking").is_some());
    assert_eq!(agent_display_label(&rt.state), "Build");
    assert_eq!(model_display_label(&rt.state), "Muse Ember 1.1");
    assert_eq!(thinking_display_label(&rt.state), "High");

    // Agent picker excludes subagents and hidden agents, floats above its chip, and switches.
    rt.click("composer-agent");
    rt.frame(0.0);
    let (agent_chip, _) = rt.presented("composer-agent").expect("agent chip");
    let (popup, _) = rt.presented("composer-option-popup").expect("agent popup");
    assert!(popup[1] + popup[3] <= agent_chip[1] + 0.5);
    assert!(rt.find("composer-option-item-0").is_some());
    assert!(rt.find("composer-option-item-1").is_some());
    assert!(rt.find("composer-option-item-2").is_none());
    rt.click("composer-option-item-1");
    rt.frame(0.0);
    assert!(rt.state.session_options.popup.is_none());
    assert!(matches!(
        rt.state.pending.values().find(|request| matches!(request, Request::SwitchAgent { .. })),
        Some(Request::SwitchAgent { session, agent }) if session == "s1" && agent == "plan"
    ));
    let request = rt
        .state
        .pending
        .values()
        .find(|request| matches!(request, Request::SwitchAgent { .. }))
        .cloned()
        .unwrap();
    deliver(
        &mut rt,
        request,
        Ok(Payload::AgentSwitched {
            session_id: "s1".to_owned(),
            agent: "plan".to_owned(),
        }),
    );
    assert_eq!(
        rt.state.session.as_ref().unwrap().agent.as_deref(),
        Some("plan")
    );
    assert_eq!(agent_display_label(&rt.state), "Plan");
    rt.update(|s, _| s.pending.clear());

    // Model picker lists enabled chat models, focuses its search field, and filters by query.
    rt.click("composer-model");
    rt.frame(0.0);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("composer-model-search"),
        "opening the model picker focuses search"
    );
    assert!(rt.find("composer-option-item-0").is_some());
    assert!(rt.find("composer-option-item-1").is_some());
    assert!(rt.find("composer-option-item-2").is_none());
    paste_text(&mut rt, "claude");
    assert_eq!(
        model_choice_rows(&rt.state)
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        ["claude-opus-5"]
    );
    assert!(rt.find("composer-option-item-0").is_some());
    assert!(rt.find("composer-option-item-1").is_none());
    key(&mut rt, Key::Escape, Mods::default());
    assert!(rt.state.session_options.popup.is_none());
    assert_eq!(focused_key(&rt).as_deref(), Some("composer"));

    // Reopening clears the query; starring a model keeps the popup open and moves it first.
    rt.click("composer-model");
    rt.frame(0.0);
    assert_eq!(rt.state.session_options.model_search.text, "");
    assert!(rt.find("composer-option-item-0").is_some());
    assert!(rt.find("composer-option-item-1").is_some());
    rt.click("composer-model-star-1");
    rt.frame(0.0);
    assert_eq!(
        rt.state.settings.favorite_models,
        ["opencode/claude-opus-5"]
    );
    assert_eq!(
        config.settings()["favorite_models"],
        serde_json::json!(["opencode/claude-opus-5"])
    );
    assert!(
        rt.state.session_options.popup.is_some(),
        "starring a model keeps the picker open"
    );
    assert!(
        !rt.state
            .pending
            .values()
            .any(|request| matches!(request, Request::SwitchModel { .. })),
        "starring a model does not switch to it"
    );
    assert_eq!(
        model_choice_rows(&rt.state)
            .iter()
            .map(|model| model.name.as_str())
            .collect::<Vec<_>>(),
        ["Claude Opus 5", "Muse Ember 1.1"]
    );
    rt.click("composer-option-item-0");
    rt.frame(0.0);
    let request = rt
        .state
        .pending
        .values()
        .find(|request| matches!(request, Request::SwitchModel { .. }))
        .cloned()
        .expect("switch model request");
    assert!(matches!(
        &request,
        Request::SwitchModel { session, model }
            if session == "s1"
                && model.provider_id == "opencode"
                && model.id == "claude-opus-5"
                && model.variant.as_deref() == Some("high")
    ));
    let model = ModelRef {
        id: "claude-opus-5".to_owned(),
        provider_id: "opencode".to_owned(),
        variant: Some("high".to_owned()),
    };
    deliver(
        &mut rt,
        request,
        Ok(Payload::ModelSwitched {
            session_id: "s1".to_owned(),
            model,
        }),
    );
    assert_eq!(model_display_label(&rt.state), "Claude Opus 5");
    rt.update(|s, _| s.pending.clear());

    // Thinking picker offers Default plus the selected model's variants.
    rt.click("composer-thinking");
    rt.frame(0.0);
    assert_eq!(thinking_display_label(&rt.state), "High");
    assert!(rt.find("composer-option-item-0").is_some());
    assert!(rt.find("composer-option-item-1").is_some());
    assert!(rt.find("composer-option-item-2").is_some());
    assert!(rt.find("composer-option-item-3").is_none());
    rt.click("composer-option-item-1");
    rt.frame(0.0);
    let request = rt
        .state
        .pending
        .values()
        .find(|request| matches!(request, Request::SwitchModel { .. }))
        .cloned()
        .expect("switch thinking request");
    assert!(
        matches!(
            &request,
            Request::SwitchModel { session, model }
                if session == "s1"
                    && model.provider_id == "opencode"
                    && model.id == "claude-opus-5"
                    && model.variant.as_deref() == Some("low")
        ),
        "unexpected request: {request:?}"
    );
    deliver(
        &mut rt,
        request,
        Ok(Payload::ModelSwitched {
            session_id: "s1".to_owned(),
            model: ModelRef {
                id: "claude-opus-5".to_owned(),
                provider_id: "opencode".to_owned(),
                variant: Some("low".to_owned()),
            },
        }),
    );
    assert_eq!(thinking_display_label(&rt.state), "Low");
    rt.update(|s, _| s.pending.clear());

    // Choosing Default clears the variant from the model reference.
    rt.click("composer-thinking");
    rt.frame(0.0);
    rt.click("composer-option-item-0");
    rt.frame(0.0);
    let request = rt
        .state
        .pending
        .values()
        .find(|request| matches!(request, Request::SwitchModel { .. }))
        .cloned()
        .expect("default thinking request");
    assert!(
        matches!(
            &request,
            Request::SwitchModel { session, model }
                if session == "s1" && model.variant.is_none()
        ),
        "unexpected request: {request:?}"
    );
    deliver(
        &mut rt,
        request,
        Ok(Payload::ModelSwitched {
            session_id: "s1".to_owned(),
            model: ModelRef {
                id: "claude-opus-5".to_owned(),
                provider_id: "opencode".to_owned(),
                variant: None,
            },
        }),
    );
    assert_eq!(thinking_display_label(&rt.state), "Default");
    rt.update(|s, _| s.pending.clear());

    // Escape dismisses the picker popup without changing anything.
    rt.click("composer-thinking");
    rt.frame(0.0);
    assert!(rt.find("composer-option-popup").is_some());
    key(&mut rt, Key::Escape, Mods::default());
    assert!(rt.state.session_options.popup.is_none());
    assert!(rt.find("composer-option-popup").is_none());

    // Favorite models persist across app restarts.
    drop(rt);
    let mut reloaded = runtime((1100.0, 1200.0));
    reloaded.frame(0.0);
    assert_eq!(
        reloaded.state.settings.favorite_models,
        ["opencode/claude-opus-5"]
    );
}

#[test]
fn headless_composer_attachments_send_icon_and_sync_conveyor() {
    let _lock = lock();
    let config = TestConfig::new();
    let mut rt = runtime((1000.0, 1200.0));
    seed_conversation(&mut rt);

    // The Send button is an icon with an accessible label, not a text button.
    assert!(rt.find("send").is_some());
    assert!(rt.find("send-icon").is_some());
    assert!(
        rt.elements()
            .iter()
            .all(|element| element.text.as_deref() != Some("Send")),
        "Send label should not be rendered as text"
    );

    // The plus button sits next to the composer and opens an anchored file-options popup.
    let (attachment_button, _) = rt.presented("composer-attachment").expect("attachment button");
    let (composer_field, _) = rt.presented("composer").expect("composer field");
    assert!(
        attachment_button[0] + attachment_button[2] <= composer_field[0] + 0.5,
        "attachment button sits left of the composer field"
    );
    rt.click("composer-attachment");
    rt.frame(0.0);
    assert!(rt.state.attachment_menu_open);
    assert!(rt.find("composer-attachment-files").is_some());
    assert!(rt.find("composer-attachment-images").is_some());
    let (popup, _) = rt
        .presented("composer-attachment-popup")
        .expect("attachment popup");
    assert!(
        popup[1] + popup[3] <= attachment_button[1] + 0.5,
        "attachment popup is anchored above the plus button"
    );
    key(&mut rt, Key::Escape, Mods::default());
    assert!(!rt.state.attachment_menu_open);
    assert!(rt.find("composer-attachment-popup").is_none());

    // Choosing Files opens a multi-select handle picker and closes the popup.
    rt.click("composer-attachment");
    rt.frame(0.0);
    rt.click("composer-attachment-files");
    rt.frame(0.0);
    assert!(!rt.state.attachment_menu_open);
    assert!(rt.file_dialog().is_some());
    assert!(rt.file_dialog_handles());
    assert!(rt.file_dialog_multiple());
    assert_eq!(rt.file_dialog().unwrap().0, rune::FileDialogKind::Open);

    rt.resolve_file_dialog_handles(Some(vec![
        FileHandle::from_bytes("note.txt", b"hello".to_vec()),
        FileHandle::from_bytes("photo.png", vec![137, 80, 78, 71]),
    ]))
    .expect("resolve picked files");
    rt.frame(0.0);
    rt.frame(0.0);
    let mut requests: Vec<Request> = rt
        .state
        .pending
        .values()
        .filter(|request| matches!(request, Request::ReadAttachment { .. }))
        .cloned()
        .collect();
    requests.sort_by_key(|request| match request {
        Request::ReadAttachment { handle, .. } => handle.0.name().to_owned(),
        _ => String::new(),
    });
    assert_eq!(requests.len(), 2);
    assert_eq!(rt.state.attachment_loading, 2);
    rt.update(|s, _| s.pending.clear());
    for request in requests {
        let payload = match &request {
            Request::ReadAttachment { handle, .. } => {
                prepare_attachment(&handle.0).expect("prepare attachment")
            }
            _ => unreachable!(),
        };
        deliver(&mut rt, request, Ok(payload));
    }
    assert_eq!(rt.state.attachment_loading, 0);
    assert_eq!(rt.state.composer_files.len(), 2);
    assert_eq!(
        rt.state.composer_files[0].file.uri,
        "data:text/plain;base64,aGVsbG8="
    );
    assert_eq!(
        rt.state.composer_files[0].file.name.as_deref(),
        Some("note.txt")
    );
    assert!(!rt.state.composer_files[0].is_image);
    assert!(rt.state.composer_files[1].is_image);
    assert!(
        rt.state.composer_files[1]
            .file
            .uri
            .starts_with("data:image/png;base64,")
    );
    assert!(rt.find("composer-attachment-0").is_some());
    assert!(rt.find("composer-attachment-1").is_some());

    // Attached files can be removed individually.
    rt.click("composer-attachment-remove-1");
    rt.frame(0.0);
    assert_eq!(rt.state.composer_files.len(), 1);
    assert!(rt.find("composer-attachment-1").is_none());

    // Sending includes attached files and clears the composer attachment bar.
    rt.update(|s, _| s.pending.clear());
    alt(&mut rt, 'e');
    paste_text(&mut rt, "see attached");
    ctrl(&mut rt, Key::Enter);
    let prompt = rt
        .state
        .pending
        .values()
        .find_map(|request| match request {
            Request::Prompt { session, input } if session == "s1" => Some(input.clone()),
            _ => None,
        })
        .expect("prompt request");
    assert_eq!(prompt.text, "see attached");
    assert_eq!(prompt.files.len(), 1);
    assert_eq!(prompt.files[0].uri, "data:text/plain;base64,aGVsbG8=");
    assert_eq!(prompt.files[0].name.as_deref(), Some("note.txt"));
    assert!(prompt.files[0].mention.is_none());
    assert!(rt.state.composer_files.is_empty());
    assert!(rt.find("composer-attachment-0").is_none());

    // The Send icon also sends an attachment-only prompt.
    rt.update(|s, _| {
        s.pending.clear();
        s.composer_files.push(ComposerAttachment {
            file: PromptFileAttachment {
                uri: "data:text/plain;base64,aGk=".to_owned(),
                name: Some("only.txt".to_owned()),
                mention: None,
            },
            is_image: false,
        });
    });
    rt.click("send");
    rt.frame(0.0);
    let prompt = rt
        .state
        .pending
        .values()
        .find_map(|request| match request {
            Request::Prompt { session, input } if session == "s1" => Some(input.clone()),
            _ => None,
        })
        .expect("attachment-only prompt request");
    assert_eq!(prompt.text, "");
    assert_eq!(prompt.files.len(), 1);
    assert_eq!(prompt.files[0].name.as_deref(), Some("only.txt"));

    // Path-backed files are inlined so remote servers do not need the client's filesystem.
    let path = config.root.join("foo.txt");
    fs::write(&path, b"hello").expect("write attachment fixture");
    match prepare_attachment(&FileHandle::from_path(&path)).expect("path attachment") {
        Payload::AttachmentReady {
            name,
            uri,
            is_image,
            ..
        } => {
            assert_eq!(name, "foo.txt");
            assert_eq!(uri, "data:text/plain;base64,aGVsbG8=");
            assert!(!is_image);
        }
        _ => panic!("expected attachment payload"),
    }

    // A conveyor loop of accent color appears above the composer container while syncing.
    rt.update(|s, _| {
        s.pending.clear();
        s.event_status = EventStatus::Connected;
        s.event_connected_once = true;
    });
    rt.frame(0.0);
    assert!(rt.find("sync-conveyor").is_none());
    rt.update(|s, _| {
        s.pending.insert(9999, Request::Running);
    });
    rt.frame(0.0);
    assert!(rt.find("sync-conveyor").is_some());
    let (conveyor, _) = rt.presented("sync-conveyor").expect("sync conveyor");
    let (shell, _) = rt.presented("composer-shell").expect("composer shell");
    assert!(
        conveyor[1] + conveyor[3] <= shell[1] + 0.5,
        "conveyor sits directly above the composer container"
    );
    rt.update(|s, _| s.pending.clear());
    rt.frame(0.0);
    assert!(rt.find("sync-conveyor").is_none());

    // Reconnecting after a connection also counts as syncing.
    rt.update(|s, _| s.event_status = EventStatus::Disconnected);
    rt.frame(0.0);
    assert!(rt.find("sync-conveyor").is_some());
}

#[test]
fn headless_conversation_shows_agent_working_indicator() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1000.0, 1200.0));
    seed_conversation(&mut rt);
    rt.update(|s, _| {
        s.pending.clear();
        s.running.clear();
    });
    rt.frame(0.0);
    assert!(rt.find("agent-working").is_none());

    rt.update(|s, _| s.running.push(session("s1", "Headless chat")));
    rt.frame(0.0);
    assert!(rt.find("agent-working").is_some());
    let (working, _) = rt.presented("agent-working").expect("agent working indicator");
    let (messages, _) = rt.presented("messages-scroll").expect("messages view");
    let (shell, _) = rt.presented("composer-shell").expect("composer shell");
    assert!(
        working[1] >= messages[1] + messages[3] - 0.5,
        "working indicator sits below the conversation"
    );
    assert!(
        working[1] + working[3] <= shell[1] + 0.5,
        "working indicator sits above the composer"
    );
    let dot = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some("agent-working-dot"))
        .expect("agent working dot");
    assert!(dot.loop_phase.is_some(), "working dot blinks");

    // Another session running does not mark the open conversation as working.
    rt.update(|s, _| s.running = vec![session("s2", "Other chat")]);
    rt.frame(0.0);
    assert!(rt.find("agent-working").is_none());
}

#[test]
fn headless_composer_buffers_are_per_session() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1000.0, 1000.0));
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "First"));
        s.messages.clear();
        s.pending.clear();
        s.composer = TextEdit::new("see @a.txt now");
        s.composer.set_caret(7);
        s.composer_mentions.push(ComposerMention {
            kind: ComposerMentionKind::File {
                uri: "file://a.txt".to_owned(),
                name: "a.txt".to_owned(),
            },
            token: "@a.txt".to_owned(),
            start: 4,
            end: 10,
        });
        s.composer_files.push(ComposerAttachment {
            file: PromptFileAttachment {
                uri: "data:text/plain;base64,YQ==".to_owned(),
                name: Some("a.txt".to_owned()),
                mention: None,
            },
            is_image: false,
        });
        s.attachment_loading = 1;
    });

    rt.update(|s, _| open_session(s, "s2".to_owned()));
    assert_eq!(rt.state.open_session.as_deref(), Some("s2"));
    assert!(rt.state.composer.text.is_empty());
    assert_eq!(rt.state.composer_mentions.len(), 0);
    assert_eq!(rt.state.composer_files.len(), 0);
    assert_eq!(rt.state.attachment_loading, 0);

    rt.update(|s, _| {
        s.composer = TextEdit::new("beta draft");
        s.composer.set_caret(4);
    });
    rt.update(|s, _| open_session(s, "s1".to_owned()));
    assert_eq!(rt.state.composer.text, "see @a.txt now");
    assert_eq!(rt.state.composer.focus, 7);
    assert_eq!(rt.state.composer_mentions.len(), 1);
    assert_eq!(rt.state.composer_files.len(), 1);
    assert_eq!(rt.state.attachment_loading, 1);

    rt.update(|s, _| open_session(s, "s2".to_owned()));
    assert_eq!(rt.state.composer.text, "beta draft");
    assert_eq!(rt.state.composer.focus, 4);

    // Sending clears only the open session's buffer.
    rt.update(|s, _| s.pending.clear());
    ctrl(&mut rt, Key::Enter);
    assert!(rt.state.composer.text.is_empty());
    assert!(
        rt.state
            .pending
            .values()
            .any(|request| matches!(request, Request::Prompt { session, .. } if session == "s2"))
    );
    rt.update(|s, _| open_session(s, "s1".to_owned()));
    assert_eq!(rt.state.composer.text, "see @a.txt now");
    rt.update(|s, _| open_session(s, "s2".to_owned()));
    assert!(rt.state.composer.text.is_empty());

    // Attachments finishing in the background land in their originating session.
    rt.update(|s, _| begin_attachment_loading(s, Some("s1")));
    let finished = finish_attachment_loading(&mut rt.state, Some("s1"));
    assert!(finished);
    assert!(add_attachment_for_session(
        &mut rt.state,
        Some("s1"),
        ComposerAttachment {
            file: PromptFileAttachment {
                uri: "data:text/plain;base64,Yg==".to_owned(),
                name: Some("later.txt".to_owned()),
                mention: None,
            },
            is_image: false,
        },
    ));
    rt.update(|s, _| open_session(s, "s1".to_owned()));
    assert_eq!(rt.state.composer_files.len(), 2);
    assert!(rt
        .state
        .composer_files
        .iter()
        .any(|item| item.file.name.as_deref() == Some("later.txt")));

    // Deleting the session drops its composer buffer.
    rt.update(|s, _| {
        let _ = remove_session(s, "s1");
    });
    assert!(rt.state.open_session.is_none());
    assert!(rt.state.composer.text.is_empty());
    rt.update(|s, _| open_session(s, "s1".to_owned()));
    assert!(rt.state.composer.text.is_empty());
    assert!(rt.state.composer_files.is_empty());
    assert!(rt.state.composer_mentions.is_empty());
}

#[test]
fn headless_focus_navigation_scrolls_conversation_to_follow_focus() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((900.0, 520.0));
    let mut messages = Vec::new();
    for index in 0..24 {
        messages.push(user_message(
            &format!("u{index}"),
            &format!("question {index}\nsecond line"),
        ));
        messages.push(assistant_message(
            &format!("a{index}"),
            vec![part(
                ContentKind::Text,
                Some(&format!("answer {index}\nsecond line")),
            )],
        ));
    }
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Long chat"));
        s.messages = messages;
        s.focused_target = None;
        s.pending.clear();
    });
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }

    let settle = |rt: &mut Runtime<State>| {
        for _ in 0..30 {
            if !rt.frame(1.0 / 60.0) {
                break;
            }
        }
    };
    let check_focus_visible = |rt: &Runtime<State>, step: usize| {
        let target = rt.state.focused_target.clone().expect("focused target");
        let (viewport, _) = rt.presented("messages-scroll").expect("messages viewport");
        let row = rt
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(target.as_str()) && !element.exiting)
            .unwrap_or_else(|| panic!("step {step}: focused row {target} is not mounted"));
        let top = row.rect[1];
        let bottom = row.rect[1] + row.rect[3];
        let view_top = viewport[1];
        let view_bottom = viewport[1] + viewport[3];
        assert!(
            top >= view_top - 1.0 && bottom <= view_bottom + 1.0,
            "step {step}: focused {target} rect {:?} leaves viewport {:?}",
            row.rect,
            viewport
        );
    };

    alt(&mut rt, 'c');
    settle(&mut rt);
    check_focus_visible(&rt, 0);
    for step in 1..=12 {
        alt_key(&mut rt, Key::Up);
        settle(&mut rt);
        check_focus_visible(&rt, step);
    }
    alt(&mut rt, 'f');
    settle(&mut rt);
    check_focus_visible(&rt, 13);
    for step in 14..=26 {
        alt_key(&mut rt, Key::Down);
        settle(&mut rt);
        check_focus_visible(&rt, step);
    }
}

#[test]
fn headless_focus_navigation_scrolls_expanded_group_steps_into_view() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((900.0, 520.0));
    let mut messages = Vec::new();
    for index in 0..12 {
        messages.push(user_message(
            &format!("u{index}"),
            &format!("question {index}"),
        ));
        if index < 11 {
            messages.push(assistant_message(
                &format!("a{index}"),
                vec![part(ContentKind::Text, Some(&format!("answer {index}")))],
            ));
        }
    }
    let steps = (0..12)
        .map(|index| {
            if index % 2 == 0 {
                part(ContentKind::Reasoning, Some(&format!("thinking {index}")))
            } else {
                let mut tool = part(ContentKind::Tool, Some("tool output"));
                tool.extra
                    .insert("name".to_owned(), Value::String("shell".to_owned()));
                tool
            }
        })
        .collect();
    messages.push(assistant_message("a11", steps));
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Group chat"));
        s.messages = messages;
        s.focused_target = None;
        s.open_blocks.clear();
        s.pending.clear();
    });
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    let settle = |rt: &mut Runtime<State>| {
        for _ in 0..30 {
            if !rt.frame(1.0 / 60.0) {
                break;
            }
        }
    };
    let check_step_visible = |rt: &Runtime<State>, step: usize| {
        let target = rt.state.focused_target.clone().expect("focused target");
        let (viewport, _) = rt.presented("messages-scroll").expect("messages viewport");
        let header_key = format!("drawer-{target}");
        let header = rt
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(header_key.as_str()) && !element.exiting)
            .unwrap_or_else(|| panic!("step {step}: focused header {header_key} is not mounted"));
        let top = header.rect[1];
        let bottom = header.rect[1] + header.rect[3];
        let view_top = viewport[1];
        let view_bottom = viewport[1] + viewport[3];
        assert!(
            top >= view_top - 1.0 && bottom <= view_bottom + 1.0,
            "step {step}: focused {target} rect {:?} leaves viewport {:?}",
            header.rect,
            viewport
        );
    };

    alt(&mut rt, 'c');
    assert_eq!(rt.state.focused_target.as_deref(), Some("a11:0"));
    alt_key(&mut rt, Key::Right);
    settle(&mut rt);
    assert_eq!(rt.state.focused_target.as_deref(), Some("a11:0/step-0"));
    check_step_visible(&rt, 0);
    for step in 1..=10 {
        alt_key(&mut rt, Key::Down);
        settle(&mut rt);
        check_step_visible(&rt, step);
    }
}

#[test]
fn headless_viewing_session_marks_idle_viewed() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1000.0, 800.0));
    let mut unread = session("s1", "Unread chat");
    unread.time.idle = Some(500.0);
    unread.time.viewed = None;
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.pending.clear();
    });
    deliver(
        &mut rt,
        Request::Session("s1".to_owned()),
        Ok(Payload::Session(Box::new(unread.clone()))),
    );
    let view_requests: Vec<f64> = rt
        .state
        .pending
        .values()
        .filter_map(|request| match request {
            Request::ViewSession { session, idle } if session == "s1" => Some(*idle),
            _ => None,
        })
        .collect();
    assert_eq!(view_requests, [500.0]);

    rt.update(|s, _| s.pending.clear());
    deliver(
        &mut rt,
        Request::ViewSession {
            session: "s1".to_owned(),
            idle: 500.0,
        },
        Ok(Payload::SessionViewed {
            session_id: "s1".to_owned(),
            idle: 500.0,
        }),
    );
    assert_eq!(rt.state.session.as_ref().unwrap().time.viewed, Some(500.0));

    // An already-viewed session sends nothing; a new idle transition sends again.
    rt.update(|s, _| s.pending.clear());
    let mut viewed = session("s1", "Viewed chat");
    viewed.time.idle = Some(500.0);
    viewed.time.viewed = Some(500.0);
    deliver(
        &mut rt,
        Request::Session("s1".to_owned()),
        Ok(Payload::Session(Box::new(viewed))),
    );
    assert!(
        !rt.state
            .pending
            .values()
            .any(|request| matches!(request, Request::ViewSession { .. })),
        "viewed sessions do not request another view"
    );
    let mut newly_idle = session("s1", "New activity");
    newly_idle.time.idle = Some(900.0);
    newly_idle.time.viewed = Some(500.0);
    deliver(
        &mut rt,
        Request::Session("s1".to_owned()),
        Ok(Payload::Session(Box::new(newly_idle))),
    );
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::ViewSession { session, idle } if session == "s1" && *idle == 900.0
        )
    }));
}

#[test]
fn headless_renders_all_message_kinds() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1100.0, 2600.0));

    let make = |id: &str, kind: MessageKind, text: Option<&str>, extra: Value| SessionMessage {
        id: id.to_owned(),
        time: MessageTime::default(),
        kind,
        text: text.map(str::to_owned),
        content: Vec::new(),
        extra: extra.as_object().cloned().unwrap_or_default(),
    };

    let mut messages = vec![
        user_message("u0", "hello"),
        assistant_message("a0", vec![part(ContentKind::Text, Some("reply"))]),
        make(
            "syn",
            MessageKind::Synthetic,
            Some("synthetic body"),
            serde_json::json!({"description": "Injected context"}),
        ),
        make(
            "sys",
            MessageKind::System,
            Some("system body"),
            serde_json::json!({"description": "System note"}),
        ),
        make(
            "sk",
            MessageKind::Skill,
            Some("skill instructions body"),
            serde_json::json!({"skill": "rust-expert", "name": "Rust Expert"}),
        ),
        make(
            "sh",
            MessageKind::Shell,
            None,
            serde_json::json!({
                "shellID": "shell-1",
                "command": "echo hi",
                "status": "exited",
                "exit": 0,
                "output": {
                    "output": "hi\n",
                    "cursor": 3,
                    "size": 3,
                    "truncated": false,
                },
            }),
        ),
        make(
            "ag",
            MessageKind::AgentSwitched,
            None,
            serde_json::json!({"agent": "build", "previous": "plan"}),
        ),
        make(
            "mod",
            MessageKind::ModelSwitched,
            None,
            serde_json::json!({
                "model": {"id": "model-x", "providerID": "provider-a"},
                "previous": {"id": "old-model", "providerID": "provider-b"},
            }),
        ),
        make(
            "loc",
            MessageKind::LocationSwitched,
            None,
            serde_json::json!({
                "projectID": "p1",
                "location": {"directory": "/tmp/project"},
                "subpath": "src",
                "previous": {"location": {"directory": "/tmp/old"}},
            }),
        ),
        make(
            "c1",
            MessageKind::Compaction,
            None,
            serde_json::json!({
                "status": "completed",
                "reason": "auto",
                "summary": "Compaction summary body",
            }),
        ),
        make(
            "c2",
            MessageKind::Compaction,
            None,
            serde_json::json!({
                "status": "failed",
                "reason": "manual",
                "error": {"type": "APIError", "message": "compact failed"},
            }),
        ),
        make(
            "c3",
            MessageKind::Compaction,
            None,
            serde_json::json!({"status": "running", "reason": "auto", "summary": ""}),
        ),
        make(
            "i1",
            MessageKind::Idle,
            None,
            serde_json::json!({"outcome": "succeeded"}),
        ),
        make(
            "i2",
            MessageKind::Idle,
            None,
            serde_json::json!({
                "outcome": "failed",
                "error": {"type": "APIError", "message": "idle failed"},
            }),
        ),
        make("o1", MessageKind::Other, Some("other body"), Value::Null),
        assistant_message(
            "a9",
            vec![part(ContentKind::Other, Some("unknown content body"))],
        ),
    ];
    let unknown_content = part(ContentKind::Other, None);
    messages.push(assistant_message("a10", vec![unknown_content]));

    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Kinds"));
        s.messages = messages;
        s.focused_target = None;
        s.inspect_target = None;
        s.open_blocks.clear();
        s.pending.clear();
    });
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }

    let targets = conversation_targets(&rt.state.messages, &rt.state.open_blocks);
    assert_eq!(
        targets,
        [
            "user-u0",
            "assistant-a0:0",
            "synthetic-syn",
            "system-sys",
            "skill-sk",
            "shell-sh",
            "agent-switched-ag",
            "model-switched-mod",
            "location-switched-loc",
            "compaction-c1",
            "compaction-c2",
            "compaction-c3",
            "idle-i2",
            "other-o1",
            "assistant-a9:0",
            "assistant-a10:0",
        ]
    );

    let elements = rt.elements();
    let has_text = |expected: &str| {
        elements
            .iter()
            .any(|element| element.text.as_deref() == Some(expected))
    };
    let element_by_key = |key: &str| {
        elements
            .iter()
            .find(|element| element.key.as_deref() == Some(key) && !element.exiting)
            .unwrap_or_else(|| panic!("missing element {key}"))
    };
    for target in &targets {
        element_by_key(target);
    }
    for body in ["other body", "unknown content body"] {
        assert!(has_text(body), "rendered message body missing: {body}");
    }
    assert!(
        elements.iter().any(|element| element
            .text
            .as_deref()
            .is_some_and(|text| text.contains("{}"))),
        "unknown assistant content renders a fallback body"
    );
    for label in [
        "Synthetic · Injected context",
        "System · System note",
        "Skill · Rust Expert",
        "shell · echo hi",
        "Agent switched to build · from plan",
        "Model switched to provider-a/model-x · from provider-b/old-model",
        "Location switched to /tmp/project/src · from /tmp/old",
        "Compaction · completed · auto",
        "Compaction · failed · manual",
        "Compaction · running · auto",
        "Turn failed · idle failed",
    ] {
        assert!(has_text(label), "rendered label missing: {label}");
    }
    assert!(rt.find("md-synthetic-syn").is_none());
    assert!(rt.find("md-system-sys").is_none());
    assert!(rt.find("md-skill-sk").is_none());
    assert!(rt.find("md-shell-sh").is_none());
    assert!(rt.find("md-compaction-c1").is_none());

    rt.click("drawer-synthetic-syn");
    rt.frame(0.0);
    assert!(rt.state.open_blocks.contains("synthetic-syn"));
    assert!(
        rt.elements().iter().any(|element| {
            element.key.as_deref() == Some("md-synthetic-syn")
                && element.text.as_deref().is_some_and(|text| text == "synthetic body")
        }),
        "expanded synthetic drawer renders its body"
    );
    rt.click("drawer-synthetic-syn");
    rt.frame(0.0);
    assert!(!rt.state.open_blocks.contains("synthetic-syn"));

    rt.click("drawer-system-sys");
    rt.frame(0.0);
    assert!(rt.state.open_blocks.contains("system-sys"));
    assert!(
        rt.elements().iter().any(|element| {
            element.key.as_deref() == Some("md-system-sys")
                && element.text.as_deref().is_some_and(|text| text == "system body")
        }),
        "expanded system drawer renders its body"
    );
    rt.click("drawer-system-sys");
    rt.frame(0.0);
    assert!(!rt.state.open_blocks.contains("system-sys"));

    // Collapsible message kinds expand and collapse through the keyboard and header press.
    rt.update(|s, _| {
        s.focused_target = Some("shell-sh".to_owned());
    });
    alt_key(&mut rt, Key::Right);
    rt.frame(0.0);
    assert!(rt.state.open_blocks.contains("shell-sh"));
    assert!(rt.find("md-shell-sh").is_some());
    assert!(
        rt.elements().iter().any(|element| {
            element.key.as_deref() == Some("md-shell-sh")
                && element
                    .text
                    .as_deref()
                    .is_some_and(|text| text.contains("echo hi") && text.contains("hi\n"))
        }),
        "shell body renders command and output"
    );
    alt_key(&mut rt, Key::Left);
    rt.frame(0.0);
    assert!(!rt.state.open_blocks.contains("shell-sh"));
    assert!(rt.find("md-shell-sh").is_none());

    rt.click("drawer-skill-sk");
    rt.frame(0.0);
    assert!(rt.state.open_blocks.contains("skill-sk"));
    assert!(rt.find("md-skill-sk").is_some());
    rt.click("drawer-skill-sk");
    rt.frame(0.0);
    assert!(!rt.state.open_blocks.contains("skill-sk"));

    rt.click("drawer-compaction-c2");
    rt.frame(0.0);
    assert!(
        rt.elements().iter().any(|element| {
            element.key.as_deref() == Some("md-compaction-c2")
                && element
                    .text
                    .as_deref()
                    .is_some_and(|text| text.contains("compact failed"))
        }),
        "failed compaction renders its error"
    );

    // Focus navigation works on every kind, and event rows support inspect/copy.
    let agent_index = targets
        .iter()
        .position(|target| target == "agent-switched-ag")
        .expect("agent switch target");
    alt(&mut rt, 'f');
    for _ in 0..agent_index {
        alt_key(&mut rt, Key::Down);
    }
    assert_eq!(
        rt.state.focused_target.as_deref(),
        Some("agent-switched-ag")
    );
    ctrl(&mut rt, Key::Command('i'));
    rt.frame(0.0);
    assert_eq!(
        rt.state.inspect_target.as_deref(),
        Some("agent-switched-ag")
    );
    assert_eq!(
        rt.state.inspect_edit.text,
        "Agent switched to build · from plan"
    );
    assert!(rt.find("inspect-field").is_some());
    key(&mut rt, Key::Escape, Mods::default());
    assert!(rt.state.inspect_target.is_none());

    assert_eq!(
        focus_target_body(&rt.state.messages, "compaction-c1").as_deref(),
        Some("Compaction summary body")
    );
    assert!(
        focus_target_body(&rt.state.messages, "compaction-c2")
            .as_deref()
            .is_some_and(|body| body.contains("compact failed"))
    );
    assert_eq!(
        focus_target_body(&rt.state.messages, "idle-i2").as_deref(),
        Some("Turn failed · idle failed")
    );
}

#[test]
fn headless_sidebar_bottom_settings_context_usage_and_media_grid() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1100.0, 900.0));

    // The Settings button stays pinned to the bottom of the sidebar even with sessions listed.
    deliver(
        &mut rt,
        Request::Projects,
        Ok(Payload::Projects {
            projects: vec![project("p1", "Alpha"), project("p2", "Beta")],
            latest_finished: HashMap::new(),
            session_meta: HashMap::new(),
        }),
    );
    let (sidebar, _) = rt.presented("sidebar").expect("sidebar");
    let (settings_nav, _) = rt.presented("settings-nav").expect("settings button");
    assert!(
        settings_nav[1] + settings_nav[3] >= sidebar[1] + sidebar[3] - 12.0,
        "settings nav should sit at the sidebar bottom: {settings_nav:?} in {sidebar:?}"
    );

    seed_conversation(&mut rt);
    deliver(
        &mut rt,
        Request::ContextUsage("s1".to_owned()),
        Ok(Payload::ContextUsage {
            session_id: "s1".to_owned(),
            usage: SessionContextUsage {
                session_id: "s1".to_owned(),
                estimated_total: 293_001,
                window: SessionContextWindow {
                    measured: 293_096,
                    limit: 1_000_000,
                },
            },
        }),
    );
    let usage_element = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some("context-usage-value"))
        .expect("context usage percentage is rendered");
    assert_eq!(usage_element.text.as_deref(), Some("29%"));
    assert_eq!(
        usage_element.text_color,
        Some(rt.state.look().theme.accent),
        "context usage uses the accent color"
    );
    let (header, _) = rt
        .presented("conversation-header")
        .expect("conversation header");
    let (usage, _) = rt.presented("context-usage").expect("context usage");
    let (media_button, _) = rt
        .presented("session-media-button")
        .expect("session media button");
    assert!(
        usage[0] > header[0] + header[2] * 0.5,
        "context usage belongs on the right side of the header"
    );
    assert!(
        media_button[0] >= usage[0] + usage[2] - 1.0,
        "media button sits to the right of context usage"
    );

    // Session media includes both user attachments and images returned by tool calls.
    rt.update(|s, _| {
        s.image_cache = Some(ImageCache::new(Arc::new(|| {})));
        s.pending.clear();
    });
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
    let mut user = user_message("u1", "look at this");
    user.extra.insert(
        "files".to_owned(),
        serde_json::json!([{
            "data": png,
            "mime": "image/png",
            "source": {"type": "inline"},
            "name": "photo.png",
        }]),
    );
    let mut tool = part(ContentKind::Tool, Some("tool output"));
    tool.extra
        .insert("name".to_owned(), Value::String("read".to_owned()));
    tool.extra.insert(
        "state".to_owned(),
        serde_json::json!({
            "input": {"path": "/tmp/chart.png"},
            "content": [{
                "mime": "image/png",
                "uri": format!("data:image/png;base64,{png}"),
                "name": "chart.png",
            }],
        }),
    );
    deliver(
        &mut rt,
        Request::Messages("s1".to_owned()),
        Ok(Payload::Messages {
            session_id: "s1".to_owned(),
            messages: vec![user, assistant_message("a1", vec![tool])],
            next_cursor: None,
        }),
    );
    assert_eq!(rt.state.read_images.len(), 2);
    assert_eq!(
        session_media_keys(&rt.state.messages),
        ["user:u1:file:0", "a1:0:0"]
    );

    // The pictures icon opens a grid of every image in the session in the sidebar by default.
    rt.click("session-media-button");
    rt.frame(0.0);
    assert!(rt.state.media_grid_open);
    assert_eq!(rt.state.features.side_panel, features::SidePanel::Media);
    assert!(rt.find("panel-sidebar-media").is_some());
    assert!(rt.find("media-grid-overlay").is_none());
    assert!(rt.find("media-grid-item-0").is_some());
    assert!(rt.find("media-grid-item-1").is_some());
    assert!(rt.find("media-grid-item-2").is_none());

    // Choosing a tile opens the image overlay across the full session media list.
    rt.click("media-grid-item-0");
    rt.frame(0.0);
    assert!(!rt.state.media_grid_open);
    let overlay = rt.state.image_overlay.as_ref().expect("image overlay");
    assert_eq!(overlay.keys, ["user:u1:file:0", "a1:0:0"]);
    assert_eq!(overlay.index, 0);
    assert!(rt.find("image-overlay").is_some());
    key(&mut rt, Key::Escape, Mods::default());
    assert!(rt.state.image_overlay.is_none());

    // The grid can be reopened and dismissed with its close button.
    rt.click("session-media-button");
    rt.frame(0.0);
    assert!(rt.state.media_grid_open);
    rt.click("media-grid-close");
    rt.frame(0.0);
    assert!(!rt.state.media_grid_open);
    assert!(rt.find("panel-sidebar-media").is_none());

    // Opening a session queues its context usage request alongside session and messages.
    rt.update(|s, _| {
        s.pending.clear();
        open_session(s, "s2".to_owned());
    });
    assert!(
        rt.state.pending.values().any(|request| {
            matches!(request, Request::ContextUsage(session) if session == "s2")
        })
    );
}

#[test]
fn headless_image_overlay_keeps_full_image_layer_and_placeholder_while_pending() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1000.0, 900.0));
    rt.update(|s, _| {
        s.image_cache = Some(ImageCache::new(Arc::new(|| {})));
        s.open_session = Some("s1".to_owned());
        s.session = None;
        s.messages.clear();
        s.pending.clear();
    });
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
    let mut user = user_message("u1", "look at this");
    user.extra.insert(
        "files".to_owned(),
        serde_json::json!([{
            "data": png,
            "mime": "image/png",
            "source": {"type": "inline"},
            "name": "photo.png",
        }]),
    );
    deliver(
        &mut rt,
        Request::Messages("s1".to_owned()),
        Ok(Payload::Messages {
            session_id: "s1".to_owned(),
            messages: vec![user],
            next_cursor: None,
        }),
    );
    let key = "user:u1:file:0";
    {
        let asset = rt.state.read_images.get(key).expect("user image");
        assert!(asset.full.is_none(), "full image loads lazily on overlay open");
        let cache = rt.state.image_cache.as_ref().expect("image cache");
        let pending = cache.load_resized(
            asset.bytes.clone(),
            [IMAGE_FULL_BOX[0], IMAGE_FULL_BOX[1]],
            IMAGE_SCALE,
            SurfaceFit::Fit,
        );
        // The overlay must keep the full image handle even before it finishes decoding; the
        // thumbnail is only a placeholder layer beneath it.
        let (placeholder, picture) = image_overlay_layers(&asset.thumb, Some((&pending, false)));
        assert!(placeholder.is_some());
        assert!(std::ptr::eq(picture, &pending));
        let (placeholder, picture) = image_overlay_layers(&asset.thumb, Some((&pending, true)));
        assert!(placeholder.is_none());
        assert!(std::ptr::eq(picture, &pending));
        let (placeholder, picture) = image_overlay_layers(&asset.thumb, None);
        assert!(placeholder.is_none());
        assert!(std::ptr::eq(picture, &asset.thumb));
    }

    rt.update(|s, _| open_image_overlay(s, vec![key.to_owned()], 0));
    rt.frame(0.0);
    assert!(rt.find("image-overlay").is_some());
    let asset = rt.state.read_images.get(key).expect("user image");
    let full = asset.full.as_ref().expect("overlay open requests full image");
    let ready_before = full.is_ready();
    let (placeholder, picture) =
        image_overlay_layers(&asset.thumb, Some((full, ready_before)));
    assert!(std::ptr::eq(picture, full));
    assert_eq!(placeholder.is_some(), !ready_before);
    full.wait().expect("full image decodes");
    asset.thumb.wait().expect("thumbnail decodes");
    let (placeholder, picture) = image_overlay_layers(&asset.thumb, Some((full, full.is_ready())));
    assert!(placeholder.is_none());
    assert!(std::ptr::eq(picture, full));
    assert_eq!(rt.state.image_overlay.as_ref().expect("overlay").index, 0);
}

#[test]
fn headless_client_slash_commands_dialogs_and_actions() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1100.0, 900.0));
    seed_conversation(&mut rt);
    deliver(
        &mut rt,
        Request::Projects,
        Ok(Payload::Projects {
            projects: vec![project("p1", "Alpha")],
            latest_finished: HashMap::new(),
            session_meta: HashMap::new(),
        }),
    );
    alt(&mut rt, 'e');

    // Built-in client commands are offered even before the server catalog arrives.
    paste_text(&mut rt, "/");
    let displays: Vec<String> = autocomplete_candidates(&rt.state)
        .into_iter()
        .map(|candidate| candidate.display)
        .collect();
    for expected in [
        "/fork",
        "/new",
        "/undo",
        "/redo",
        "/timeline",
        "/stats",
        "/rename",
        "/compact",
        "/export",
        "/find",
        "/mcps",
    ] {
        assert!(
            displays.contains(&expected.to_owned())
                || expected == "/undo"
                || expected == "/timeline"
                || expected == "/stats",
            "builtin {expected} should be offered (got {displays:?})"
        );
    }
    deliver(
        &mut rt,
        Request::AutocompleteCatalog {
            directory: Some("/tmp/p1".to_owned()),
        },
        Ok(autocomplete_catalog(
            Some("/tmp/p1".to_owned()),
            vec![CommandInfo {
                name: "review".to_owned(),
                description: Some("review changes".to_owned()),
            }],
            Vec::new(),
            Vec::new(),
            Vec::new(),
        )),
    );
    let displays: Vec<String> = autocomplete_candidates(&rt.state)
        .into_iter()
        .map(|candidate| candidate.display)
        .collect();
    assert!(displays.contains(&"/fork".to_owned()));
    assert!(displays.contains(&"/review".to_owned()));

    let send = |rt: &mut Runtime<State>, text: &str| {
        rt.update(|s, _| {
            s.composer = TextEdit::new(text.to_owned());
            s.composer.set_caret(text.len());
            s.autocomplete.close_popup();
            s.autocomplete.dismissed = None;
            s.pending.clear();
        });
        ctrl(rt, Key::Enter);
    };

    // /new uses the open session's directory, a project name, or an explicit directory.
    send(&mut rt, "/new");
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::CreateSession { directory: Some(dir) } if dir == "/tmp/p1"
        )
    }));
    send(&mut rt, "/new Alpha");
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::CreateSession { directory: Some(dir) } if dir == "/tmp/p1"
        )
    }));
    send(&mut rt, "/new /tmp/other");
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::CreateSession { directory: Some(dir) } if dir == "/tmp/other"
        )
    }));

    // /fork without arguments opens the fork picker; Full session forks the whole history.
    send(&mut rt, "/fork");
    assert!(rt.state.fork_dialog_open);
    assert!(rt.find("session-fork-overlay").is_some());
    rt.click("session-fork-full");
    assert!(!rt.state.fork_dialog_open);
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::ForkSession { session, before: None } if session == "s1"
        )
    }));

    // /fork <messageID> forks before that message; the shortcut uses the focused message.
    rt.update(|s, _| s.pending.clear());
    send(&mut rt, "/fork msg_42");
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::ForkSession { session, before: Some(id) } if session == "s1" && id == "msg_42"
        )
    }));
    rt.update(|s, _| s.pending.clear());
    alt(&mut rt, 'c');
    assert_eq!(rt.state.focused_target.as_deref(), Some("a2:0"));
    alt_shift(&mut rt, 'f');
    assert!(
        rt.state.pending.values().any(|request| {
            matches!(
                request,
                Request::ForkSession { session, before: Some(id) } if session == "s1" && id == "a2"
            )
        }),
        "alt+shift+f forks before the focused message: {:?}",
        rt.state.pending
    );

    // /compact and /export enqueue the corresponding requests and report status.
    rt.update(|s, _| s.pending.clear());
    send(&mut rt, "/compact");
    assert!(rt.state.pending.values().any(|request| {
        matches!(request, Request::CompactSession { session } if session == "s1")
    }));
    deliver(
        &mut rt,
        Request::CompactSession {
            session: "s1".to_owned(),
        },
        Ok(Payload::SessionCompacted {
            session_id: "s1".to_owned(),
        }),
    );
    assert_eq!(rt.state.notice.as_deref(), Some("Compaction queued"));
    rt.update(|s, _| s.pending.clear());
    send(&mut rt, "/export");
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::ExportSession { session, path: None } if session == "s1"
        )
    }));
    deliver(
        &mut rt,
        Request::ExportSession {
            session: "s1".to_owned(),
            path: None,
        },
        Ok(Payload::SessionExported {
            session_id: "s1".to_owned(),
            path: "/tmp/exports/session.json".to_owned(),
        }),
    );
    assert!(
        rt.state
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("/tmp/exports/session.json"))
    );

    // /rename with text renames directly; without text it opens the rename dialog.
    rt.update(|s, _| s.pending.clear());
    send(&mut rt, "/rename Renamed chat");
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::RenameSession { session, title } if session == "s1" && title == "Renamed chat"
        )
    }));
    let mut renamed = session("s1", "Renamed chat");
    renamed
        .extra
        .insert("revert".to_owned(), serde_json::json!({"messageID": "u1"}));
    renamed.time.idle = Some(1.0);
    // (No revert in this scenario.)
    renamed.extra.remove("revert");
    deliver(
        &mut rt,
        Request::RenameSession {
            session: "s1".to_owned(),
            title: "Renamed chat".to_owned(),
        },
        Ok(Payload::SessionRenamed(Box::new(renamed))),
    );
    assert_eq!(
        rt.state
            .session
            .as_ref()
            .and_then(|session| session.title.as_deref()),
        Some("Renamed chat")
    );
    rt.update(|s, _| s.pending.clear());
    alt(&mut rt, 'r');
    assert!(rt.state.rename_open);
    assert!(rt.find("session-rename-overlay").is_some());
    rt.update(|s, _| {
        s.rename_edit = TextEdit::new("Typed title".to_owned());
    });
    rt.click("session-rename-confirm");
    assert!(!rt.state.rename_open);
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::RenameSession { session, title } if session == "s1" && title == "Typed title"
        )
    }));

    // Usage statistics overlay and MCP overlay.
    rt.update(|s, _| s.pending.clear());
    send(&mut rt, "/stats all");
    assert!(rt.state.show_stats);
    assert!(
        rt.state
            .pending
            .values()
            .any(|request| { matches!(request, Request::SessionStats { project: None }) })
    );
    deliver(
        &mut rt,
        Request::SessionStats { project: None },
        Ok(Payload::SessionStats {
            stats: SessionStats {
                range: opencode_sdk::SessionStatsRange {
                    from: 1_700_000_000_000.0,
                    to: 1_700_086_400_000.0,
                },
                sessions: 12,
                subagents: 3,
                prompts: 45,
                steps: 120,
                tokens: TokenUsage {
                    input: 12_500.0,
                    output: 3_200.0,
                    reasoning: 400.0,
                    cache: TokenCache {
                        read: 1_500.0,
                        write: 250.0,
                    },
                },
                cost: 1.25,
                active_days: 7,
                streak: 2,
                activity: Vec::new(),
                models: vec![opencode_sdk::SessionStatsModel {
                    model: ModelRef {
                        id: "m1".to_owned(),
                        provider_id: "p1".to_owned(),
                        variant: None,
                    },
                    steps: 10,
                    tokens: TokenUsage {
                        input: 100.0,
                        output: 20.0,
                        reasoning: 0.0,
                        cache: TokenCache {
                            read: 0.0,
                            write: 0.0,
                        },
                    },
                    cost: 0.5,
                }],
            },
        }),
    );
    assert!(rt.find("session-stats-overlay").is_some());
    rt.click("session-stats-dialog");
    assert!(rt.state.show_stats, "clicking inside the usage dialog keeps it open");
    let texts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|element| element.text)
        .collect();
    assert!(texts.iter().any(|text| text == "12"));
    assert!(texts.iter().any(|text| text == "$1.25"));
    rt.click("session-stats-close");
    assert!(!rt.state.show_stats);

    rt.update(|s, _| s.pending.clear());
    send(&mut rt, "/mcps");
    assert!(rt.state.show_mcps);
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::McpServers { directory: Some(dir) } if dir == "/tmp/p1"
        )
    }));
    deliver(
        &mut rt,
        Request::McpServers {
            directory: Some("/tmp/p1".to_owned()),
        },
        Ok(Payload::McpServers {
            servers: vec![
                McpServer {
                    name: "browse".to_owned(),
                    status: opencode_sdk::McpStatus {
                        status: "connected".to_owned(),
                        error: None,
                    },
                    title: None,
                    integration_id: None,
                },
                McpServer {
                    name: "baku".to_owned(),
                    status: opencode_sdk::McpStatus {
                        status: "failed".to_owned(),
                        error: Some("not found".to_owned()),
                    },
                    title: Some("Baku".to_owned()),
                    integration_id: None,
                },
            ],
        }),
    );
    assert!(rt.find("session-mcps-overlay").is_some());
    let texts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|element| element.text)
        .collect();
    assert!(texts.iter().any(|text| text == "browse"));
    assert!(texts.iter().any(|text| text == "failed: not found"));
}

#[test]
fn headless_plan_usage_limits_action_fetches_and_renders_meters() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1100.0, 900.0));
    rt.update(|s, _| {
        open_session(s, "s1".to_owned());
        s.session = Some(session("s1", "Usage chat"));
        s.pending.clear();
    });
    rt.frame(0.0);

    assert!(
        command_palette_matches(ShortcutAction::UsageLimits.label())
            .contains(&ShortcutAction::UsageLimits)
    );
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::UsageLimits, tx));
    });
    assert!(rt.state.show_usage_limits);
    assert!(rt.state.usage_limits_loading);
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::UsageLimits { directory: Some(dir) } if dir == "/tmp/p1"
        )
    }));

    let rolling_reset = 1_790_000_000_000.0;
    let weekly_reset = 1_790_604_800_000.0;
    let monthly_reset = 1_792_592_000_000.0;
    deliver(
        &mut rt,
        Request::UsageLimits {
            directory: Some("/tmp/p1".to_owned()),
        },
        Ok(Payload::UsageLimits {
            limits: Some(opencode_sdk::UsageLimitsInfo {
                workspace: opencode_sdk::UsageLimitsWorkspace {
                    id: "wrk_test".to_owned(),
                    name: Some("work".to_owned()),
                    usage_url: "https://opencode.ai/console/wrk_test/activity/overview"
                        .to_owned(),
                },
                go: Some(opencode_sdk::UsageLimitsGo {
                    rolling: opencode_sdk::UsageLimitsMeter {
                        percent: 15.0,
                        limited: false,
                        resets_at: rolling_reset,
                    },
                    weekly: opencode_sdk::UsageLimitsMeter {
                        percent: 100.0,
                        limited: true,
                        resets_at: weekly_reset,
                    },
                    monthly: opencode_sdk::UsageLimitsMeter {
                        percent: 42.5,
                        limited: false,
                        resets_at: monthly_reset,
                    },
                }),
                budgets: vec![opencode_sdk::UsageLimitsBudget {
                    id: "budget-1".to_owned(),
                    limit: 20.0,
                    spent: 5.5,
                    scope: "combined".to_owned(),
                    per: "set".to_owned(),
                    coverage: "all".to_owned(),
                    models: Vec::new(),
                    vendors: Vec::new(),
                    input_price_at_least: None,
                    picked: false,
                    shared: false,
                    resets_at: monthly_reset,
                }],
            }),
        }),
    );
    assert!(rt.find("usage-limits-overlay").is_some());
    rt.click("usage-limits-dialog");
    assert!(
        rt.state.show_usage_limits,
        "clicking inside the plan usage dialog keeps it open"
    );
    let texts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|element| element.text)
        .collect();
    assert!(texts.iter().any(|text| text == "Workspace · work · wrk_test"));
    assert!(texts.iter().any(|text| {
        text == &format!(
            "15% of limit used · resets {}",
            format_utc(rolling_reset)
        )
    }));
    assert!(texts.iter().any(|text| {
        text == &format!(
            "100% of limit used · limit reached · resets {}",
            format_utc(weekly_reset)
        )
    }));
    assert!(texts.iter().any(|text| {
        text == &format!(
            "42.5% of limit used · resets {}",
            format_utc(monthly_reset)
        )
    }));
    assert!(texts.iter().any(|text| {
        text == &format!(
            "$5.50 spent of $20.00 · resets {}",
            format_utc(monthly_reset)
        )
    }));
    rt.click("usage-limits-close");
    assert!(!rt.state.show_usage_limits);

    rt.update(|s, _| s.pending.clear());
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::UsageLimits, tx));
    });
    deliver(
        &mut rt,
        Request::UsageLimits {
            directory: Some("/tmp/p1".to_owned()),
        },
        Ok(Payload::UsageLimits { limits: None }),
    );
    let texts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|element| element.text)
        .collect();
    assert!(
        texts.iter().any(|text| {
            text == "Not signed in to an OpenCode Console workspace"
        })
    );
}

#[test]
fn headless_undo_redo_banner_and_commit_on_prompt() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1000.0, 800.0));
    let messages = vec![
        user_message("u0", "first question"),
        assistant_message("a0", vec![part(ContentKind::Text, Some("first answer"))]),
        user_message("u1", "second question"),
        assistant_message("a1", vec![part(ContentKind::Text, Some("second answer"))]),
    ];
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Undo chat"));
        s.messages = messages;
        s.pending.clear();
    });
    for _ in 0..3 {
        rt.frame(0.0);
    }
    alt(&mut rt, 'e');
    rt.update(|s, _| {
        s.composer = TextEdit::new("/undo".to_owned());
        s.composer.set_caret(5);
        s.pending.clear();
    });
    ctrl(&mut rt, Key::Enter);
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::StageRevert { session, message } if session == "s1" && message == "u1"
        )
    }));
    deliver(
        &mut rt,
        Request::StageRevert {
            session: "s1".to_owned(),
            message: "u1".to_owned(),
        },
        Ok(Payload::RevertStaged {
            session_id: "s1".to_owned(),
            revert: RevertInfo {
                message_id: "u1".to_owned(),
                part_id: None,
                snapshot: None,
                files: Vec::new(),
            },
        }),
    );
    let ids: Vec<&str> = rt
        .state
        .messages
        .iter()
        .map(|message| message.id.as_str())
        .collect();
    assert_eq!(ids, ["u0", "a0"]);
    assert!(rt.find("session-revert-banner").is_some());

    // Dismissing the undo banner hides it without clearing the staged revert.
    rt.click("session-revert-dismiss");
    rt.frame(0.0);
    assert!(rt.find("session-revert-banner").is_none());
    assert!(session_revert_message_id(&rt.state).is_some());

    // Sending a new prompt commits the staged revert first.
    rt.update(|s, _| s.pending.clear());
    rt.update(|s, _| {
        s.composer = TextEdit::new("follow up".to_owned());
        s.composer.set_caret(9);
    });
    ctrl(&mut rt, Key::Enter);
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::RevertThenPrompt { session, input }
                if session == "s1" && input.text == "follow up"
        )
    }));

    // /redo clears the staged revert and restores the messages on reload.
    rt.update(|s, _| {
        s.notice = None;
        s.composer = TextEdit::new("/redo".to_owned());
        s.composer.set_caret(5);
        s.pending.clear();
    });
    ctrl(&mut rt, Key::Enter);
    assert!(
        rt.state.pending.values().any(|request| {
            matches!(request, Request::ClearRevert { session } if session == "s1")
        })
    );
    deliver(
        &mut rt,
        Request::ClearRevert {
            session: "s1".to_owned(),
        },
        Ok(Payload::RevertCleared {
            session_id: "s1".to_owned(),
        }),
    );
    assert!(session_revert_message_id(&rt.state).is_none());
    assert!(rt.find("session-revert-banner").is_none());
    let full = vec![
        user_message("u0", "first question"),
        assistant_message("a0", vec![part(ContentKind::Text, Some("first answer"))]),
        user_message("u1", "second question"),
        assistant_message("a1", vec![part(ContentKind::Text, Some("second answer"))]),
    ];
    deliver(
        &mut rt,
        Request::Messages("s1".to_owned()),
        Ok(Payload::Messages {
            session_id: "s1".to_owned(),
            messages: full,
            next_cursor: None,
        }),
    );
    assert_eq!(rt.state.messages.len(), 4);

    // Shortcut alt+z stages an undo again; alt+shift+z clears it.
    rt.update(|s, _| s.pending.clear());
    alt(&mut rt, 'z');
    assert!(rt.state.pending.values().any(|request| {
        matches!(request, Request::StageRevert { message, .. } if message == "u1")
    }));
}

#[test]
fn headless_find_timeline_menu_and_sidebar_new_session() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1100.0, 900.0));
    seed_conversation(&mut rt);
    for _ in 0..3 {
        rt.frame(0.0);
    }
    alt(&mut rt, 'e');

    // Ctrl+F opens find in the sidebar, filters conversation rows, and jumps to the chosen match.
    ctrl(&mut rt, Key::Command('f'));
    assert!(rt.state.find_open);
    assert_eq!(rt.state.features.side_panel, features::SidePanel::Find);
    assert!(rt.find("panel-sidebar-find").is_some());
    assert!(rt.find("session-find-overlay").is_none());
    paste_text(&mut rt, "second line");
    let results = find_results(&rt.state.messages, &rt.state.find_edit.text);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].target, "assistant-a1:0");
    assert!(rt.find("session-find-result-0").is_some());
    rt.click("session-find-result-0");
    assert!(rt.state.find_open);
    assert!(rt.find("panel-sidebar-find").is_some());
    assert_eq!(rt.state.focused_target.as_deref(), Some("assistant-a1:0"));

    // Alt+G opens the user-message timeline in the sidebar and jumps to the selected message.
    alt(&mut rt, 'g');
    assert!(!rt.state.find_open, "sidebar slot switches to timeline");
    assert!(rt.state.timeline_open);
    assert_eq!(rt.state.features.side_panel, features::SidePanel::Timeline);
    assert!(rt.find("panel-sidebar-timeline").is_some());
    assert!(rt.find("session-timeline-overlay").is_none());
    assert!(rt.find("session-timeline-item-0").is_some());
    rt.click("session-timeline-item-0");
    assert!(rt.state.timeline_open);
    assert!(rt.find("panel-sidebar-timeline").is_some());
    assert_eq!(rt.state.focused_target.as_deref(), Some("user-u1"));

    // Header buttons expose find, timeline, and the session action menu.
    rt.click("session-find-button");
    assert!(rt.state.find_open);
    assert!(!rt.state.timeline_open, "sidebar slot switches to find");
    key(&mut rt, Key::Escape, Mods::default());
    assert!(!rt.state.find_open);
    rt.click("session-timeline-button");
    assert!(rt.state.timeline_open);
    key(&mut rt, Key::Escape, Mods::default());
    assert!(!rt.state.timeline_open);
    rt.click("session-menu-button");
    assert!(rt.state.session_menu_open);
    assert!(rt.find("session-menu-overlay").is_some());
    assert!(rt.find("session-menu-rename").is_some());
    rt.click("session-menu-compact");
    assert!(!rt.state.session_menu_open);
    assert!(rt.state.pending.values().any(|request| {
        matches!(request, Request::CompactSession { session } if session == "s1")
    }));

    // Alt+A opens the menu as well.
    rt.update(|s, _| s.pending.clear());
    alt(&mut rt, 'a');
    assert!(rt.state.session_menu_open);
    key(&mut rt, Key::Escape, Mods::default());
    assert!(!rt.state.session_menu_open);

    // Sidebar project "+" creates a session for that project, while the row still toggles.
    deliver(
        &mut rt,
        Request::Projects,
        Ok(Payload::Projects {
            projects: vec![project("p1", "Alpha")],
            latest_finished: HashMap::new(),
            session_meta: HashMap::new(),
        }),
    );
    rt.update(|s, _| s.pending.clear());
    rt.click("project-new-p1");
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::CreateSession { directory: Some(dir) } if dir == "/tmp/p1"
        )
    }));
    assert!(!rt.state.expanded_projects.contains("p1"));
}

#[test]
fn headless_collapsed_project_underlines_unread_sessions() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((900.0, 1000.0));
    rt.update(|s, _| {
        s.projects.clear();
        s.expanded_projects.clear();
        s.session_meta.clear();
        s.unread_projects.clear();
    });
    let mut session_meta = HashMap::new();
    session_meta.insert(
        "s1".to_owned(),
        SessionMeta {
            is_subagent: false,
            project_id: "p1".to_owned(),
            title: Some("Unread chat".to_owned()),
            idle: Some(2.0),
            viewed: Some(1.0),
            archived: false,
        },
    );
    deliver(
        &mut rt,
        Request::Projects,
        Ok(Payload::Projects {
            projects: vec![project("p1", "Alpha")],
            latest_finished: HashMap::new(),
            session_meta,
        }),
    );
    assert!(!rt.state.expanded_projects.contains("p1"));
    let underlined = |rt: &mut Runtime<State>| {
        let frame = rt.frame_snapshot(0.0);
        frame.snapshot.commands.iter().any(|command| {
            matches!(
                command,
                rune::PaintCommand::Text(run)
                    if run.key.as_deref() == Some("project-name-p1") && run.underline.is_some()
            )
        })
    };
    assert!(
        underlined(&mut rt),
        "collapsed project with an unread session is underlined"
    );

    // Viewing the unread session clears the project marker without expanding it.
    deliver_event(
        &mut rt,
        server_event(
            "evt-viewed",
            "session.viewed",
            serde_json::json!({ "sessionID": "s1", "idle": 2.0 }),
        ),
    );
    assert!(!underlined(&mut rt), "viewed session clears project underline");

    // A later idle transition makes the project unread again while still collapsed.
    let mut idle = server_event(
        "evt-idle",
        "session.idle",
        serde_json::json!({ "sessionID": "s1" }),
    );
    idle.created = Some(3.0);
    deliver_event(&mut rt, idle);
    assert!(
        underlined(&mut rt),
        "idle transition marks the collapsed project unread"
    );
}

#[test]
fn headless_catch_up_lists_unread_finished_sessions_between_running_and_projects() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((900.0, 1100.0));
    let running = session("s-running", "Running chat");
    rt.update(|s, _| {
        s.projects.clear();
        s.expanded_projects.clear();
        s.session_meta.clear();
        s.unread_projects.clear();
        s.running = vec![running.clone()];
        s.pending.clear();
    });
    let mut session_meta = HashMap::new();
    for (id, title, idle, viewed) in [
        ("s-new", "New result", Some(300.0), None),
        ("s-old", "Older result", Some(200.0), Some(100.0)),
        ("s-read", "Already read", Some(400.0), Some(400.0)),
        ("s-running", "Running chat", Some(500.0), None),
    ] {
        session_meta.insert(
            id.to_owned(),
            SessionMeta {
                is_subagent: false,
                project_id: "p1".to_owned(),
                title: Some(title.to_owned()),
                idle,
                viewed,
                archived: false,
            },
        );
    }
    deliver(
        &mut rt,
        Request::Projects,
        Ok(Payload::Projects {
            projects: vec![project("p1", "Alpha")],
            latest_finished: HashMap::new(),
            session_meta,
        }),
    );

    let y = |rt: &Runtime<State>, key: &str| {
        rt.find(key)
            .unwrap_or_else(|| panic!("{key} visible"))
            .1
    };
    assert!(rt.find("catch-up-heading").is_some());
    assert!(rt.find("catch-up-session-s-new").is_some());
    assert!(rt.find("catch-up-session-s-old").is_some());
    assert!(rt.find("catch-up-session-s-read").is_none());
    assert!(
        rt.find("catch-up-session-s-running").is_none(),
        "currently running sessions stay in Running"
    );
    assert!(y(&rt, "running-heading") < y(&rt, "catch-up-heading"));
    assert!(y(&rt, "catch-up-heading") < y(&rt, "projects-heading"));
    assert!(
        y(&rt, "catch-up-session-s-new") < y(&rt, "catch-up-session-s-old"),
        "newest finished session first"
    );

    // Viewing clears the catch-up row.
    deliver_event(
        &mut rt,
        server_event(
            "evt-catchup-viewed",
            "session.viewed",
            serde_json::json!({ "sessionID": "s-new", "idle": 300.0 }),
        ),
    );
    assert!(rt.find("catch-up-session-s-new").is_none());
    assert!(rt.find("catch-up-session-s-old").is_some());

    // A finished idle transition adds another unread session.
    let mut idle = server_event(
        "evt-catchup-idle",
        "session.idle",
        serde_json::json!({ "sessionID": "s-fresh" }),
    );
    idle.created = Some(600.0);
    rt.update(|s, _| {
        s.session_meta.insert(
            "s-fresh".to_owned(),
            SessionMeta {
                is_subagent: false,
                project_id: "p1".to_owned(),
                title: Some("Fresh result".to_owned()),
                idle: None,
                viewed: None,
                archived: false,
            },
        );
    });
    deliver_event(&mut rt, idle);
    assert!(rt.find("catch-up-session-s-fresh").is_some());

    // Clicking opens the session; its title also updates from rename events.
    rt.click("catch-up-session-s-fresh");
    assert_eq!(rt.state.open_session.as_deref(), Some("s-fresh"));
    deliver_event(
        &mut rt,
        server_event(
            "evt-catchup-renamed",
            "session.renamed",
            serde_json::json!({ "sessionID": "s-fresh", "title": "Renamed result" }),
        ),
    );
    assert_eq!(
        rt.state
            .session_meta
            .get("s-fresh")
            .and_then(|meta| meta.title.as_deref()),
        Some("Renamed result")
    );
}

#[test]
fn headless_finished_subagent_sessions_are_not_catch_up_or_project_unread() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((900.0, 1100.0));
    rt.update(|s, _| {
        s.projects.clear();
        s.expanded_projects.clear();
        s.session_meta.clear();
        s.unread_projects.clear();
        s.project_sessions.clear();
        s.project_worktrees.clear();
        s.running.clear();
        s.pending.clear();
    });
    let mut session_meta = HashMap::new();
    session_meta.insert(
        "s-parent".to_owned(),
        SessionMeta {
            is_subagent: false,
            project_id: "p1".to_owned(),
            title: Some("Parent chat".to_owned()),
            idle: Some(300.0),
            viewed: None,
            archived: false,
        },
    );
    session_meta.insert(
        "s-sub".to_owned(),
        SessionMeta {
            is_subagent: true,
            project_id: "p1".to_owned(),
            title: Some("Subagent chat".to_owned()),
            idle: Some(400.0),
            viewed: None,
            archived: false,
        },
    );
    deliver(
        &mut rt,
        Request::Projects,
        Ok(Payload::Projects {
            projects: vec![project("p1", "Alpha")],
            latest_finished: HashMap::new(),
            session_meta,
        }),
    );
    let underlined = |rt: &mut Runtime<State>| {
        let frame = rt.frame_snapshot(0.0);
        frame.snapshot.commands.iter().any(|command| {
            matches!(
                command,
                rune::PaintCommand::Text(run)
                    if run.key.as_deref() == Some("project-name-p1") && run.underline.is_some()
            )
        })
    };
    assert!(rt.find("catch-up-session-s-parent").is_some());
    assert!(
        rt.find("catch-up-session-s-sub").is_none(),
        "finished subagent sessions stay out of catch up"
    );
    assert!(underlined(&mut rt));

    // Viewing the parent leaves only the finished subagent unread; it must not underline the project.
    deliver_event(
        &mut rt,
        server_event(
            "evt-sub-viewed",
            "session.viewed",
            serde_json::json!({ "sessionID": "s-parent", "idle": 300.0 }),
        ),
    );
    assert!(!underlined(&mut rt));

    // Loaded unread subagent sessions are ignored for the project marker too.
    rt.update(|s, _| {
        s.session_meta.clear();
        s.unread_projects.clear();
        s.expanded_projects.insert("p1".to_owned());
    });
    let mut subagent = session("s-sub", "Subagent chat");
    subagent.parent_id = Some("s-parent".to_owned());
    subagent.time.idle = Some(500.0);
    deliver(
        &mut rt,
        Request::ProjectSessions {
            project_id: "p1".to_owned(),
            directory: "/tmp/p1".to_owned(),
        },
        Ok(Payload::ProjectSessions {
            project_id: "p1".to_owned(),
            sessions: vec![ProjectSession {
                session: subagent,
                latest_user: None,
            }],
        }),
    );
    assert!(!underlined(&mut rt));
}

#[test]
fn headless_execution_finish_marks_unread_in_catch_up_and_collapsed_project() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((900.0, 1100.0));
    let running = session("s1", "Finished chat");
    rt.update(|s, _| {
        s.projects = vec![project("p1", "Alpha")];
        s.expanded_projects.clear();
        s.session_meta.clear();
        s.unread_projects.clear();
        s.running = vec![running.clone()];
        s.pending.clear();
        s.session_meta.insert(
            "s1".to_owned(),
            SessionMeta {
                is_subagent: false,
                project_id: "p1".to_owned(),
                title: Some("Finished chat".to_owned()),
                idle: Some(100.0),
                viewed: Some(100.0),
                archived: false,
            },
        );
    });
    let underlined = |rt: &mut Runtime<State>| {
        let frame = rt.frame_snapshot(0.0);
        frame.snapshot.commands.iter().any(|command| {
            matches!(
                command,
                rune::PaintCommand::Text(run)
                    if run.key.as_deref() == Some("project-name-p1") && run.underline.is_some()
            )
        })
    };

    // The server reports a finished turn through session.execution.succeeded, not session.idle.
    let mut finished = server_event(
        "evt-finish-1",
        "session.execution.succeeded",
        serde_json::json!({ "sessionID": "s1" }),
    );
    finished.created = Some(500.0);
    deliver_event(&mut rt, finished);
    assert!(rt.state.running.is_empty());
    assert_eq!(
        rt.state.session_meta.get("s1").and_then(|meta| meta.idle),
        Some(500.0)
    );
    assert!(rt.find("catch-up-session-s1").is_some());
    assert!(underlined(&mut rt));

    // Viewing the session clears it; a later finished turn makes it unread again.
    deliver_event(
        &mut rt,
        server_event(
            "evt-finish-viewed",
            "session.viewed",
            serde_json::json!({ "sessionID": "s1", "idle": 500.0 }),
        ),
    );
    assert!(rt.find("catch-up-session-s1").is_none());
    assert!(!underlined(&mut rt));

    let mut finished_again = server_event(
        "evt-finish-2",
        "session.execution.succeeded",
        serde_json::json!({ "sessionID": "s1" }),
    );
    finished_again.created = Some(800.0);
    deliver_event(&mut rt, finished_again);
    assert!(rt.find("catch-up-session-s1").is_some());
    assert!(underlined(&mut rt));

    // A server shutdown interrupt is not a completed turn.
    deliver_event(
        &mut rt,
        server_event(
            "evt-finish-viewed-2",
            "session.viewed",
            serde_json::json!({ "sessionID": "s1", "idle": 800.0 }),
        ),
    );
    let mut shutdown = server_event(
        "evt-finish-shutdown",
        "session.execution.interrupted",
        serde_json::json!({ "sessionID": "s1", "reason": "shutdown" }),
    );
    shutdown.created = Some(900.0);
    deliver_event(&mut rt, shutdown);
    assert_eq!(
        rt.state.session_meta.get("s1").and_then(|meta| meta.idle),
        Some(800.0)
    );
    assert!(rt.find("catch-up-session-s1").is_none());
}

#[test]
fn headless_running_session_context_menu_offers_actions() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1000.0, 900.0));
    let running = session("s-run", "Working chat");
    rt.update(|s, _| {
        s.running = vec![running.clone()];
        s.pending.clear();
    });
    rt.frame(0.0);

    right_click(&mut rt, "session-s-run");
    assert!(
        rt.state
            .popup_menu
            .as_ref()
            .is_some_and(|menu| menu.is_open()),
        "right-clicking a running session opens the context menu"
    );
    for item in [
        "rename-session",
        "move-to-worktree",
        "interrupt-session",
        "fork-session",
        "delete-session",
    ] {
        assert!(
            rt.find(&format!("context-menu-item-{item}")).is_some(),
            "{item} is offered for running sessions"
        );
    }
    rt.click("context-menu-item-interrupt-session");
    rt.frame(0.0);
    assert!(rt.state.pending.values().any(|request| {
        matches!(request, Request::InterruptSession { session, .. } if session == "s-run")
    }));
}

#[test]
fn headless_interrupt_session_shortcut_defaults_to_ctrl_escape() {
    let _lock = lock();
    let _config = TestConfig::new();
    let defaults = Shortcuts::default();
    assert_eq!(
        defaults.spec(ShortcutAction::InterruptSession),
        "ctrl+escape"
    );

    let mut rt = runtime((1000.0, 900.0));
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.pending.clear();
        s.notice = None;
    });
    ctrl(&mut rt, Key::Escape);
    assert!(
        rt.state
            .pending
            .values()
            .any(|request| matches!(request, Request::InterruptSession { session, .. } if session == "s1")),
        "ctrl+escape interrupts the open session"
    );
    assert_eq!(rt.state.notice.as_deref(), Some("Interrupting session…"));
}

#[test]
fn headless_interrupt_thinking_only_takes_prompt_back_into_composer() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1000.0, 900.0));
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Thinking chat"));
        s.pending.clear();
        s.composer = TextEdit::default();
        s.composer_mentions.clear();
        s.composer_files.clear();
        s.features.comments.clear();
        s.features.inbox.clear();
        s.features.inbox_loading = false;
        s.messages = vec![
            user_message("u0", "older"),
            assistant_message("a0", vec![part(ContentKind::Text, Some("done"))]),
            user_message("u1", "Reword this prompt"),
            assistant_message("a1", vec![part(ContentKind::Reasoning, Some("Thinking it over"))]),
        ];
    });
    rt.frame(0.0);
    ctrl(&mut rt, Key::Escape);
    let request = rt
        .state
        .pending
        .values()
        .find(|request| matches!(request, Request::InterruptSession { .. }))
        .cloned()
        .expect("interrupt request");
    assert!(matches!(
        &request,
        Request::InterruptSession { session, take_back } if session == "s1" && *take_back
    ));
    rt.update(|s, _| s.pending.clear());
    deliver(
        &mut rt,
        request,
        Ok(Payload::SessionInterrupted {
            session_id: "s1".to_owned(),
            interrupted: true,
            restored: Some(serde_json::json!({
                "id": "u1",
                "type": "user",
                "text": "Reword this prompt",
                "files": [{
                    "data": "aGVsbG8=",
                    "mime": "image/png",
                    "source": { "type": "inline" },
                    "name": "pic.png"
                }],
                "metadata": { "displayText": "Reword this prompt", "comments": [] }
            })),
        }),
    );
    assert_eq!(rt.state.composer.text, "Reword this prompt");
    assert_eq!(rt.state.composer_files.len(), 1);
    assert_eq!(rt.state.messages.len(), 2);
    assert!(rt.state.messages.iter().all(|message| message.id != "u1" && message.id != "a1"));
    assert_eq!(rt.state.notice.as_deref(), Some("Prompt restored"));
    assert!(rt
        .state
        .pending
        .values()
        .any(|request| matches!(request, Request::Messages(session) if session == "s1")));
}

#[test]
fn headless_interrupt_with_draft_or_queued_prompt_only_interrupts() {
    let _lock = lock();
    let _config = TestConfig::new();
    for (name, draft, queued) in [
        ("draft", Some("something else"), false),
        ("queued prompt", None, true),
    ] {
        let mut rt = runtime((1000.0, 900.0));
        rt.update(|s, _| {
            s.open_session = Some("s1".to_owned());
            s.session = Some(session("s1", "Thinking chat"));
            s.pending.clear();
            s.composer = draft
                .map(|text| TextEdit::new(text.to_owned()))
                .unwrap_or_default();
            s.features.inbox.clear();
            s.features.inbox_loading = false;
            if queued {
                s.features.inbox.push(opencode_sdk::InboxItem {
                    id: "i1".to_owned(),
                    session_id: "s1".to_owned(),
                    time: opencode_sdk::InboxTime { created: 0.0 },
                    kind: "user".to_owned(),
                    payload: serde_json::json!({ "text": "queued" }),
                    delivery: Some(opencode_sdk::InboxDelivery::Queue),
                });
            }
            s.messages = vec![
                user_message("u1", "Reword this prompt"),
                assistant_message("a1", vec![part(ContentKind::Reasoning, Some("Thinking"))]),
            ];
        });
        rt.frame(0.0);
        ctrl(&mut rt, Key::Escape);
        let request = rt
            .state
            .pending
            .values()
            .find(|request| matches!(request, Request::InterruptSession { .. }))
            .cloned()
            .expect("interrupt request");
        assert!(
            matches!(
                &request,
                Request::InterruptSession { session, take_back } if session == "s1" && !*take_back
            ),
            "{name} keeps the plain interrupt"
        );
        rt.update(|s, _| s.pending.clear());
        deliver(
            &mut rt,
            request,
            Ok(Payload::SessionInterrupted {
                session_id: "s1".to_owned(),
                interrupted: true,
                restored: None,
            }),
        );
        assert_eq!(rt.state.composer.text, draft.unwrap_or(""));
        assert_eq!(rt.state.messages.len(), 2, "{name} leaves the transcript alone");
    }
}

#[test]
fn interrupt_unanswered_prompt_requires_no_assistant_answer() {
    let prompt = user_message("u1", "prompt");
    let thinking = assistant_message("a1", vec![part(ContentKind::Reasoning, Some("thinking"))]);
    assert!(interrupt_unanswered_prompt(&[prompt.clone(), thinking]).is_some());
    for message in [
        assistant_message("a2", vec![part(ContentKind::Text, Some("answer"))]),
        assistant_message("a3", vec![part(ContentKind::Tool, Some("tool"))]),
        SessionMessage {
            id: "m-shell".to_owned(),
            time: MessageTime::default(),
            kind: MessageKind::Shell,
            text: None,
            content: Vec::new(),
            extra: serde_json::Map::new(),
        },
        SessionMessage {
            id: "m-compact".to_owned(),
            time: MessageTime::default(),
            kind: MessageKind::Compaction,
            text: None,
            content: Vec::new(),
            extra: serde_json::Map::new(),
        },
        SessionMessage {
            id: "m-synthetic".to_owned(),
            time: MessageTime::default(),
            kind: MessageKind::Synthetic,
            text: Some("synthetic".to_owned()),
            content: Vec::new(),
            extra: serde_json::Map::new(),
        },
    ] {
        assert!(interrupt_unanswered_prompt(&[prompt.clone(), message]).is_none());
    }
    let blank = assistant_message("a4", vec![part(ContentKind::Text, Some("  \n"))]);
    assert!(interrupt_unanswered_prompt(&[prompt, blank]).is_some());
}

#[test]
fn headless_single_step_is_not_wrapped_in_group() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut single_tool = part(ContentKind::Tool, Some("ok"));
    single_tool
        .extra
        .insert("name".to_owned(), Value::String("shell".to_owned()));
    single_tool.extra.insert(
        "state".to_owned(),
        serde_json::json!({
            "status": "completed",
            "input": {"command": "echo ok"},
            "content": [{"type": "text", "text": "ok\n"}]
        }),
    );
    let messages = vec![
        user_message("u0", "question"),
        assistant_message(
            "a1",
            vec![part(ContentKind::Reasoning, Some("only thinking"))],
        ),
        user_message("u1", "follow-up"),
        assistant_message("a2", vec![single_tool]),
    ];

    let descriptors = conversation_descriptors(&messages);
    let reasoning_step = descriptors
        .iter()
        .find(|descriptor| descriptor.key == "a1:0")
        .expect("single reasoning step");
    assert!(matches!(
        reasoning_step.kind,
        ConversationRowKind::Step { .. }
    ));
    let tool_step = descriptors
        .iter()
        .find(|descriptor| descriptor.key == "a2:0")
        .expect("single tool step");
    assert!(matches!(
        tool_step.kind,
        ConversationRowKind::Step { .. }
    ));

    let multi = conversation_descriptors(&[assistant_message(
        "a3",
        vec![
            part(ContentKind::Reasoning, Some("first")),
            part(ContentKind::Reasoning, Some("second")),
        ],
    )]);
    assert!(matches!(
        multi[0].kind,
        ConversationRowKind::Group { .. }
    ));

    let mut rt = runtime((900.0, 900.0));
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Single steps"));
        s.messages = messages;
        s.open_blocks.clear();
        s.open_blocks.insert("a1:0".to_owned());
        s.open_blocks.insert("a2:0".to_owned());
        s.focused_target = None;
        s.inspect_target = None;
        s.pending.clear();
    });
    for _ in 0..3 {
        rt.frame(0.0);
    }
    let keys: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|element| element.key)
        .collect();
    assert!(keys.iter().any(|key| key == "drawer-a1:0"));
    assert!(keys.iter().any(|key| key == "md-a1:0"));
    assert!(keys.iter().any(|key| key == "drawer-a2:0"));
    assert!(keys.iter().any(|key| key == "md-a2:0"));
    assert!(
        !keys.iter().any(|key| key.contains("/step-")),
        "single steps are not wrapped in a group: {keys:?}"
    );
}

#[test]
fn headless_collapsible_message_uses_one_indented_container() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((900.0, 900.0));
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Drawer container"));
        s.messages = vec![assistant_message(
            "a1",
            vec![part(ContentKind::Reasoning, Some("indented thinking body"))],
        )];
        s.open_blocks.clear();
        s.open_blocks.insert("a1:0".to_owned());
        s.focused_target = None;
        s.inspect_target = None;
        s.pending.clear();
    });
    for _ in 0..3 {
        rt.frame(0.0);
    }
    let element = |key: &str| {
        rt.elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key) && !element.exiting)
            .unwrap_or_else(|| panic!("{key} mounted"))
    };
    let outer = element("a1:0").rect;
    let header = element("drawer-a1:0").rect;
    let body = element("md-a1:0").rect;
    assert!(
        header[1] >= outer[1] - 1.0 && header[1] + header[3] <= outer[1] + outer[3] + 1.0,
        "header sits inside the shared container: outer={outer:?} header={header:?}"
    );
    assert!(
        body[1] >= header[1] + header[3] - 1.0,
        "body sits below the header inside the same container: header={header:?} body={body:?}"
    );
    assert!(
        body[1] + body[3] <= outer[1] + outer[3] + 1.0,
        "body stays inside the shared container: outer={outer:?} body={body:?}"
    );
    assert!(
        body[0] >= outer[0] + 40.0,
        "body contents are indented from the container edge: outer={outer:?} body={body:?}"
    );
}

#[test]
fn headless_project_session_context_menu_actions() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1100.0, 1000.0));
    deliver(
        &mut rt,
        Request::Projects,
        Ok(Payload::Projects {
            projects: vec![project("p1", "Alpha")],
            latest_finished: HashMap::new(),
            session_meta: HashMap::new(),
        }),
    );
    rt.update(|s, _| s.pending.clear());
    rt.click("project-p1");
    deliver(
        &mut rt,
        Request::ProjectSessions {
            project_id: "p1".to_owned(),
            directory: "/tmp/p1".to_owned(),
        },
        Ok(Payload::ProjectSessions {
            project_id: "p1".to_owned(),
            sessions: vec![ProjectSession {
                session: session("s1", "Feature chat"),
                latest_user: None,
            }],
        }),
    );
    deliver(
        &mut rt,
        Request::ProjectWorktrees {
            project_id: "p1".to_owned(),
        },
        Ok(Payload::ProjectWorktrees {
            project_id: "p1".to_owned(),
            worktrees: Vec::new(),
        }),
    );
    rt.update(|s, _| s.pending.clear());

    right_click(&mut rt, "project-session-p1-s1");
    assert!(
        rt.state
            .popup_menu
            .as_ref()
            .is_some_and(|menu| menu.is_open())
    );
    for item in [
        "rename-session",
        "move-to-worktree",
        "interrupt-session",
        "fork-session",
        "delete-session",
    ] {
        assert!(
            rt.find(&format!("context-menu-item-{item}")).is_some(),
            "{item} is offered in the projects list"
        );
    }

    // Rename edits the right-clicked session, not only the open conversation.
    rt.click("context-menu-item-rename-session");
    rt.frame(0.0);
    assert!(rt.state.rename_open);
    assert_eq!(rt.state.rename_target.as_deref(), Some("s1"));
    assert_eq!(rt.state.rename_edit.text, "Feature chat");
    rt.update(|s, _| {
        s.rename_edit = TextEdit::new("Renamed chat".to_owned());
    });
    rt.click("session-rename-confirm");
    rt.frame(0.0);
    assert!(!rt.state.rename_open);
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::RenameSession { session, title }
                if session == "s1" && title == "Renamed chat"
        )
    }));
    rt.update(|s, _| s.pending.clear());

    right_click(&mut rt, "project-session-p1-s1");
    rt.click("context-menu-item-move-to-worktree");
    rt.frame(0.0);
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::MoveSessionToWorktree { session, project_id, name }
                if session == "s1" && project_id == "p1" && name == "feature-chat"
        )
    }));
    rt.update(|s, _| s.pending.clear());

    right_click(&mut rt, "project-session-p1-s1");
    rt.click("context-menu-item-interrupt-session");
    rt.frame(0.0);
    assert!(rt.state.pending.values().any(|request| {
        matches!(request, Request::InterruptSession { session, .. } if session == "s1")
    }));
    rt.update(|s, _| s.pending.clear());

    right_click(&mut rt, "project-session-p1-s1");
    rt.click("context-menu-item-fork-session");
    rt.frame(0.0);
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::ForkSession { session, before } if session == "s1" && before.is_none()
        )
    }));
    rt.update(|s, _| s.pending.clear());

    right_click(&mut rt, "project-session-p1-s1");
    rt.click("context-menu-item-delete-session");
    rt.frame(0.0);
    assert!(rt.state.pending.values().any(|request| {
        matches!(request, Request::DeleteSession { session } if session == "s1")
    }));
}

#[test]
fn headless_merge_worktree_success_removes_row_and_refreshes() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1100.0, 1000.0));
    deliver(
        &mut rt,
        Request::Projects,
        Ok(Payload::Projects {
            projects: vec![project("p1", "Alpha")],
            latest_finished: HashMap::new(),
            session_meta: HashMap::new(),
        }),
    );
    rt.update(|s, _| s.pending.clear());
    rt.click("project-p1");
    deliver(
        &mut rt,
        Request::ProjectWorktrees {
            project_id: "p1".to_owned(),
        },
        Ok(Payload::ProjectWorktrees {
            project_id: "p1".to_owned(),
            worktrees: vec![ProjectWorktree {
                worktree: Worktree {
                    directory: "/tmp/p1-wt".to_owned(),
                    strategy: Some("git".to_owned()),
                },
                sessions: Vec::new(),
            }],
        }),
    );
    deliver(
        &mut rt,
        Request::ProjectWorktreeStatuses {
            canonical: "/tmp/p1".to_owned(),
            directories: vec!["/tmp/p1-wt".to_owned()],
        },
        Ok(Payload::WorktreeStatuses {
            statuses: vec![(
                "/tmp/p1-wt".to_owned(),
                WorktreeStatus {
                    state: WorktreeState::Active,
                    branch: Some("feature".to_owned()),
                    base: Some("master".to_owned()),
                },
            )],
        }),
    );
    rt.click("worktree-merge-p1-0");
    rt.update(|s, _| s.pending.clear());
    deliver(
        &mut rt,
        Request::MergeWorktree {
            project_id: "p1".to_owned(),
            canonical: "/tmp/p1".to_owned(),
            directory: "/tmp/p1-wt".to_owned(),
        },
        Ok(Payload::WorktreeMerged {
            project_id: "p1".to_owned(),
            directory: "/tmp/p1-wt".to_owned(),
            base: "master".to_owned(),
        }),
    );
    assert!(rt.find("worktree-p1-0").is_none());
    assert_eq!(
        rt.state.notice.as_deref(),
        Some("Merged p1-wt into master and removed worktree")
    );
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::ProjectWorktrees { project_id } if project_id == "p1"
        )
    }));
}

#[test]
fn headless_project_worktrees_listing_creation_and_removal() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1100.0, 1000.0));

    deliver(
        &mut rt,
        Request::Projects,
        Ok(Payload::Projects {
            projects: vec![project("p1", "Alpha")],
            latest_finished: HashMap::new(),
            session_meta: HashMap::new(),
        }),
    );
    rt.update(|s, _| s.pending.clear());
    rt.click("project-p1");
    assert!(rt.state.expanded_projects.contains("p1"));
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::ProjectWorktrees { project_id } if project_id == "p1"
        )
    }));

    let mut base = session("base-session", "Base chat");
    base.location.directory = "/tmp/p1".to_owned();
    let mut worktree_session = session("wt-session", "Worktree chat");
    worktree_session.location.directory = "/tmp/p1-wt".to_owned();
    deliver(
        &mut rt,
        Request::ProjectSessions {
            project_id: "p1".to_owned(),
            directory: "/tmp/p1".to_owned(),
        },
        Ok(Payload::ProjectSessions {
            project_id: "p1".to_owned(),
            sessions: vec![ProjectSession {
                session: base,
                latest_user: None,
            }],
        }),
    );
    deliver(
        &mut rt,
        Request::ProjectWorktrees {
            project_id: "p1".to_owned(),
        },
        Ok(Payload::ProjectWorktrees {
            project_id: "p1".to_owned(),
            worktrees: vec![ProjectWorktree {
                worktree: Worktree {
                    directory: "/tmp/p1-wt".to_owned(),
                    strategy: Some("git".to_owned()),
                },
                sessions: vec![ProjectSession {
                    session: worktree_session,
                    latest_user: None,
                }],
            }],
        }),
    );

    // Listing worktrees asks the server for each worktree's VCS status.
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::ProjectWorktreeStatuses { canonical, directories }
                if canonical == "/tmp/p1" && directories == &vec!["/tmp/p1-wt".to_owned()]
        )
    }));
    let look = rt.state.look();
    let active_icon = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some("worktree-icon-p1-0"))
        .expect("worktree icon defaults to active");
    assert_eq!(
        active_icon.label.as_deref(),
        Some("Worktree p1-wt: active")
    );
    assert_eq!(
        active_icon.text_color,
        Some(worktree_status_color(look, None))
    );

    // Merged worktrees turn green; dirty ones use the warning color.
    let merged = WorktreeStatus {
        state: WorktreeState::Merged,
        branch: Some("feature".to_owned()),
        base: Some("master".to_owned()),
    };
    deliver(
        &mut rt,
        Request::ProjectWorktreeStatuses {
            canonical: "/tmp/p1".to_owned(),
            directories: vec!["/tmp/p1-wt".to_owned()],
        },
        Ok(Payload::WorktreeStatuses {
            statuses: vec![("/tmp/p1-wt".to_owned(), merged.clone())],
        }),
    );
    let merged_icon = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some("worktree-icon-p1-0"))
        .expect("merged worktree icon");
    assert_eq!(
        merged_icon.label.as_deref(),
        Some("Worktree p1-wt: merged into master")
    );
    assert_eq!(
        merged_icon.text_color,
        Some(worktree_status_color(look, Some(&merged)))
    );
    assert_ne!(
        merged_icon.text_color,
        Some(worktree_status_color(look, None))
    );

    let dirty = WorktreeStatus {
        state: WorktreeState::Dirty,
        branch: Some("feature".to_owned()),
        base: Some("master".to_owned()),
    };
    deliver(
        &mut rt,
        Request::ProjectWorktreeStatuses {
            canonical: "/tmp/p1".to_owned(),
            directories: vec!["/tmp/p1-wt".to_owned()],
        },
        Ok(Payload::WorktreeStatuses {
            statuses: vec![("/tmp/p1-wt".to_owned(), dirty.clone())],
        }),
    );
    let dirty_icon = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some("worktree-icon-p1-0"))
        .expect("dirty worktree icon");
    assert_eq!(
        dirty_icon.label.as_deref(),
        Some("Worktree p1-wt: uncommitted changes")
    );
    assert_eq!(
        dirty_icon.text_color,
        Some(worktree_status_color(look, Some(&dirty)))
    );

    let conflicts = WorktreeStatus {
        state: WorktreeState::Conflicts,
        branch: Some("feature".to_owned()),
        base: Some("master".to_owned()),
    };
    deliver(
        &mut rt,
        Request::ProjectWorktreeStatuses {
            canonical: "/tmp/p1".to_owned(),
            directories: vec!["/tmp/p1-wt".to_owned()],
        },
        Ok(Payload::WorktreeStatuses {
            statuses: vec![("/tmp/p1-wt".to_owned(), conflicts.clone())],
        }),
    );
    let conflict_icon = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some("worktree-icon-p1-0"))
        .expect("conflicting worktree icon");
    assert_eq!(
        conflict_icon.label.as_deref(),
        Some("Worktree p1-wt: conflicts with master")
    );
    assert_eq!(
        conflict_icon.text_color,
        Some(worktree_status_color(look, Some(&conflicts)))
    );
    assert!(rt.find("worktree-merge-p1-0").is_none());

    // Only clean, unmerged, conflict-free worktrees get the merge action.
    let active = WorktreeStatus {
        state: WorktreeState::Active,
        branch: Some("feature".to_owned()),
        base: Some("master".to_owned()),
    };
    deliver(
        &mut rt,
        Request::ProjectWorktreeStatuses {
            canonical: "/tmp/p1".to_owned(),
            directories: vec!["/tmp/p1-wt".to_owned()],
        },
        Ok(Payload::WorktreeStatuses {
            statuses: vec![("/tmp/p1-wt".to_owned(), active)],
        }),
    );
    assert!(rt.find("worktree-merge-p1-0").is_some());
    rt.click("worktree-merge-p1-0");
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::MergeWorktree { project_id, canonical, directory }
                if project_id == "p1"
                    && canonical == "/tmp/p1"
                    && directory == "/tmp/p1-wt"
        )
    }));
    rt.update(|s, _| s.pending.clear());

    // Base sessions and worktrees sit directly under the project; worktree sessions are nested.
    let base_rect = rt
        .find("project-session-p1-base-session")
        .expect("base session");
    let worktree_rect = rt.find("worktree-p1-0").expect("worktree row");
    let worktree_session_rect = rt
        .find("worktree-session-p1-0-wt-session")
        .expect("worktree session");
    assert_eq!(base_rect.0.round(), worktree_rect.0.round());
    assert!(worktree_session_rect.0 > worktree_rect.0);

    // The worktree's session list can collapse and expand from its caret/row.
    rt.click("worktree-toggle-p1-0");
    assert!(rt.find("worktree-p1-0").is_some());
    assert!(rt.find("worktree-session-p1-0-wt-session").is_none());
    rt.click("worktree-toggle-p1-0");
    assert!(rt.find("worktree-session-p1-0-wt-session").is_some());
    rt.click("worktree-p1-0");
    assert!(rt.find("worktree-session-p1-0-wt-session").is_none());
    rt.click("worktree-p1-0");
    assert!(rt.find("worktree-session-p1-0-wt-session").is_some());

    // The project action opens the worktree dialog with only a name field.
    rt.update(|s, _| s.pending.clear());
    rt.click("project-worktree-new-p1");
    assert!(rt.state.worktree_create_open);
    assert!(rt.find("worktree-create-overlay").is_some());
    assert!(rt.find("worktree-create-branch").is_none());
    assert!(rt.find("worktree-create-from").is_none());
    rt.click("worktree-create-generate");
    let generated = rt.state.worktree_create_name.text.clone();
    assert!(!generated.is_empty());
    assert_eq!(slugify_worktree_name(&generated), generated);
    rt.update(|s, _| {
        s.worktree_create_name = TextEdit::new("My Feature!".to_owned());
    });
    rt.click("worktree-create-confirm");
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::CreateWorktree { project_id, name }
                if project_id == "p1" && name == "my-feature"
        )
    }));

    // Creating a worktree also opens a blank session there and expands the project.
    let mut created_session = session("new-wt-session", "");
    created_session.location.directory = "/tmp/p1-my-feature".to_owned();
    deliver(
        &mut rt,
        Request::CreateWorktree {
            project_id: "p1".to_owned(),
            name: "my-feature".to_owned(),
        },
        Ok(Payload::WorktreeCreated {
            project_id: "p1".to_owned(),
            worktree: Worktree {
                directory: "/tmp/p1-my-feature".to_owned(),
                strategy: None,
            },
            session: Box::new(created_session),
        }),
    );
    assert!(!rt.state.worktree_create_open);
    assert_eq!(rt.state.open_session.as_deref(), Some("new-wt-session"));
    assert!(rt.state.expanded_projects.contains("p1"));
    assert!(rt.state.pending.values().any(|request| {
        matches!(request, Request::ProjectWorktrees { project_id } if project_id == "p1")
    }));

    // Worktree "+" starts a new session in the worktree directory.
    rt.update(|s, _| s.pending.clear());
    rt.click("worktree-new-session-p1-0");
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::CreateSession { directory: Some(dir) } if dir == "/tmp/p1-wt"
        )
    }));

    // Removing a worktree with local changes offers a forced retry, then clears the row.
    rt.update(|s, _| s.pending.clear());
    rt.click("worktree-remove-p1-0");
    assert!(rt.state.worktree_remove_open);
    assert!(rt.find("worktree-remove-overlay").is_some());
    rt.click("worktree-remove-confirm");
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::RemoveWorktree { project_id, directory, force }
                if project_id == "p1" && directory == "/tmp/p1-wt" && !force
        )
    }));
    deliver(
        &mut rt,
        Request::RemoveWorktree {
            project_id: "p1".to_owned(),
            directory: "/tmp/p1-wt".to_owned(),
            force: false,
        },
        Ok(Payload::WorktreeRemoveNeedsForce {
            project_id: "p1".to_owned(),
            directory: "/tmp/p1-wt".to_owned(),
            message: "worktree has local changes".to_owned(),
        }),
    );
    assert!(rt.state.worktree_remove_open);
    assert!(rt.state.worktree_remove_force);
    rt.update(|s, _| s.pending.clear());
    rt.click("worktree-remove-confirm");
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::RemoveWorktree { project_id, directory, force }
                if project_id == "p1" && directory == "/tmp/p1-wt" && *force
        )
    }));
    deliver(
        &mut rt,
        Request::RemoveWorktree {
            project_id: "p1".to_owned(),
            directory: "/tmp/p1-wt".to_owned(),
            force: true,
        },
        Ok(Payload::WorktreeRemoved {
            project_id: "p1".to_owned(),
            directory: "/tmp/p1-wt".to_owned(),
        }),
    );
    assert!(!rt.state.worktree_remove_open);
    assert!(rt.find("worktree-p1-0").is_none());
}

#[test]
fn headless_sidebar_nests_subagent_sessions_under_parent() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1100.0, 1000.0));

    deliver(
        &mut rt,
        Request::Projects,
        Ok(Payload::Projects {
            projects: vec![project("p1", "Alpha")],
            latest_finished: HashMap::new(),
            session_meta: HashMap::new(),
        }),
    );
    rt.update(|s, _| s.pending.clear());
    rt.click("project-p1");

    let parent = session("parent-session", "Parent task");
    let mut child = session("child-session", "Subagent task");
    child.parent_id = Some("parent-session".to_owned());
    let mut grandchild = session("grandchild-session", "Nested subagent");
    grandchild.parent_id = Some("child-session".to_owned());

    // Child ordering in the payload must not move a subagent above its parent.
    deliver(
        &mut rt,
        Request::ProjectSessions {
            project_id: "p1".to_owned(),
            directory: "/tmp/p1".to_owned(),
        },
        Ok(Payload::ProjectSessions {
            project_id: "p1".to_owned(),
            sessions: vec![
                ProjectSession {
                    session: grandchild,
                    latest_user: None,
                },
                ProjectSession {
                    session: child,
                    latest_user: None,
                },
                ProjectSession {
                    session: parent,
                    latest_user: None,
                },
            ],
        }),
    );
    deliver(
        &mut rt,
        Request::ProjectWorktrees {
            project_id: "p1".to_owned(),
        },
        Ok(Payload::ProjectWorktrees {
            project_id: "p1".to_owned(),
            worktrees: Vec::new(),
        }),
    );

    let parent_rect = rt
        .find("project-session-p1-parent-session")
        .expect("parent session");
    let child_rect = rt
        .find("project-session-p1-child-session")
        .expect("child session");
    let grandchild_rect = rt
        .find("project-session-p1-grandchild-session")
        .expect("grandchild session");
    assert!(parent_rect.1 < child_rect.1 && child_rect.1 < grandchild_rect.1);
    assert!(child_rect.0 > parent_rect.0);
    assert!(grandchild_rect.0 > child_rect.0);

    // Subagent lists toggle independently at each parent.
    rt.click("project-session-p1-child-session-toggle");
    assert!(rt.state.open_session.is_none());
    assert!(rt.find("project-session-p1-child-session").is_some());
    assert!(rt.find("project-session-p1-grandchild-session").is_none());
    rt.click("project-session-p1-child-session-toggle");
    assert!(rt.find("project-session-p1-grandchild-session").is_some());

    rt.click("project-session-p1-parent-session-toggle");
    assert!(rt.find("project-session-p1-parent-session").is_some());
    assert!(rt.find("project-session-p1-child-session").is_none());
    assert!(
        rt.find("project-session-p1-parent-session-toggle")
            .is_some()
    );
    rt.click("project-session-p1-parent-session-toggle");
    assert!(rt.find("project-session-p1-child-session").is_some());
    assert!(rt.find("project-session-p1-grandchild-session").is_some());

    // Running sessions nest the same way when the parent is also running.
    let running_parent = session("running-parent", "Running parent");
    let mut running_child = session("running-child", "Running subagent");
    running_child.parent_id = Some("running-parent".to_owned());
    deliver(
        &mut rt,
        Request::Running,
        Ok(Payload::Running(vec![running_child, running_parent])),
    );
    let running_parent_rect = rt.find("session-running-parent").expect("running parent");
    let running_child_rect = rt.find("session-running-child").expect("running child");
    assert!(running_parent_rect.1 < running_child_rect.1);
    assert!(running_child_rect.0 > running_parent_rect.0);

    rt.click("session-running-parent-toggle");
    assert!(rt.find("session-running-parent").is_some());
    assert!(rt.find("session-running-child").is_none());
    rt.click("session-running-parent-toggle");
    assert!(rt.find("session-running-child").is_some());
}

#[test]
fn headless_session_header_shows_worktree_badge() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1100.0, 900.0));
    seed_conversation(&mut rt);
    deliver(
        &mut rt,
        Request::Projects,
        Ok(Payload::Projects {
            projects: vec![project("p1", "Alpha")],
            latest_finished: HashMap::new(),
            session_meta: HashMap::new(),
        }),
    );

    // Base-directory sessions have no worktree badge.
    assert!(rt.find("session-worktree-badge").is_none());

    let mut worktree_session = session("s1", "Worktree chat");
    worktree_session.location.directory = "/tmp/p1-feature".to_owned();
    deliver(
        &mut rt,
        Request::Session("s1".to_owned()),
        Ok(Payload::Session(Box::new(worktree_session))),
    );
    assert!(rt.find("session-worktree-badge").is_some());
    let name = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some("session-worktree-name"))
        .and_then(|element| element.text);
    assert_eq!(name.as_deref(), Some("p1-feature"));
    let (title_rect, _) = rt
        .presented("session-title-text")
        .expect("session title text");
    let (badge_rect, _) = rt
        .presented("session-worktree-badge")
        .expect("worktree badge");
    let (usage_rect, _) = rt.presented("context-usage").expect("context usage");
    assert!(badge_rect[0] >= title_rect[0] + title_rect[2]);
    assert!(badge_rect[0] < usage_rect[0]);

    // Returning to a session in the base directory hides the badge.
    deliver(
        &mut rt,
        Request::Session("s1".to_owned()),
        Ok(Payload::Session(Box::new(session("s1", "Base chat")))),
    );
    assert!(rt.find("session-worktree-badge").is_none());
}

#[test]
fn headless_synthetic_background_shell_is_collapsible_and_clean() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((900.0, 900.0));
    let message = SessionMessage {
        id: "syn-bg".to_owned(),
        time: MessageTime::default(),
        kind: MessageKind::Synthetic,
        text: Some(
            "<background-result kind=\"shell\" id=\"sh_1\" state=\"completed\" command=\"python3 proxy.py\">\nline one\nline two\n</background-result>"
                .to_owned(),
        ),
        content: Vec::new(),
        extra: serde_json::json!({
            "description": "python3 proxy.py\nsecond command line",
            "metadata": {
                "source": "shell",
                "state": "completed",
                "exit": 143,
                "truncated": false,
            },
        })
        .as_object()
        .cloned()
        .expect("object"),
    };
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Synthetic"));
        s.messages = vec![message];
        s.focused_target = None;
        s.inspect_target = None;
        s.open_blocks.clear();
        s.pending.clear();
    });
    rt.frame(0.0);
    assert!(rt.find("md-synthetic-syn-bg").is_none());
    assert!(
        rt.elements()
            .iter()
            .any(|element| element.text.as_deref() == Some("Background shell · python3 proxy.py · exit 143")),
        "background shell label is concise and single-line"
    );

    rt.click("drawer-synthetic-syn-bg");
    rt.frame(0.0);
    assert!(rt.state.open_blocks.contains("synthetic-syn-bg"));
    let body = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some("md-synthetic-syn-bg"))
        .and_then(|element| element.text)
        .expect("expanded synthetic body");
    assert!(body.contains("python3 proxy.py"), "command rendered: {body}");
    assert!(body.contains("line one") && body.contains("line two"), "output rendered: {body}");
    assert!(!body.contains("<background-result"), "raw wrapper is stripped: {body}");

    let copied = focus_target_body(&rt.state.messages, "synthetic-syn-bg").expect("body");
    assert!(copied.contains("python3 proxy.py"));
    assert!(copied.contains("line one"));
    assert!(!copied.contains("<background-result"));

    rt.click("drawer-synthetic-syn-bg");
    rt.frame(0.0);
    assert!(!rt.state.open_blocks.contains("synthetic-syn-bg"));
    assert!(rt.find("md-synthetic-syn-bg").is_none());
}

#[test]
fn headless_subagent_message_is_distinct_and_collapsible() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((900.0, 900.0));
    let message = SessionMessage {
        id: "sub-1".to_owned(),
        time: MessageTime::default(),
        kind: MessageKind::Synthetic,
        text: Some(
            "<background-result kind=\"subagent\" sessionID=\"ses_child\" state=\"completed\" description=\"Review docs\">\nSubagent report body.\n</background-result>"
                .to_owned(),
        ),
        content: Vec::new(),
        extra: serde_json::json!({
            "description": "Review docs",
            "metadata": {
                "source": "subagent",
                "childID": "ses_child",
                "agent": "General",
                "state": "completed",
            },
        })
        .as_object()
        .cloned()
        .expect("object"),
    };
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Subagents"));
        s.messages = vec![message];
        s.focused_target = None;
        s.inspect_target = None;
        s.open_blocks.clear();
        s.pending.clear();
    });
    rt.frame(0.0);
    let targets = conversation_targets(&rt.state.messages, &rt.state.open_blocks);
    assert_eq!(targets, ["subagent-sub-1"]);
    assert!(rt.find("md-subagent-sub-1").is_none());
    assert!(
        rt.elements()
            .iter()
            .any(|element| element.text.as_deref() == Some("Subagent · Review docs")),
        "subagent label replaces generic synthetic label"
    );
    assert!(
        !rt.elements()
            .iter()
            .any(|element| element.text.as_deref() == Some("Synthetic · Review docs"))
    );

    rt.click("drawer-subagent-sub-1");
    rt.frame(0.0);
    assert!(rt.state.open_blocks.contains("subagent-sub-1"));
    let body = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some("md-subagent-sub-1"))
        .and_then(|element| element.text)
        .expect("expanded subagent body");
    assert!(body.contains("Subagent report body."));
    assert!(!body.contains("<background-result"));

    let copied = focus_target_body(&rt.state.messages, "subagent-sub-1").expect("body");
    assert!(copied.contains("Subagent report body."));
    assert!(!copied.contains("<background-result"));

    rt.click("drawer-subagent-sub-1");
    rt.frame(0.0);
    assert!(!rt.state.open_blocks.contains("subagent-sub-1"));
    assert!(rt.find("md-subagent-sub-1").is_none());
}

#[test]
fn synthetic_subagent_decodes_as_subagent_message_kind() {
    let message: SessionMessage = serde_json::from_value(serde_json::json!({
        "id": "sub-2",
        "time": {"created": 1.0},
        "type": "synthetic",
        "text": "<background-result kind=\"subagent\">\nDone.\n</background-result>",
        "description": "Work",
        "metadata": {"source": "subagent", "state": "completed"},
    }))
    .expect("subagent message");
    assert_eq!(message.kind, MessageKind::Subagent);
    assert_eq!(MessageKind::Subagent.as_query(), Some("synthetic"));

    let shell: SessionMessage = serde_json::from_value(serde_json::json!({
        "id": "syn-2",
        "time": {"created": 1.0},
        "type": "synthetic",
        "text": "shell output",
        "metadata": {"source": "shell", "state": "completed"},
    }))
    .expect("shell message");
    assert_eq!(shell.kind, MessageKind::Synthetic);
}

fn deliver_event(rt: &mut Runtime<State>, event: ServerEvent) {
    let event_tx = rt
        .state
        .services
        .as_ref()
        .expect("services remain available when headless_runtime skips setup")
        .event_tx
        .clone();
    event_tx.send(EventMsg::Event(event)).expect("send event");
    rt.frame(0.0);
}

fn deliver_event_msg(rt: &mut Runtime<State>, message: EventMsg) {
    let event_tx = rt
        .state
        .services
        .as_ref()
        .expect("services remain available when headless_runtime skips setup")
        .event_tx
        .clone();
    event_tx.send(message).expect("send event message");
    rt.frame(0.0);
}

fn server_event(id: &str, kind: &str, data: Value) -> ServerEvent {
    ServerEvent {
        id: id.to_owned(),
        created: Some(1000.0),
        kind: kind.to_owned(),
        location: None,
        metadata: None,
        durable: None,
        data,
    }
}

fn durable_event(
    id: &str,
    kind: &str,
    aggregate: &str,
    seq: u64,
    data: Value,
) -> ServerEvent {
    let mut event = server_event(id, kind, data);
    event.durable = Some(opencode_sdk::EventDurable {
        aggregate_id: aggregate.to_owned(),
        version: 1,
        seq,
    });
    event
}

#[test]
fn headless_events_update_sessions_running_transcript_and_delete() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1000.0, 1200.0));
    rt.update(|s, _| {
        s.projects = vec![project("p1", "Project One")];
        s.project_sessions.insert(
            "p1".to_owned(),
            vec![ProjectSession {
                session: session("s1", "Old title"),
                latest_user: Some(1.0),
            }],
        );
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Old title"));
        s.messages = vec![user_message("u1", "hello")];
        s.pending.clear();
    });

    deliver_event(
        &mut rt,
        server_event(
            "evt_1",
            "session.renamed",
            serde_json::json!({ "sessionID": "s1", "title": "New title" }),
        ),
    );
    assert_eq!(
        rt.state.session.as_ref().and_then(|s| s.title.as_deref()),
        Some("New title")
    );
    assert_eq!(
        rt.state.project_sessions["p1"][0].session.title.as_deref(),
        Some("New title")
    );

    deliver_event(
        &mut rt,
        server_event(
            "evt_2",
            "session.status",
            serde_json::json!({ "sessionID": "s1", "status": { "type": "busy" } }),
        ),
    );
    assert!(rt.state.running.iter().any(|session| session.id == "s1"));

    deliver_event(
        &mut rt,
        server_event(
            "evt_3",
            "session.text.delta",
            serde_json::json!({
                "sessionID": "s1",
                "assistantMessageID": "a1",
                "ordinal": 0,
                "delta": "hello"
            }),
        ),
    );
    deliver_event(
        &mut rt,
        server_event(
            "evt_4",
            "session.text.delta",
            serde_json::json!({
                "sessionID": "s1",
                "assistantMessageID": "a1",
                "ordinal": 0,
                "delta": " world"
            }),
        ),
    );
    let assistant = rt
        .state
        .messages
        .iter()
        .find(|message| message.id == "a1")
        .expect("assistant placeholder was created");
    assert_eq!(assistant.content[0].text.as_deref(), Some("hello world"));

    deliver_event(
        &mut rt,
        server_event(
            "evt_5",
            "session.tool.called",
            serde_json::json!({
                "sessionID": "s1",
                "assistantMessageID": "a1",
                "id": "tool_1",
                "input": {},
                "executed": false
            }),
        ),
    );
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::Message { session, message } if session == "s1" && message == "a1"
    )));

    deliver_event(
        &mut rt,
        server_event(
            "evt_6",
            "session.idle",
            serde_json::json!({ "sessionID": "s1" }),
        ),
    );
    assert!(rt.state.running.is_empty());
    assert_eq!(
        rt.state.session.as_ref().and_then(|s| s.time.idle),
        Some(1000.0)
    );
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::ViewSession { session, idle } if session == "s1" && *idle == 1000.0
    )));

    deliver_event(
        &mut rt,
        server_event(
            "evt_7",
            "session.deleted",
            serde_json::json!({ "sessionID": "s1" }),
        ),
    );
    assert!(rt.state.open_session.is_none());
    assert!(rt.state.session.is_none());
    assert!(rt.state.messages.is_empty());
    assert!(rt.state.project_sessions["p1"].is_empty());
}

#[test]
fn headless_notifications_fire_for_turn_outcomes_and_agent_questions() {
    let _lock = lock();
    let _config = TestConfig::new();
    let notifications = std::sync::Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let sink = std::sync::Arc::clone(&notifications);
    set_notification_handler(move |title, body| {
        sink.lock()
            .expect("notification sink")
            .push((title.to_owned(), body.to_owned()));
    });
    let mut rt = runtime((1000.0, 900.0));
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Notification chat"));
        s.messages.clear();
        s.pending.clear();
    });

    deliver_event(
        &mut rt,
        server_event(
            "evt-notify-1",
            "session.execution.succeeded",
            serde_json::json!({ "sessionID": "s1" }),
        ),
    );
    deliver_event(
        &mut rt,
        server_event(
            "evt-notify-2",
            "session.execution.failed",
            serde_json::json!({
                "sessionID": "s1",
                "error": { "type": "unknown", "message": "provider exploded" }
            }),
        ),
    );
    deliver_event(
        &mut rt,
        server_event(
            "evt-notify-3",
            "session.execution.interrupted",
            serde_json::json!({ "sessionID": "s1", "reason": "user" }),
        ),
    );
    deliver_event(
        &mut rt,
        server_event(
            "evt-notify-4",
            "form.created",
            serde_json::json!({
                "form": { "id": "form_1", "sessionID": "s1", "title": "Ship it?" }
            }),
        ),
    );
    assert_eq!(
        *notifications.lock().expect("notification sink"),
        vec![
            ("Turn finished".to_owned(), "Notification chat".to_owned()),
            (
                "Turn failed".to_owned(),
                "Notification chat: provider exploded".to_owned()
            ),
            (
                "Agent question".to_owned(),
                "Notification chat: Ship it?".to_owned()
            ),
        ]
    );
}

#[test]
fn headless_events_deduplicate_order_and_reconcile_on_connect() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1000.0, 1200.0));
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Start"));
        s.messages.clear();
        s.pending.clear();
    });

    deliver_event(
        &mut rt,
        durable_event(
            "evt_dup",
            "session.renamed",
            "s1",
            5,
            serde_json::json!({ "sessionID": "s1", "title": "First" }),
        ),
    );
    // Same event id is ignored even if its payload differs.
    deliver_event(
        &mut rt,
        durable_event(
            "evt_dup",
            "session.renamed",
            "s1",
            5,
            serde_json::json!({ "sessionID": "s1", "title": "Duplicate" }),
        ),
    );
    assert_eq!(
        rt.state.session.as_ref().and_then(|s| s.title.as_deref()),
        Some("First")
    );

    // A lower durable sequence is stale and ignored.
    deliver_event(
        &mut rt,
        durable_event(
            "evt_stale",
            "session.renamed",
            "s1",
            3,
            serde_json::json!({ "sessionID": "s1", "title": "Stale" }),
        ),
    );
    assert_eq!(
        rt.state.session.as_ref().and_then(|s| s.title.as_deref()),
        Some("First")
    );

    deliver_event(
        &mut rt,
        server_event(
            "evt_content",
            "session.message.content.updated",
            serde_json::json!({
                "sessionID": "s1",
                "messageID": "a1",
                "content": [{ "type": "text", "text": "canonical" }]
            }),
        ),
    );
    assert_eq!(
        rt.state
            .messages
            .iter()
            .find(|message| message.id == "a1")
            .and_then(|message| message.content.first())
            .and_then(|part| part.text.as_deref()),
        Some("canonical")
    );

    deliver_event_msg(
        &mut rt,
        EventMsg::Connected {
            stream: Some("stream-1".to_owned()),
        },
    );
    assert_eq!(rt.state.event_status, EventStatus::Connected);
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::Messages(session) if session == "s1"
    )));
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::Session(session) if session == "s1"
    )));

    rt.update(|s, _| s.pending.clear());
    deliver_event_msg(&mut rt, EventMsg::Disconnected);
    assert_eq!(rt.state.event_status, EventStatus::Disconnected);
    deliver_event_msg(
        &mut rt,
        EventMsg::Connected {
            stream: Some("stream-2".to_owned()),
        },
    );
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::Running
    )));
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::Projects
    )));
}

#[test]
fn headless_brainstorm_graph_navigates_and_forks_by_ctrl_drag() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1100.0, 900.0));
    deliver(
        &mut rt,
        Request::Projects,
        Ok(Payload::Projects {
            projects: vec![project("p1", "Alpha")],
            latest_finished: HashMap::new(),
            session_meta: HashMap::new(),
        }),
    );
    seed_conversation(&mut rt);

    let mut root = session("s1", "Headless chat");
    root.location.directory = "/tmp/p1".to_owned();
    root.time.updated = 10.0;
    let mut branch = session("s2", "Forked branch");
    branch.fork = Some(SessionFork {
        session_id: "s1".to_owned(),
        boundary: None,
    });
    branch.location.directory = "/tmp/p1-feature".to_owned();
    branch.time.updated = 20.0;
    deliver(
        &mut rt,
        Request::Running,
        Ok(Payload::Running(vec![branch.clone()])),
    );

    rt.click("session-brainstorm-button");
    rt.frame(0.0);
    assert!(rt.state.brainstorm.open);
    assert!(rt.state.pending.values().any(|request| {
        matches!(request, Request::BrainstormSessions)
    }));
    deliver(
        &mut rt,
        Request::BrainstormSessions,
        Ok(Payload::BrainstormSessions(vec![
            root.clone(),
            branch.clone(),
        ])),
    );
    for session_id in ["s1", "s2"] {
        assert!(rt.state.pending.values().any(|request| {
            matches!(request, Request::ContextUsage(id) if id == session_id)
        }));
    }
    deliver(
        &mut rt,
        Request::ContextUsage("s1".to_owned()),
        Ok(Payload::ContextUsage {
            session_id: "s1".to_owned(),
            usage: SessionContextUsage {
                session_id: "s1".to_owned(),
                estimated_total: 50_000,
                window: SessionContextWindow {
                    measured: 50_000,
                    limit: 100_000,
                },
            },
        }),
    );
    deliver(
        &mut rt,
        Request::ContextUsage("s2".to_owned()),
        Ok(Payload::ContextUsage {
            session_id: "s2".to_owned(),
            usage: SessionContextUsage {
                session_id: "s2".to_owned(),
                estimated_total: 25_000,
                window: SessionContextWindow {
                    measured: 25_000,
                    limit: 100_000,
                },
            },
        }),
    );
    rt.frame(0.0);

    assert!(rt.find("brainstorm").is_some());
    assert!(rt.find("brainstorm-header").is_some());
    assert!(rt.find("brainstorm-edges").is_some());
    assert!(rt.find("brainstorm-node-s1").is_some());
    assert!(rt.find("brainstorm-node-s2").is_some());
    let title = |key: &str| {
        rt.elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .and_then(|element| element.text)
    };
    assert_eq!(title("brainstorm-node-title-s1").as_deref(), Some("Headless chat"));
    assert_eq!(title("brainstorm-node-title-s2").as_deref(), Some("Forked branch"));
    assert_eq!(title("brainstorm-node-status-s2").as_deref(), Some("Running"));
    assert_eq!(
        title("brainstorm-node-context-s2").as_deref(),
        Some("Context 25.0k · 25%")
    );
    assert_eq!(
        title("brainstorm-node-worktree-s1").as_deref(),
        Some("main")
    );
    assert_eq!(
        title("brainstorm-node-worktree-s2").as_deref(),
        Some("p1-feature")
    );
    let (root_rect, _) = rt.presented("brainstorm-node-s1").expect("root node");
    let (branch_rect, _) = rt.presented("brainstorm-node-s2").expect("branch node");
    assert!(
        branch_rect[0] > root_rect[0] + root_rect[2],
        "forked session sits in the next column: root {root_rect:?}, branch {branch_rect:?}"
    );
    let edges = crate::brainstorm::brainstorm_fork_edges(&rt.state.brainstorm.sessions);
    assert_eq!(edges, vec![("s1".to_owned(), "s2".to_owned())]);

    // Clicking a node opens that session in the conversation view.
    rt.click("brainstorm-node-s2");
    rt.frame(0.0);
    assert!(!rt.state.brainstorm.open);
    assert_eq!(rt.state.open_session.as_deref(), Some("s2"));
    assert!(rt.find("conversation-header").is_some());
    assert!(rt.state.pending.values().any(|request| {
        matches!(request, Request::Session(id) if id == "s2")
    }));

    // Reopen the canvas; Ctrl+click-drag from a node creates a fork.
    rt.click("session-brainstorm-button");
    rt.frame(0.0);
    deliver(
        &mut rt,
        Request::BrainstormSessions,
        Ok(Payload::BrainstormSessions(vec![
            root.clone(),
            branch.clone(),
        ])),
    );
    rt.update(|s, _| s.pending.clear());
    rt.frame(0.0);
    let (x, y) = rt.find("brainstorm-node-s1").expect("root node position");
    let drop = (x + 120.0, y + 40.0);
    rt.pointer_move(x, y);
    rt.physical_input(PhysicalInput::Modifiers(Mods {
        ctrl: true,
        ..Mods::default()
    }));
    rt.pointer_down(x, y);
    rt.frame(0.0);
    rt.pointer_move(drop.0, drop.1);
    rt.frame(0.0);
    assert!(
        rt.find("brainstorm-fork-preview").is_some(),
        "dragging under Ctrl shows the new-node preview"
    );
    rt.pointer_up(drop.0, drop.1);
    rt.frame(0.0);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(0.0);
    assert_eq!(
        rt.state.open_session.as_deref(),
        Some("s2"),
        "Ctrl+drag does not open the source node as a plain click"
    );
    assert!(rt.state.brainstorm.open);
    assert!(rt.state.fork_dialog_open, "dropping opens the fork cutoff picker");
    assert_eq!(rt.state.fork_dialog_session.as_deref(), Some("s1"));
    assert!(rt.find("session-fork-overlay").is_some());
    assert!(
        rt.find("session-fork-message-0").is_some(),
        "the picker lists the source session's user messages"
    );
    assert!(!rt.state.pending.values().any(|request| {
        matches!(request, Request::ForkSession { .. })
    }));

    rt.click("session-fork-full");
    rt.frame(0.0);
    assert!(!rt.state.fork_dialog_open);
    assert!(rt.state.brainstorm.open);
    assert_eq!(rt.state.notice.as_deref(), Some("Forking session…"));
    assert!(rt.find("session-notice").is_some(), "fork notice is shown on the graph");
    assert!(rt.state.pending.values().any(|request| {
        matches!(request, Request::ForkSession { session, before: None } if session == "s1")
    }));
    let source_status = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some("brainstorm-node-status-s1"))
        .and_then(|element| element.text);
    assert_eq!(
        source_status.as_deref(),
        Some("Forking…"),
        "the source node reflects the in-flight fork"
    );

    let mut forked = session("s3", "Canvas fork");
    forked.fork = Some(SessionFork {
        session_id: "s1".to_owned(),
        boundary: None,
    });
    deliver(
        &mut rt,
        Request::ForkSession {
            session: "s1".to_owned(),
            before: None,
        },
        Ok(Payload::SessionForked(Box::new(forked))),
    );
    rt.frame(0.0);
    assert!(!rt.state.brainstorm.open, "forking opens the conversation view");
    assert_eq!(rt.state.open_session.as_deref(), Some("s3"));
    assert_eq!(rt.state.notice.as_deref(), Some("Forked session"));

    // The drop point is only a visual preview; the forked node joins the source's children
    // and the tree layout places it without keeping the dropped coordinates.
    let (placements, _, _) =
        crate::brainstorm::brainstorm_layout(&rt.state.brainstorm.sessions);
    let placement = |id: &str| {
        placements
            .iter()
            .find(|placement| placement.id == id)
            .unwrap_or_else(|| panic!("placement for {id}"))
    };
    let root = placement("s1");
    let branch = placement("s2");
    let fork = placement("s3");
    assert_eq!(branch.depth, 1);
    assert_eq!(fork.depth, 1);
    assert!(branch.x > root.x && fork.x > root.x);
    assert_eq!(branch.x, fork.x);
    assert_eq!(branch.y, root.y, "first child aligns with the root");
    assert!(fork.y > branch.y, "later sibling stacks below the first subtree");
}

#[test]
fn headless_brainstorm_scopes_component_and_offers_node_actions() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1100.0, 900.0));
    deliver(
        &mut rt,
        Request::Projects,
        Ok(Payload::Projects {
            projects: vec![project("p1", "Alpha")],
            latest_finished: HashMap::new(),
            session_meta: HashMap::new(),
        }),
    );
    seed_conversation(&mut rt);

    let root = session("s1", "Root");
    let mut child = session("s2", "Child");
    child.fork = Some(SessionFork {
        session_id: "s1".to_owned(),
        boundary: None,
    });
    let mut grandchild = session("s3", "Grandchild");
    grandchild.fork = Some(SessionFork {
        session_id: "s2".to_owned(),
        boundary: None,
    });
    let other_root = session("s4", "Other root");
    let mut other_child = session("s5", "Other child");
    other_child.fork = Some(SessionFork {
        session_id: "s4".to_owned(),
        boundary: None,
    });
    let all = vec![
        root.clone(),
        child.clone(),
        grandchild.clone(),
        other_root.clone(),
        other_child.clone(),
    ];

    let ids = |focus: Option<&str>| {
        crate::brainstorm::brainstorm_visible_sessions(&all, focus)
            .into_iter()
            .map(|session| session.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(Some("s1")), ["s1", "s2", "s3"]);
    assert_eq!(ids(Some("s2")), ["s1", "s2", "s3"]);
    assert_eq!(ids(Some("s4")), ["s4", "s5"]);
    assert!(ids(Some("missing")).is_empty());
    assert_eq!(ids(None).len(), 5);

    rt.click("session-brainstorm-button");
    rt.frame(0.0);
    rt.update(|s, _| s.pending.clear());
    deliver(
        &mut rt,
        Request::BrainstormSessions,
        Ok(Payload::BrainstormSessions(all)),
    );
    rt.frame(0.0);

    assert!(rt.find("brainstorm-node-s1").is_some());
    assert!(rt.find("brainstorm-node-s2").is_some());
    assert!(rt.find("brainstorm-node-s3").is_some());
    assert!(rt.find("brainstorm-node-s4").is_none());
    assert!(rt.find("brainstorm-node-s5").is_none());
    assert!(!rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::ContextUsage(id) if id == "s4" || id == "s5"
        )
    }));
    for id in ["s1", "s2", "s3"] {
        assert!(rt.state.pending.values().any(|request| {
            matches!(request, Request::ContextUsage(usage) if usage == id)
        }));
    }

    // Right-clicking a child opens the delete action.
    right_click(&mut rt, "brainstorm-node-s2");
    assert!(
        rt.state
            .popup_menu
            .as_ref()
            .is_some_and(|menu| menu.is_open())
    );
    assert!(rt.find("context-menu-item-delete-session").is_some());
    rt.click("context-menu-item-delete-session");
    rt.frame(0.0);
    assert!(rt.state.pending.values().any(|request| {
        matches!(request, Request::DeleteSession { session } if session == "s2")
    }));

    rt.update(|s, _| s.pending.clear());
    deliver(
        &mut rt,
        Request::DeleteSession {
            session: "s2".to_owned(),
        },
        Ok(Payload::SessionDeleted {
            session_id: "s2".to_owned(),
        }),
    );
    rt.frame(0.0);
    assert!(!rt
        .state
        .brainstorm
        .sessions
        .iter()
        .any(|session| session.id == "s2"));
    assert!(rt.find("brainstorm-node-s2").is_none());
    assert_eq!(rt.state.notice.as_deref(), Some("Session deleted"));
    assert!(rt.state.pending.values().any(|request| {
        matches!(request, Request::BrainstormSessions)
    }));

    // Every graph node offers the session actions on right-click.
    rt.update(|s, _| s.pending.clear());
    right_click(&mut rt, "brainstorm-node-s1");
    assert!(
        rt.state
            .popup_menu
            .as_ref()
            .is_some_and(|menu| menu.is_open())
    );
    for item in [
        "rename-session",
        "move-to-worktree",
        "interrupt-session",
        "fork-session",
        "delete-session",
    ] {
        assert!(
            rt.find(&format!("context-menu-item-{item}")).is_some(),
            "{item} is offered on root nodes"
        );
    }
}

#[test]
fn brainstorm_layout_places_nested_forks_by_depth() {
    let root = session("s1", "Root");
    let mut child = session("s2", "Child");
    child.fork = Some(SessionFork {
        session_id: "s1".to_owned(),
        boundary: None,
    });
    let mut grandchild = session("s3", "Grandchild");
    grandchild.fork = Some(SessionFork {
        session_id: "s2".to_owned(),
        boundary: None,
    });
    let sessions = vec![root, child, grandchild];
    assert_eq!(
        crate::brainstorm::brainstorm_fork_edges(&sessions),
        vec![
            ("s1".to_owned(), "s2".to_owned()),
            ("s2".to_owned(), "s3".to_owned())
        ]
    );
    let (placements, width, height) = crate::brainstorm::brainstorm_layout(&sessions);
    let depth = |id: &str| {
        placements
            .iter()
            .find(|placement| placement.id == id)
            .map(|placement| placement.depth)
    };
    let placement = |id: &str| {
        placements
            .iter()
            .find(|placement| placement.id == id)
            .unwrap_or_else(|| panic!("placement for {id}"))
    };
    assert_eq!(depth("s1"), Some(0));
    assert_eq!(depth("s2"), Some(1));
    assert_eq!(depth("s3"), Some(2));
    assert_eq!(placement("s1").y, placement("s2").y);
    assert_eq!(placement("s2").y, placement("s3").y);
    assert!(placement("s1").x < placement("s2").x);
    assert!(placement("s2").x < placement("s3").x);
    assert!(width > 3.0 * 248.0);
    assert!(height > 104.0);
}

#[test]
fn brainstorm_layout_aligns_first_child_and_stacks_siblings_below_subtrees() {
    let mut root = session("r", "Root");
    root.time.updated = 10.0;
    let mut a = session("a", "A");
    a.fork = Some(SessionFork {
        session_id: "r".to_owned(),
        boundary: None,
    });
    a.time.updated = 30.0;
    let mut a1 = session("a1", "A1");
    a1.fork = Some(SessionFork {
        session_id: "a".to_owned(),
        boundary: None,
    });
    a1.time.updated = 32.0;
    let mut a2 = session("a2", "A2");
    a2.fork = Some(SessionFork {
        session_id: "a".to_owned(),
        boundary: None,
    });
    a2.time.updated = 31.0;
    let mut a2a = session("a2a", "A2a");
    a2a.fork = Some(SessionFork {
        session_id: "a2".to_owned(),
        boundary: None,
    });
    a2a.time.updated = 33.0;
    let mut b = session("b", "B");
    b.fork = Some(SessionFork {
        session_id: "r".to_owned(),
        boundary: None,
    });
    b.time.updated = 20.0;
    let mut b1 = session("b1", "B1");
    b1.fork = Some(SessionFork {
        session_id: "b".to_owned(),
        boundary: None,
    });
    b1.time.updated = 34.0;
    let sessions = vec![root, a, a1, a2, a2a, b, b1];
    let (placements, _, _) = crate::brainstorm::brainstorm_layout(&sessions);
    let placement = |id: &str| {
        placements
            .iter()
            .find(|placement| placement.id == id)
            .unwrap_or_else(|| panic!("placement for {id}"))
    };
    let (r, a, a1, a2, a2a, b, b1) = (
        placement("r"),
        placement("a"),
        placement("a1"),
        placement("a2"),
        placement("a2a"),
        placement("b"),
        placement("b1"),
    );
    assert_eq!(a.y, r.y, "first child starts on the root row");
    assert_eq!(a1.y, a.y, "first child starts on its parent's row");
    assert!(a2.y > a1.y, "second child starts below the first subtree");
    assert_eq!(a2a.y, a2.y, "grandchild aligns with its parent");
    assert!(b.y > a2.y, "later sibling starts below the whole A subtree");
    assert_eq!(b1.y, b.y, "B's first child aligns with B");
    assert_eq!(a.x, b.x);
    assert_eq!(a1.x, a2.x);
    assert_eq!(a1.x, b1.x);
    for (index, left) in placements.iter().enumerate() {
        for right in &placements[index + 1..] {
            let overlap = (left.x - right.x).abs() < 248.0
                && (left.y - right.y).abs() < 104.0;
            assert!(
                !overlap,
                "{} overlaps {}: {left:?} vs {right:?}",
                left.id, right.id
            );
        }
    }
}
#[test]
fn headless_markdown_references_resolve_universally() {
    fn resolved(
        src: &str,
        directory: &str,
    ) -> Option<(String, Option<String>, String, String)> {
        resolve_server_file(src, directory)
            .map(|file| (file.fetch_path, file.location, file.name, file.mime))
    }
    assert_eq!(
        resolved("charts/chart.png", "/tmp/p1"),
        Some((
            "charts/chart.png".to_owned(),
            Some("/tmp/p1".to_owned()),
            "chart.png".to_owned(),
            "image/png".to_owned()
        ))
    );
    assert_eq!(
        resolved("docs/report.pdf?x=1#top", "/tmp/p1"),
        Some((
            "docs/report.pdf".to_owned(),
            Some("/tmp/p1".to_owned()),
            "report.pdf".to_owned(),
            "application/pdf".to_owned()
        ))
    );
    assert_eq!(
        resolved("/tmp/shots/a.png", "/tmp/p1"),
        Some((
            "/tmp/shots/a.png".to_owned(),
            Some("/tmp/shots".to_owned()),
            "a.png".to_owned(),
            "image/png".to_owned()
        ))
    );
    assert_eq!(
        resolved("file:///tmp/a%20b.png", "/tmp/p1"),
        Some((
            "/tmp/a b.png".to_owned(),
            Some("/tmp".to_owned()),
            "a b.png".to_owned(),
            "image/png".to_owned()
        ))
    );
    assert_eq!(
        resolved("file://localhost/tmp/notes.txt", "/tmp/p1"),
        Some((
            "/tmp/notes.txt".to_owned(),
            Some("/tmp".to_owned()),
            "notes.txt".to_owned(),
            "text/plain".to_owned()
        ))
    );
    assert_eq!(
        resolved("file://remote/tmp/notes.txt", "/tmp/p1"),
        None
    );
    assert_eq!(
        resolved("file:///C:/Users/me/report.pdf", "/tmp/p1"),
        Some((
            "C:/Users/me/report.pdf".to_owned(),
            Some("C:/Users/me".to_owned()),
            "report.pdf".to_owned(),
            "application/pdf".to_owned()
        ))
    );
    assert_eq!(
        resolved(r"C:\Users\me\report.pdf", "/tmp/p1"),
        Some((
            r"C:\Users\me\report.pdf".to_owned(),
            Some(r"C:\Users\me".to_owned()),
            "report.pdf".to_owned(),
            "application/pdf".to_owned()
        ))
    );
    assert_eq!(
        resolved(r"\\server\share\dir\file.txt", "/tmp/p1"),
        Some((
            r"\\server\share\dir\file.txt".to_owned(),
            Some(r"\\server\share\dir".to_owned()),
            "file.txt".to_owned(),
            "text/plain".to_owned()
        ))
    );
    assert_eq!(
        resolved(r"\\server\share\file.txt", "/tmp/p1"),
        Some((
            r"\\server\share\file.txt".to_owned(),
            Some(r"\\server\share".to_owned()),
            "file.txt".to_owned(),
            "text/plain".to_owned()
        ))
    );
    assert_eq!(resolved("https://example.com/a.png", "/tmp/p1"), None);
    assert_eq!(resolved("//example.com/a.png", "/tmp/p1"), None);
    assert_eq!(resolved("mailto:help@example.com", "/tmp/p1"), None);
    assert_eq!(resolved("javascript:alert(1)", "/tmp/p1"), None);
    assert_eq!(resolved("#section", "/tmp/p1"), None);
    assert_eq!(resolved("data:text/plain,hello", "/tmp/p1"), None);
    assert_eq!(
        parse_reference("//example.com/a.png"),
        ParsedReference::ExternalUrl("https://example.com/a.png".to_owned())
    );
    assert_eq!(
        parse_reference("javascript:alert(1)"),
        ParsedReference::Unsupported
    );
    assert!(reference_supported("docs/report.pdf"));
    assert!(reference_supported("data:text/plain,hello"));
    assert!(!reference_supported("javascript:alert(1)"));
    assert_eq!(markdown_image_name("file:///tmp/a%20b.png"), "a b.png");
    assert_eq!(
        decode_data_uri("data:text/plain,hello%20world"),
        Some(b"hello world".to_vec())
    );
    assert_eq!(
        decode_data_uri_parts("data:image/png;base64,iVBORw0KGgo="),
        Some(("image/png".to_owned(), vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]))
    );
}

#[test]
fn headless_markdown_links_open_urls_and_fetch_server_files() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1000.0, 1200.0));
    rt.update(|s, _| {
        s.image_cache = Some(ImageCache::new(Arc::new(|| {})));
        s.open_session = Some("s1".to_owned());
        s.session = None;
        s.messages.clear();
        s.pending.clear();
        s.settings.markdown = MarkdownMode::Render;
    });
    deliver(
        &mut rt,
        Request::Session("s1".to_owned()),
        Ok(Payload::Session(Box::new(session("s1", "Links")))),
    );
    let body = "[Web](https://example.com/page)\n\n[Mail](mailto:help@example.com)\n\n[Report](docs/report.pdf)\n\n[Abs](/tmp/p1/chart.png?x=1#top)\n\n[Bad](javascript:alert(1))";
    deliver(
        &mut rt,
        Request::Messages("s1".to_owned()),
        Ok(Payload::Messages {
            session_id: "s1".to_owned(),
            messages: vec![user_message("u1", body)],
            next_cursor: None,
        }),
    );
    rt.update(|s, _| s.notice = None);
    rt.frame(0.0);
    assert!(
        rt.elements().iter().any(|element| {
            element.key.as_deref() == Some("https://example.com/page")
                && element.role == "link"
        }),
        "http link is interactive"
    );
    assert!(
        !rt.elements().iter().any(|element| {
            element.key.as_deref() == Some("javascript:alert(1)") && element.role == "link"
        }),
        "unsupported scheme is not interactive"
    );

    rt.click("https://example.com/page");
    rt.frame(0.0);
    assert_eq!(
        rt.take_url_requests(),
        vec!["https://example.com/page".to_owned()]
    );
    rt.click("mailto:help@example.com");
    rt.frame(0.0);
    assert_eq!(
        rt.take_url_requests(),
        vec!["mailto:help@example.com".to_owned()]
    );

    rt.click("docs/report.pdf");
    rt.frame(0.0);
    let report_target = rt
        .state
        .pending
        .values()
        .find_map(|request| match request {
            Request::OpenReference { target } => Some(target.clone()),
            _ => None,
        })
        .expect("relative file request");
    assert_eq!(
        report_target,
        OpenTarget::ServerFile(ServerFileRef {
            fetch_path: "docs/report.pdf".to_owned(),
            location: Some("/tmp/p1".to_owned()),
            name: "report.pdf".to_owned(),
            mime: "application/pdf".to_owned(),
        })
    );
    deliver(
        &mut rt,
        Request::OpenReference {
            target: report_target,
        },
        Ok(Payload::FileReady {
            path: "/tmp/cache/report.pdf".to_owned(),
            mime: "application/pdf".to_owned(),
        }),
    );
    assert_eq!(
        rt.take_path_requests(),
        vec![rune::PathRequest {
            path: PathBuf::from("/tmp/cache/report.pdf"),
            action: rune::PathAction::Open,
        }]
    );

    rt.click("/tmp/p1/chart.png?x=1#top");
    rt.frame(0.0);
    let absolute_target = rt
        .state
        .pending
        .values()
        .find_map(|request| match request {
            Request::OpenReference { target }
                if matches!(
                    target,
                    OpenTarget::ServerFile(ServerFileRef { fetch_path, .. })
                        if fetch_path == "/tmp/p1/chart.png"
                ) =>
            {
                Some(target.clone())
            }
            _ => None,
        })
        .expect("absolute file request");
    assert_eq!(
        absolute_target,
        OpenTarget::ServerFile(ServerFileRef {
            fetch_path: "/tmp/p1/chart.png".to_owned(),
            location: Some("/tmp/p1".to_owned()),
            name: "chart.png".to_owned(),
            mime: "image/png".to_owned(),
        })
    );
    deliver(
        &mut rt,
        Request::OpenReference {
            target: absolute_target,
        },
        Err("not found".to_owned()),
    );
    assert_eq!(
        rt.state.notice.as_deref(),
        Some("Could not open chart.png: not found")
    );
}

#[test]
fn headless_markdown_images_render_inline_and_open_overlay() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1000.0, 1200.0));
    rt.update(|s, _| {
        s.image_cache = Some(ImageCache::new(Arc::new(|| {})));
        s.open_session = Some("s1".to_owned());
        s.session = None;
        s.messages.clear();
        s.pending.clear();
        s.settings.markdown = MarkdownMode::Render;
    });
    deliver(
        &mut rt,
        Request::Session("s1".to_owned()),
        Ok(Payload::Session(Box::new(session("s1", "Images")))),
    );
    let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
    let data_src = format!("data:image/png;base64,{png_b64}");
    let data_markdown = format!("Before\n\n![Inline pixel]({data_src})\n\nAfter");
    let messages = vec![
        user_message("u1", &data_markdown),
        assistant_message(
            "a1",
            vec![
                part(ContentKind::Text, Some("![File chart](charts/chart.png)")),
                part(
                    ContentKind::Text,
                    Some("![Remote diagram](https://example.com/diagram.png)"),
                ),
            ],
        ),
    ];
    deliver(
        &mut rt,
        Request::Messages("s1".to_owned()),
        Ok(Payload::Messages {
            session_id: "s1".to_owned(),
            messages,
            next_cursor: None,
        }),
    );
    let data_key = markdown_image_key("/tmp/p1", &data_src);
    assert!(rt.state.read_images.contains_key(&data_key));
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::ReadMarkdownImage { session_id, directory, src }
                if session_id == "s1"
                    && directory == "/tmp/p1"
                    && src == "charts/chart.png"
        )
    }));
    assert!(!rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::ReadMarkdownImage { src, .. } if src.contains("example.com")
        )
    }));
    {
        let asset = rt.state.read_images.get(&data_key).expect("data image");
        asset.full.as_ref().expect("full image").wait().unwrap();
        asset.thumb.wait().unwrap();
    }
    rt.update(|s, _| s.notice = None);
    rt.frame(0.0);
    let inline_key = markdown_image_el_key("user-u1", &data_src);
    assert!(
        rt.elements().iter().any(|element| {
            element.key.as_deref() == Some(inline_key.as_str())
                && element.label.as_deref() == Some("Inline pixel")
        }),
        "data URI markdown image renders inline"
    );
    assert!(
        rt.elements().iter().any(|element| {
            element.role == "image" && element.label.as_deref() == Some("Remote diagram")
        }),
        "remote markdown image falls back to alt text"
    );

    rt.click(&inline_key);
    rt.frame(0.0);
    let overlay = rt.state.image_overlay.as_ref().expect("image overlay");
    assert_eq!(overlay.keys, vec![data_key.clone()]);
    assert!(rt.find("image-overlay").is_some());
    key(&mut rt, Key::Escape, Mods::default());
    assert!(rt.state.image_overlay.is_none());

    let png_bytes = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .decode(png_b64)
            .expect("decode test png")
    };
    deliver(
        &mut rt,
        Request::ReadMarkdownImage {
            session_id: "s1".to_owned(),
            directory: "/tmp/p1".to_owned(),
            src: "charts/chart.png".to_owned(),
        },
        Ok(Payload::MarkdownImage {
            session_id: "s1".to_owned(),
            directory: "/tmp/p1".to_owned(),
            src: "charts/chart.png".to_owned(),
            bytes: png_bytes,
        }),
    );
    let file_key = markdown_image_key("/tmp/p1", "charts/chart.png");
    assert!(rt.state.read_images.contains_key(&file_key));
    {
        let asset = rt.state.read_images.get(&file_key).expect("file image");
        asset.full.as_ref().expect("full image").wait().unwrap();
        asset.thumb.wait().unwrap();
    }
    rt.update(|s, _| s.notice = None);
    rt.frame(0.0);
    let file_element_key = markdown_image_el_key("assistant-a1:0", "charts/chart.png");
    assert!(
        rt.elements().iter().any(|element| {
            element.key.as_deref() == Some(file_element_key.as_str())
                && element.label.as_deref() == Some("File chart")
        }),
        "server markdown image renders inline"
    );
}

#[test]
fn headless_markdown_tables_scroll_horizontally_in_both_modes() {
    let _lock = lock();
    let _config = TestConfig::new();
    let table = concat!(
        "| Column one | Column two | Column three | Column four | Column five | Column six | Column seven | Column eight |\n",
        "|---|---|---|---|---|---|---|---|\n",
        "| alpha value | beta value | gamma value | delta value | epsilon value | zeta value | eta value | theta value |\n",
    );
    for mode in [MarkdownMode::Highlight, MarkdownMode::Render] {
        let mut rt = runtime((520.0, 900.0));
        rt.update(|s, _| {
            s.open_session = Some("s1".to_owned());
            s.session = None;
            s.messages.clear();
            s.pending.clear();
            s.settings.markdown = mode;
        });
        deliver(
            &mut rt,
            Request::Session("s1".to_owned()),
            Ok(Payload::Session(Box::new(session("s1", "Tables")))),
        );
        deliver(
            &mut rt,
            Request::Messages("s1".to_owned()),
            Ok(Payload::Messages {
                session_id: "s1".to_owned(),
                messages: vec![user_message("u1", table)],
                next_cursor: None,
            }),
        );
        rt.update(|s, _| s.notice = None);
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }

        let find_table = |rt: &Runtime<State>| {
            rt.elements()
                .into_iter()
                .find(|element| match mode {
                    MarkdownMode::Highlight => element.key.as_deref() == Some("user-u1:0"),
                    MarkdownMode::Render => element.role == "table",
                })
                .unwrap_or_else(|| panic!("{mode:?}: table element is mounted"))
        };
        let table_el = find_table(&rt);
        let scroll = rt
            .elements()
            .into_iter()
            .find(|element| {
                element.scroll_axes == [true, false]
                    && (table_el.path.starts_with(&format!("{}/", element.path))
                        || element.path.starts_with(&format!("{}/", table_el.path)))
            })
            .unwrap_or_else(|| panic!("{mode:?}: table sits in a horizontal scroll viewport"));
        let content = match mode {
            MarkdownMode::Highlight => table_el.clone(),
            MarkdownMode::Render => rt
                .elements()
                .into_iter()
                .find(|element| {
                    element.role == "row"
                        && element.path.starts_with(&format!("{}/", table_el.path))
                })
                .expect("render: table row is mounted"),
        };
        assert!(
            content.rect[2] > scroll.rect[2] + 1.0,
            "{mode:?}: table keeps its natural width instead of squeezing into the bubble: content={:?} viewport={:?}",
            content.rect,
            scroll.rect
        );
        if mode == MarkdownMode::Highlight {
            assert!(!table_el.wrap, "highlighted table must not wrap its rows");
            assert_eq!(
                scroll.key.as_deref(),
                Some("user-u1:0:scroll"),
                "highlighted table scroll viewport is keyed"
            );
        }

        let content_path = content.path.clone();
        let x = scroll.rect[0] + scroll.rect[2] * 0.5;
        let y = scroll.rect[1] + scroll.rect[3] * 0.5;
        let before_x = content.rect[0];
        rt.wheel_xy(x, y, -120.0, 0.0);
        rt.frame(1.0 / 60.0);
        let after = rt
            .elements()
            .into_iter()
            .find(|element| element.path == content_path)
            .expect("table content remains mounted after scrolling");
        assert!(
            after.rect[0] < before_x - 10.0,
            "{mode:?}: horizontal wheel scrolls the table left: before_x={before_x} after={:?}",
            after.rect
        );
        if mode == MarkdownMode::Highlight {
            let (offset_x, _) = rt
                .scroll_offset_f64("user-u1:0:scroll")
                .expect("highlighted table scroll offset");
            assert!(offset_x > 0.0, "highlighted table scrolls horizontally: {offset_x}");
        }
    }
}

#[test]
fn headless_switcher_adds_switches_and_deletes_servers_with_separate_views() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1100.0, 800.0));
    rt.update(|s, _| {
        s.projects = vec![project("pa", "Alpha")];
        s.expanded_projects.insert("pa".to_owned());
        s.open_session = Some("a-session".to_owned());
        s.messages = vec![user_message("m-a", "from alpha")];
        s.composer = TextEdit::new("draft alpha");
    });

    assert!(rt.find("server-switcher").is_some());
    rt.click("server-switcher");
    assert!(rt.state.show_servers);
    assert!(rt.find("servers-overlay").is_some());
    assert!(rt.find("servers-list").is_some());

    rt.click("server-add");
    assert!(rt.state.server_form_open);
    assert!(rt.find("server-host").is_some());
    rt.update(|s, _| {
        s.mobile_host = TextEdit::new("10.0.0.5");
        s.mobile_port = TextEdit::new("4096");
        s.mobile_password = TextEdit::new("");
    });
    rt.click("server-save");
    assert!(!rt.state.show_servers);
    assert_eq!(rt.state.server_entries.len(), 2);
    assert_eq!(rt.state.active_server, 1);
    assert_eq!(rt.state.active_profile().endpoint_label(), "10.0.0.5:4096");
    assert!(rt.state.open_session.is_none());
    assert!(rt.state.messages.is_empty());
    assert!(rt.state.projects.is_empty());
    assert!(rt.state.composer.text.is_empty());

    rt.update(|s, _| {
        s.projects = vec![project("pb", "Beta")];
        s.open_session = Some("b-session".to_owned());
        s.messages = vec![user_message("m-b", "from beta")];
        s.composer = TextEdit::new("draft beta");
    });
    let first_id = rt.state.server_entries[0].profile.id.clone();
    let second_id = rt.state.server_entries[1].profile.id.clone();

    rt.click("server-switcher");
    rt.click(&format!("server-item-{first_id}"));
    assert_eq!(rt.state.active_server, 0);
    assert_eq!(rt.state.open_session.as_deref(), Some("a-session"));
    assert_eq!(rt.state.messages[0].text.as_deref(), Some("from alpha"));
    assert_eq!(rt.state.projects[0].id, "pa");
    assert_eq!(rt.state.composer.text, "draft alpha");

    rt.click("server-switcher");
    rt.click(&format!("server-item-{second_id}"));
    assert_eq!(rt.state.active_server, 1);
    assert_eq!(rt.state.open_session.as_deref(), Some("b-session"));
    assert_eq!(rt.state.messages[0].text.as_deref(), Some("from beta"));
    assert_eq!(rt.state.projects[0].id, "pb");
    assert_eq!(rt.state.composer.text, "draft beta");

    rt.click("server-switcher");
    rt.click(&format!("server-delete-{second_id}"));
    assert_eq!(rt.state.server_entries.len(), 1);
    assert_eq!(rt.state.active_server, 0);
    assert_eq!(rt.state.open_session.as_deref(), Some("a-session"));
    let store = crate::servers::load_store();
    assert_eq!(store.profiles.len(), 1);
    assert_eq!(store.profiles[0].id, first_id);
    assert_eq!(store.active.as_deref(), Some(first_id.as_str()));

    let reloaded = new_desktop_state(
        ServerCredentials::new([ServerOrigin::new(HOST, PORT).expect("origin")], "secret")
            .expect("credentials"),
    );
    assert_eq!(reloaded.server_entries.len(), 2);
    assert_eq!(reloaded.active_profile().id, first_id);
    assert_eq!(reloaded.active_profile().endpoint_label(), "127.0.0.1:4096");
    assert_eq!(reloaded.server_entries[0].profile.id, "local");
}

#[test]
fn headless_inactive_server_results_update_their_saved_view() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1000.0, 700.0));
    rt.update(|s, _| {
        s.mobile_host = TextEdit::new("10.0.0.9");
        s.mobile_port = TextEdit::new("4096");
        s.mobile_password = TextEdit::new("");
        assert!(s.connect_server_form());
    });
    assert_eq!(rt.state.server_entries.len(), 2);
    assert_eq!(rt.state.active_server, 1);
    rt.update(|s, _| assert!(s.switch_server(0)));
    assert_eq!(rt.state.active_server, 0);

    let res_tx = {
        let saved = rt.state.server_entries[1]
            .saved
            .as_ref()
            .expect("inactive server view is saved");
        saved
            .services
            .as_ref()
            .expect("inactive view keeps its channels")
            .res_tx
            .clone()
    };
    res_tx
        .send(Res {
            cmd: Cmd {
                id: 0,
                request: Request::Running,
            },
            result: Ok(Payload::Projects {
                projects: vec![project("remote", "Remote")],
                latest_finished: HashMap::new(),
                session_meta: HashMap::new(),
            }),
        })
        .expect("send background result");
    rt.frame(0.0);
    assert!(
        rt.state.projects.is_empty(),
        "active server view is untouched"
    );
    rt.update(|s, _| assert!(s.switch_server(1)));
    assert_eq!(rt.state.projects.len(), 1);
    assert_eq!(rt.state.projects[0].id, "remote");
}

#[test]
fn headless_pair_selection_uses_theme_accent_highlight() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1000.0, 900.0));
    let credentials = ServerCredentials::single("192.168.1.20", PORT, "secret-password")
        .expect("credentials");
    rt.update(|s, _| {
        s.set_server_credentials(credentials.clone());
        s.show_pair = true;
    });
    rt.frame(0.0);
    rt.frame(0.0);
    let expected = selection_highlight(rt.state.look());
    let (rect, _) = rt.presented("pair-password").expect("password rect");
    let y = rect[1] + rect[3] * 0.5;
    rt.pointer_move(rect[0] + 4.0, y);
    rt.pointer_down(rect[0] + 4.0, y);
    rt.pointer_move(rect[0] + rect[2] - 4.0, y);
    rt.pointer_up(rect[0] + rect[2] - 4.0, y);
    rt.frame(0.0);
    assert!(rt.text_selection().is_some(), "selection active");
    let frame = rt.frame_snapshot(0.0);
    let selections: Vec<_> = frame
        .snapshot
        .commands
        .iter()
        .filter_map(|command| match command {
            rune::PaintCommand::Fill {
                role,
                color,
                key,
                ..
            } if *role == "selection" && key.as_deref() == Some("pair-password") => {
                Some(*color)
            }
            _ => None,
        })
        .collect();
    assert!(!selections.is_empty(), "selection highlight must paint");
    assert_eq!(selections[0], expected);

    let mut worst = (String::new(), f32::MAX);
    for builtin in builtin_themes() {
        for dark in [true, false] {
            let Ok(theme) = builtin_theme(&builtin.id, dark) else {
                continue;
            };
            let look = Look {
                theme,
                styles: Styles::from_settings(&AppSettings::default()),
            };
            let highlight = selection_highlight(look);
            let backdrop = look.theme.t.bg;
            let delta = (highlight.r - backdrop.r).abs()
                + (highlight.g - backdrop.g).abs()
                + (highlight.b - backdrop.b).abs();
            if delta < worst.1 {
                worst = (format!("{} ({dark})", builtin.id), delta);
            }
        }
    }
    assert!(
        worst.1 > 0.05,
        "selection highlight must distinguish from bg: {worst:?}"
    );
}

#[test]
fn headless_messages_load_in_batches_and_reuse_cache() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1000.0, 800.0));
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.messages.clear();
        s.messages_cursor = None;
        s.pending.clear();
    });

    let newest: Vec<SessionMessage> = (51..=100)
        .map(|index| user_message(&format!("m{index}"), "newest"))
        .collect();
    rt.update(|s, _| s.pending.clear());
    deliver(
        &mut rt,
        Request::Messages("s1".to_owned()),
        Ok(Payload::Messages {
            session_id: "s1".to_owned(),
            messages: newest,
            next_cursor: Some("batch-2".to_owned()),
        }),
    );
    assert_eq!(rt.state.messages.len(), 50);
    assert_eq!(rt.state.messages[0].id, "m51");
    assert_eq!(rt.state.messages[49].id, "m100");
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::OlderMessages { session, cursor, .. } if session == "s1" && cursor == "batch-2"
    )));

    let older: Vec<SessionMessage> = (1..=50)
        .map(|index| user_message(&format!("m{index}"), "older"))
        .collect();
    rt.update(|s, _| s.pending.clear());
    deliver(
        &mut rt,
        Request::OlderMessages {
            session: "s1".to_owned(),
            cursor: "batch-2".to_owned(),
            attempt: 0,
        },
        Err("transient transport error".to_owned()),
    );
    assert_eq!(rt.state.messages.len(), 50);
    assert!(rt.state.error.is_none());
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::OlderMessages { session, cursor, attempt: 1 }
            if session == "s1" && cursor == "batch-2"
    )));
    rt.update(|s, _| s.pending.clear());
    deliver(
        &mut rt,
        Request::OlderMessages {
            session: "s1".to_owned(),
            cursor: "batch-2".to_owned(),
            attempt: 1,
        },
        Ok(Payload::Messages {
            session_id: "s1".to_owned(),
            messages: older,
            next_cursor: Some("batch-3".to_owned()),
        }),
    );
    assert_eq!(rt.state.messages.len(), 100);
    assert_eq!(rt.state.messages[0].id, "m1");
    assert_eq!(rt.state.messages[99].id, "m100");
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::OlderMessages { session, cursor, .. } if session == "s1" && cursor == "batch-3"
    )));

    rt.update(|s, _| s.pending.clear());
    deliver(
        &mut rt,
        Request::OlderMessages {
            session: "s1".to_owned(),
            cursor: "batch-3".to_owned(),
            attempt: 0,
        },
        Ok(Payload::Messages {
            session_id: "s1".to_owned(),
            messages: vec![user_message("m0", "oldest")],
            next_cursor: None,
        }),
    );
    assert_eq!(rt.state.messages.len(), 101);
    assert_eq!(rt.state.messages[0].id, "m0");
    assert!(rt.state.messages_cursor.is_none());
    assert!(!rt.state.pending.values().any(|request| matches!(
        request,
        Request::OlderMessages { .. }
    )));

    // A stale continuation for an already-consumed cursor is ignored.
    rt.update(|s, _| s.pending.clear());
    deliver(
        &mut rt,
        Request::OlderMessages {
            session: "s1".to_owned(),
            cursor: "batch-2".to_owned(),
            attempt: 0,
        },
        Ok(Payload::Messages {
            session_id: "s1".to_owned(),
            messages: vec![user_message("stale", "stale")],
            next_cursor: None,
        }),
    );
    assert_eq!(rt.state.messages.len(), 101);
    assert_eq!(rt.state.messages[0].id, "m0");

    // Reopening restores cached messages immediately and merges the refreshed newest page
    // without reloading older batches.
    rt.update(|s, _| open_session(s, "s2".to_owned()));
    assert!(rt.state.messages.is_empty());
    rt.update(|s, _| open_session(s, "s1".to_owned()));
    assert_eq!(rt.state.messages.len(), 101);
    assert_eq!(rt.state.messages[0].id, "m0");
    assert!(rt.state.messages_cursor.is_none());
    let mut refreshed: Vec<SessionMessage> = (53..=100)
        .map(|index| user_message(&format!("m{index}"), "refreshed"))
        .collect();
    refreshed.push(user_message("m101", "brand new"));
    rt.update(|s, _| s.pending.clear());
    deliver(
        &mut rt,
        Request::Messages("s1".to_owned()),
        Ok(Payload::Messages {
            session_id: "s1".to_owned(),
            messages: refreshed,
            next_cursor: Some("server-next".to_owned()),
        }),
    );
    assert_eq!(rt.state.messages.len(), 102);
    assert_eq!(rt.state.messages[0].id, "m0");
    assert_eq!(rt.state.messages[101].id, "m101");
    assert!(rt.state.messages_cursor.is_none());
    assert!(!rt.state.pending.values().any(|request| matches!(
        request,
        Request::OlderMessages { .. }
    )));

    // A message event for an inactive cached session invalidates that cache.
    rt.update(|s, _| open_session(s, "s2".to_owned()));
    deliver_event(
        &mut rt,
        server_event(
            "evt-cache",
            "session.message.content.updated",
            serde_json::json!({
                "sessionID": "s1",
                "messageID": "m101",
                "content": [{ "type": "text", "text": "changed" }]
            }),
        ),
    );
    rt.update(|s, _| open_session(s, "s1".to_owned()));
    assert!(rt.state.messages.is_empty());
}

#[test]
fn headless_local_desktop_project_add_uses_native_folder_picker() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1100.0, 900.0));
    rt.update(|s, _| {
        s.server_entries[0].profile = ServerProfile::new(
            "local",
            "Local",
            [ServerOrigin::new(HOST, PORT).expect("local origin")],
            "headless-test-password",
        )
        .expect("local profile");
        s.pending.clear();
    });

    rt.click("project-add");
    assert!(!rt.state.project_create_open);
    assert!(rt.find("project-create-overlay").is_none());
    assert!(rt.file_dialog().is_some());
    assert_eq!(rt.file_dialog().unwrap().0, rune::FileDialogKind::Folder);

    rt.resolve_file_dialog(Some(PathBuf::from("/tmp/local-project")))
        .expect("resolve local folder picker");
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::CreateProject { directory } if directory == "/tmp/local-project"
    )));
}

#[test]
fn directory_path_helpers_cover_posix_and_windows_roots() {
    assert_eq!(parent_directory("/tmp/p1/alpha"), Some("/tmp/p1".to_owned()));
    assert_eq!(parent_directory("/tmp"), Some("/".to_owned()));
    assert_eq!(parent_directory("/"), None);
    assert_eq!(parent_directory(""), None);
    assert_eq!(
        parent_directory("C:\\Users\\me"),
        Some("C:\\Users".to_owned())
    );
    assert_eq!(
        parent_directory("C:\\Users"),
        Some("C:\\".to_owned())
    );
    assert_eq!(parent_directory("C:\\"), None);
    assert_eq!(join_directory_child("/tmp/p1", "alpha/"), "/tmp/p1/alpha");
    assert_eq!(join_directory_child("/", "tmp/"), "/tmp");
    assert_eq!(
        join_directory_child("C:\\Users", "me\\"),
        "C:\\Users\\me"
    );
    assert_eq!(directory_name("/tmp/p1/alpha/"), "alpha");
    assert_eq!(directory_name("/"), "/");
}

#[test]
fn headless_project_directory_browser_creates_project() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1100.0, 900.0));
    deliver(
        &mut rt,
        Request::Projects,
        Ok(Payload::Projects {
            projects: vec![project("p1", "Alpha")],
            latest_finished: HashMap::new(),
            session_meta: HashMap::new(),
        }),
    );
    rt.update(|s, _| s.pending.clear());

    rt.click("project-add");
    assert!(rt.state.project_create_open);
    assert!(rt.find("project-create-overlay").is_some());
    assert!(rt.find("project-create-path").is_some());
    assert_eq!(rt.state.project_create_path.text, "/tmp/p1");
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::ListDirectory { path } if path == "/tmp/p1"
    )));

    // Only directories are listed, sorted by name; the returned location wins.
    rt.update(|s, _| s.pending.clear());
    deliver(
        &mut rt,
        Request::ListDirectory {
            path: "/tmp/p1".to_owned(),
        },
        Ok(Payload::DirectoryListed {
            path: "/tmp/p1".to_owned(),
            directory: "/tmp/p1".to_owned(),
            entries: vec![
                FileSystemEntry {
                    path: "beta/".to_owned(),
                    kind: FileSystemKind::Directory,
                },
                FileSystemEntry {
                    path: "readme.md".to_owned(),
                    kind: FileSystemKind::File,
                },
                FileSystemEntry {
                    path: "alpha/".to_owned(),
                    kind: FileSystemKind::Directory,
                },
            ],
        }),
    );
    assert_eq!(
        rt.state
            .project_create_entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        ["alpha/", "beta/"]
    );
    assert!(rt.find("project-create-dir-0").is_some());
    assert!(rt.find("project-create-dir-1").is_some());

    // Opening a subdirectory requests its listing; stale results are ignored.
    rt.update(|s, _| s.pending.clear());
    rt.click("project-create-dir-0");
    assert_eq!(rt.state.project_create_path.text, "/tmp/p1/alpha");
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::ListDirectory { path } if path == "/tmp/p1/alpha"
    )));
    rt.update(|s, _| s.pending.clear());
    deliver(
        &mut rt,
        Request::ListDirectory {
            path: "/tmp/p1".to_owned(),
        },
        Ok(Payload::DirectoryListed {
            path: "/tmp/p1".to_owned(),
            directory: "/tmp/p1".to_owned(),
            entries: vec![FileSystemEntry {
                path: "stale/".to_owned(),
                kind: FileSystemKind::Directory,
            }],
        }),
    );
    assert_eq!(rt.state.project_create_entries.len(), 2);
    deliver(
        &mut rt,
        Request::ListDirectory {
            path: "/tmp/p1/alpha".to_owned(),
        },
        Ok(Payload::DirectoryListed {
            path: "/tmp/p1/alpha".to_owned(),
            directory: "/tmp/p1/alpha".to_owned(),
            entries: vec![FileSystemEntry {
                path: "nested/".to_owned(),
                kind: FileSystemKind::Directory,
            }],
        }),
    );
    assert_eq!(rt.state.project_create_browse_path, "/tmp/p1/alpha");
    assert_eq!(
        rt.state
            .project_create_entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        ["nested/"]
    );

    // Typed paths can be navigated directly; failures restore the last valid path.
    rt.update(|s, _| {
        s.project_create_path = TextEdit::new("/srv/missing".to_owned());
    });
    rt.click("project-create-go");
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::ListDirectory { path } if path == "/srv/missing"
    )));
    rt.update(|s, _| s.pending.clear());
    deliver(
        &mut rt,
        Request::ListDirectory {
            path: "/srv/missing".to_owned(),
        },
        Err("location not found: /srv/missing".to_owned()),
    );
    assert_eq!(rt.state.project_create_path.text, "/tmp/p1/alpha");
    assert!(rt.find("project-create-error").is_some());
    assert!(rt.state.project_create_error.is_some());

    // Up walks to the parent and selecting a directory confirms project creation.
    rt.click("project-create-up");
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::ListDirectory { path } if path == "/tmp/p1"
    )));
    rt.update(|s, _| s.pending.clear());
    deliver(
        &mut rt,
        Request::ListDirectory {
            path: "/tmp/p1".to_owned(),
        },
        Ok(Payload::DirectoryListed {
            path: "/tmp/p1".to_owned(),
            directory: "/tmp/p1".to_owned(),
            entries: vec![
                FileSystemEntry {
                    path: "alpha/".to_owned(),
                    kind: FileSystemKind::Directory,
                },
                FileSystemEntry {
                    path: "beta/".to_owned(),
                    kind: FileSystemKind::Directory,
                },
            ],
        }),
    );
    rt.click("project-create-dir-1");
    rt.update(|s, _| s.pending.clear());
    deliver(
        &mut rt,
        Request::ListDirectory {
            path: "/tmp/p1/beta".to_owned(),
        },
        Ok(Payload::DirectoryListed {
            path: "/tmp/p1/beta".to_owned(),
            directory: "/tmp/p1/beta".to_owned(),
            entries: Vec::new(),
        }),
    );
    assert!(rt.find("project-create-empty").is_some());
    rt.click("project-create-confirm");
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::CreateProject { directory } if directory == "/tmp/p1/beta"
    )));

    // Creation failure stays in the dialog and shows the server error.
    rt.update(|s, _| s.pending.clear());
    deliver(
        &mut rt,
        Request::CreateProject {
            directory: "/tmp/p1/beta".to_owned(),
        },
        Err("invalid request: directory is not accessible".to_owned()),
    );
    assert!(rt.state.project_create_open);
    assert_eq!(
        rt.state.project_create_error.as_deref(),
        Some("invalid request: directory is not accessible")
    );
    assert!(
        rt.state
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("Project creation failed"))
    );

    // Success closes the dialog, opens the blank session, and refreshes projects.
    rt.click("project-create-confirm");
    let mut created = session("s-new", "");
    created.project_id = "p2".to_owned();
    created.location.directory = "/tmp/p1/beta".to_owned();
    deliver(
        &mut rt,
        Request::CreateProject {
            directory: "/tmp/p1/beta".to_owned(),
        },
        Ok(Payload::ProjectCreated(Box::new(created))),
    );
    assert!(!rt.state.project_create_open);
    assert!(rt.find("project-create-overlay").is_none());
    assert_eq!(rt.state.open_session.as_deref(), Some("s-new"));
    assert!(
        rt.state
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("Project ready"))
    );
    assert!(
        rt.state
            .pending
            .values()
            .any(|request| matches!(request, Request::Projects))
    );
}

#[test]
fn headless_code_execution_extracts_and_highlights_code() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut tool = part(ContentKind::Tool, Some("tool output"));
    tool.extra
        .insert("name".to_owned(), Value::String("execute".to_owned()));
    tool.extra.insert(
        "state".to_owned(),
        serde_json::json!({
            "status": "completed",
            "input": {
                "language": "rust",
                "code": "fn main() {\n    println!(\"hi\");\n}",
                "timeout": 30
            },
            "content": [{"type": "text", "text": "hi\n"}],
            "metadata": {"executor": "sandbox"}
        }),
    );

    assert_eq!(tool_label(&tool), "execute · rust · fn main() {");
    let body = tool_markdown(&tool);
    assert!(
        body.contains("**Code**\n\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```"),
        "code property becomes a highlighted rust fence: {body}"
    );
    assert!(!body.contains("\"code\""), "raw code JSON is omitted: {body}");
    assert!(body.contains("**Input**"), "extra input fields remain: {body}");
    assert!(body.contains("\"timeout\": 30"), "extra args shown: {body}");
    assert!(body.contains("**Output**"), "output is labelled: {body}");
    assert!(body.contains("**Metadata**"), "metadata is preserved: {body}");
    assert!(body.contains("sandbox"), "metadata value shown: {body}");

    let mut python = part(ContentKind::Tool, Some("hello\n"));
    python
        .extra
        .insert("name".to_owned(), Value::String("run_python".to_owned()));
    python.extra.insert(
        "state".to_owned(),
        serde_json::json!({
            "status": "completed",
            "input": {"code": "print('hello')"}
        }),
    );
    assert!(
        tool_markdown(&python).contains("```python\nprint('hello')\n```"),
        "language is inferred from the tool name"
    );

    let mut script = part(ContentKind::Tool, Some("hi\n"));
    script
        .extra
        .insert("name".to_owned(), Value::String("code".to_owned()));
    script.extra.insert(
        "state".to_owned(),
        serde_json::json!({
            "status": "completed",
            "input": {"code": "#!/usr/bin/env bash\necho hi"}
        }),
    );
    assert!(
        tool_markdown(&script).contains("```bash\n#!/usr/bin/env bash\necho hi\n```"),
        "language falls back to the shebang"
    );

    let mut js = part(ContentKind::Tool, Some("1"));
    js.extra
        .insert("name".to_owned(), Value::String("execute".to_owned()));
    js.extra.insert(
        "state".to_owned(),
        serde_json::json!({
            "status": "completed",
            "input": {"code": "const answer = 42;"}
        }),
    );
    assert_eq!(tool_label(&js), "execute · javascript · const answer = 42;");
    assert!(
        tool_markdown(&js).contains("```javascript\nconst answer = 42;\n```"),
        "execute tool calls default to javascript highlighting"
    );

    let mut rt = runtime((900.0, 1400.0));
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Code execution"));
        s.messages = vec![assistant_message("a1", vec![tool.clone()])];
        s.open_blocks.insert("a1:0".to_owned());
        s.focused_target = None;
        s.inspect_target = None;
        s.pending.clear();
    });
    for _ in 0..3 {
        rt.frame(0.0);
    }
    let rendered = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some("md-a1:0"))
        .and_then(|element| element.text)
        .expect("expanded code execution body");
    assert!(rendered.contains("fn main()"));
    assert!(rendered.contains("println!"));
    assert!(!rendered.contains("\"code\""));
}


#[test]
fn headless_command_palette_lists_actions_navigates_and_executes() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1000.0, 900.0));
    seed_conversation(&mut rt);
    rt.update(|s, _| s.pending.clear());

    // Ctrl+P opens the palette focused on its search bar with every action listed.
    ctrl(&mut rt, Key::Command('p'));
    assert!(rt.state.command_palette_open);
    assert!(rt.find("command-palette").is_some());
    assert!(rt.find("command-palette-search").is_some());
    assert_eq!(rt.state.command_palette_selected, 0);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("command-palette-search")
    );
    assert!(rt.find(&format!("command-palette-item-{}", ShortcutAction::COUNT - 1)).is_some());

    // Arrow keys traverse the list while the search bar keeps focus.
    key(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.command_palette_selected, 1);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("command-palette-search")
    );
    key(&mut rt, Key::Up, Mods::default());
    assert_eq!(rt.state.command_palette_selected, 0);

    // Hovering with the mouse selects the hovered action without stealing search focus.
    let (item_rect, _) = rt
        .presented("command-palette-item-2")
        .expect("palette item 2");
    rt.pointer_move(item_rect[0] + 4.0, item_rect[1] + item_rect[3] * 0.5);
    rt.frame(0.0);
    assert_eq!(rt.state.command_palette_selected, 2);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("command-palette-search")
    );

    // Enter executes the selected action and closes the palette.
    key(&mut rt, Key::Up, Mods::default());
    key(&mut rt, Key::Enter, Mods::default());
    assert!(!rt.state.command_palette_open);
    assert_eq!(rt.state.focused_target.as_deref(), Some("a2:0"));

    // Clicking an item also executes it.
    ctrl(&mut rt, Key::Command('p'));
    rt.click("command-palette-item-2");
    rt.frame(0.0);
    assert!(!rt.state.command_palette_open);
    assert_eq!(focused_key(&rt).as_deref(), Some("composer"));

    // Typing fuzzy-filters the actions and resets selection to the best match.
    ctrl(&mut rt, Key::Command('p'));
    key(&mut rt, Key::Down, Mods::default());
    paste_text(&mut rt, "rnms");
    assert_eq!(rt.state.command_palette_search.text, "rnms");
    assert_eq!(rt.state.command_palette_selected, 0);
    let matches = command_palette_matches("rnms");
    assert_eq!(matches.first().copied(), Some(ShortcutAction::RenameSession));
    assert!(rt.find("command-palette-item-0").is_some());
    key(&mut rt, Key::Enter, Mods::default());
    assert!(!rt.state.command_palette_open);
    assert!(rt.state.rename_open);

    // Reopening starts with a fresh query; no matches leaves the palette open until Escape.
    key(&mut rt, Key::Escape, Mods::default());
    ctrl(&mut rt, Key::Command('p'));
    assert!(rt.state.command_palette_search.text.is_empty());
    paste_text(&mut rt, "zzzz");
    assert!(command_palette_matches("zzzz").is_empty());
    assert!(rt.find("command-palette-item-0").is_none());
    key(&mut rt, Key::Enter, Mods::default());
    assert!(rt.state.command_palette_open);
    key(&mut rt, Key::Escape, Mods::default());
    assert!(!rt.state.command_palette_open);
    assert!(rt.find("command-palette").is_none());

    // Escape dismisses without running anything.
    ctrl(&mut rt, Key::Command('p'));
    key(&mut rt, Key::Escape, Mods::default());
    assert!(!rt.state.command_palette_open);
    assert!(rt.find("command-palette").is_none());
}
#[test]
fn headless_feature_panels_render_and_fold_queue_prompts() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1200.0, 1000.0));
    let long_prompt = (0..30)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Feature chat"));
        s.messages.clear();
        s.pending.clear();
        s.messages.push(user_message("u1", &long_prompt));
        features::handle_forms(
            s,
            "s1".to_owned(),
            vec![FormInfo {
                id: "f1".to_owned(),
                session_id: "s1".to_owned(),
                title: "Choose options".to_owned(),
                metadata: Value::Null,
                fields: vec![
                    opencode_sdk::FormField {
                        key: "name".to_owned(),
                        kind: "string".to_owned(),
                        title: Some("Name".to_owned()),
                        description: None,
                        required: Some(true),
                        hidden: None,
                        options: Vec::new(),
                        custom: None,
                        default: Value::String("Ada".to_owned()),
                        placeholder: None,
                        url: None,
                        when: Vec::new(),
                        format: None,
                        min_length: None,
                        max_length: None,
                        pattern: None,
                        minimum: None,
                        maximum: None,
                        min_items: None,
                        max_items: None,
                    },
                    opencode_sdk::FormField {
                        key: "confirm".to_owned(),
                        kind: "boolean".to_owned(),
                        title: Some("Confirm".to_owned()),
                        description: None,
                        required: Some(false),
                        hidden: None,
                        options: Vec::new(),
                        custom: None,
                        default: Value::Bool(true),
                        placeholder: None,
                        url: None,
                        when: Vec::new(),
                        format: None,
                        min_length: None,
                        max_length: None,
                        pattern: None,
                        minimum: None,
                        maximum: None,
                        min_items: None,
                        max_items: None,
                    },
                ],
            }],
        );
        s.features.permissions.push(PermissionRequest {
            id: "p1".to_owned(),
            session_id: "s1".to_owned(),
            action: "shell".to_owned(),
            resources: vec!["ls -la".to_owned()],
            save: vec!["shell".to_owned()],
            metadata: serde_json::json!({"command": "ls -la"}),
            source: Value::Null,
            message: Some("Run command?".to_owned()),
        });
        s.features.inbox.push(InboxItem {
            id: "i1".to_owned(),
            session_id: "s1".to_owned(),
            time: opencode_sdk::InboxTime { created: 0.0 },
            kind: "user".to_owned(),
            payload: serde_json::json!({"text": "queued prompt"}),
            delivery: Some(opencode_sdk::InboxDelivery::Queue),
        });
    });
    rt.frame(0.0);
    assert!(rt.find("prompt-fold-u1").is_some(), "long prompt folds");
    alt(&mut rt, 'c');
    alt(&mut rt, 'x');
    assert!(rt.state.features.expanded_prompts.contains("u1"));
    rt.frame(0.0);
    assert!(rt.find("inbox-item-i1").is_some(), "queued prompt strip renders");
    assert!(rt.find("permission-p1").is_some(), "permission card renders");
    assert!(rt.find("form-f1").is_some(), "form card renders");
    rt.update(|s, _| {
        features::restore_prompt_payload(
            s,
            &serde_json::json!({
                "text": "edit @a.txt now",
                "files": [{
                    "uri": "file://a.txt",
                    "name": "a.txt",
                    "mention": { "start": 5, "end": 11, "text": "@a.txt" }
                }]
            }),
        );
    });
    assert_eq!(rt.state.composer.text, "edit @a.txt now");
    assert_eq!(rt.state.composer_mentions.len(), 1, "queued mention restored");
    assert_eq!(rt.state.composer_mentions[0].start, 5);
    rt.update(|s, _| {
        s.composer = TextEdit::default();
        s.composer_mentions.clear();
    });

    rt.update(|s, _| {
        s.features.side_panel = features::SidePanel::Files;
        s.features.files.open = true;
        s.features.files.directory = Some("/tmp/p1".to_owned());
        s.features.files.entries.insert(
            String::new(),
            vec![FileSystemEntry {
                path: "a.txt".to_owned(),
                kind: FileSystemKind::File,
            }],
        );
    });
    rt.frame(0.0);
    assert!(rt.find("files-entry-a.txt").is_some(), "file tree renders");
    rt.update(|s, _| {
        s.features.files.selected = Some("a.txt".to_owned());
        files::handle_file(
            s,
            "/tmp/p1".to_owned(),
            "a.txt".to_owned(),
            b"hello file".to_vec(),
        );
    });
    rt.frame(0.0);
    assert!(rt.find("files-viewer-text").is_some(), "file viewer renders");

    rt.update(|s, _| {
        review::open_review_panel(s);
        s.features.review.mode = review::ReviewMode::Turn;
        review::handle_session_diff(
            s,
            "s1".to_owned(),
            vec![FileDiffInfo {
                file: "a.txt".to_owned(),
                patch: "@@ -1,1 +1,2 @@\n hello\n+world".to_owned(),
                additions: 1,
                deletions: 0,
                status: "modified".to_owned(),
                more: None,
            }],
        );
        s.features.review.selected = Some("a.txt".to_owned());
    });
    rt.frame(0.0);
    assert!(rt.find("review-file-a.txt").is_some(), "review file renders");
    assert!(rt.find("review-line-a.txt-0").is_some(), "diff lines render");

    rt.update(|s, tx| search::open_search(s, tx));
    deliver(
        &mut rt,
        Request::SearchSessions,
        Ok(Payload::SearchSessions(vec![session("s1", "Feature chat")])),
    );
    rt.frame(0.0);
    assert!(rt.find("unified-search-input").is_some(), "unified search opens");
    assert!(rt.find("unified-search-result-0").is_some(), "session result renders");

    rt.update(|s, _| {
        search::close_search(s);
        open_session(s, "s2".to_owned());
    });
    rt.frame(0.0);
    assert!(rt.find("tab-session:s2").is_some(), "tabs bar renders opened tab");
}

#[test]
fn headless_inbox_restore_decodes_server_payload_files_mentions_and_delivery() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1200.0, 900.0));
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        features::restore_prompt_payload(
            s,
            &serde_json::json!({
                "text": "inspect @a.txt",
                "files": [
                    {
                        "data": "aGVsbG8=",
                        "mime": "image/png",
                        "source": { "type": "uri", "uri": "file:///tmp/pic.png" },
                        "name": "pic.png"
                    },
                    {
                        "data": "aGVsbG8=",
                        "mime": "image/png",
                        "source": { "type": "inline" }
                    },
                    {
                        "data": "",
                        "mime": "text/plain",
                        "source": { "type": "uri", "uri": "file:///tmp/a.txt" },
                        "name": "a.txt",
                        "mention": { "start": 8, "end": 14, "text": "@a.txt" }
                    }
                ],
                "agents": [
                    { "name": "plan", "mention": { "start": 0, "end": 1, "text": "@p" } }
                ],
                "skills": [
                    { "id": "sk1", "name": "Review", "mention": { "start": 1, "end": 2, "text": "@s" } }
                ]
            }),
        );
    });
    assert_eq!(rt.state.composer.text, "inspect @a.txt");
    assert!(rt.state.composer_mentions.iter().any(|mention| {
        matches!(
            &mention.kind,
            ComposerMentionKind::File { uri, name }
                if uri == "file:///tmp/a.txt" && name == "a.txt"
        )
    }));
    assert!(rt.state.composer_mentions.iter().any(|mention| {
        matches!(&mention.kind, ComposerMentionKind::Agent { name } if name == "plan")
    }));
    assert!(rt.state.composer_mentions.iter().any(|mention| {
        matches!(&mention.kind, ComposerMentionKind::Skill { id } if id == "sk1")
    }));
    assert_eq!(rt.state.composer_files.len(), 2);
    assert!(rt.state.composer_files.iter().any(|attachment| {
        attachment.file.uri == "data:image/png;base64,aGVsbG8=" && attachment.is_image
    }));
    assert!(rt.state.composer_files.iter().any(|attachment| {
        attachment.file.uri == "file:///tmp/pic.png"
            && attachment.is_image
            && attachment.file.name.as_deref() == Some("pic.png")
    }));
}

#[test]
fn headless_form_answers_omit_optional_empties_and_validate_constraints() {
    fn field(key: &str, kind: &str) -> opencode_sdk::FormField {
        opencode_sdk::FormField {
            key: key.to_owned(),
            kind: kind.to_owned(),
            title: Some(key.to_owned()),
            description: None,
            required: None,
            hidden: None,
            options: Vec::new(),
            custom: None,
            default: Value::Null,
            placeholder: None,
            url: None,
            when: Vec::new(),
            format: None,
            min_length: None,
            max_length: None,
            pattern: None,
            minimum: None,
            maximum: None,
            min_items: None,
            max_items: None,
        }
    }
    let mut req = field("req", "string");
    req.required = Some(true);
    req.pattern = Some("^[a-z]+$".to_owned());
    let mut count = field("count", "number");
    count.minimum = Some(serde_json::json!(1.0));
    let mut opt_bool = field("optbool", "boolean");
    opt_bool.required = Some(false);
    let form = FormInfo {
        id: "f1".to_owned(),
        session_id: "s1".to_owned(),
        title: "Form".to_owned(),
        metadata: Value::Null,
        fields: vec![
            req.clone(),
            field("opt", "string"),
            opt_bool,
            field("optsel", "multiselect"),
            count,
        ],
    };
    let mut draft = features::FormDraft::default();
    draft.texts.insert("req".to_owned(), TextEdit::new("abc"));
    draft.texts.insert("opt".to_owned(), TextEdit::new(""));
    draft.bools.insert("optbool".to_owned(), None);
    draft.selections.insert("optsel".to_owned(), Vec::new());
    draft.texts.insert("count".to_owned(), TextEdit::new("2"));
    let answer = features::build_form_answer(&form, &draft).expect("valid answer");
    assert_eq!(answer.get("req"), Some(&Value::String("abc".to_owned())));
    assert_eq!(answer.get("count"), Some(&serde_json::json!(2.0)));
    assert!(!answer.contains_key("opt"));
    assert!(!answer.contains_key("optbool"));
    assert!(!answer.contains_key("optsel"));

    draft.bools.insert("optbool".to_owned(), Some(false));
    let answer = features::build_form_answer(&form, &draft).expect("explicit false");
    assert_eq!(answer.get("optbool"), Some(&Value::Bool(false)));

    draft.texts.insert("req".to_owned(), TextEdit::new("ABC"));
    assert!(features::build_form_answer(&form, &draft).is_err());
    draft.texts.insert("req".to_owned(), TextEdit::new("abc"));
    draft.texts.insert("count".to_owned(), TextEdit::new("0"));
    assert!(features::build_form_answer(&form, &draft).is_err());
    draft.texts.insert("count".to_owned(), TextEdit::new("2"));
    draft.texts.remove("req");
    assert!(features::build_form_answer(&form, &draft).is_err());

    let mut required_bool = field("yes", "boolean");
    required_bool.required = Some(true);
    let bool_form = FormInfo {
        id: "f2".to_owned(),
        session_id: "s1".to_owned(),
        title: "Bool".to_owned(),
        metadata: Value::Null,
        fields: vec![required_bool],
    };
    assert!(features::build_form_answer(&bool_form, &features::FormDraft::default()).is_err());

    let mut email = field("email", "string");
    email.format = Some("email".to_owned());
    let email_form = FormInfo {
        id: "f3".to_owned(),
        session_id: "s1".to_owned(),
        title: "Email".to_owned(),
        metadata: Value::Null,
        fields: vec![email],
    };
    let mut email_draft = features::FormDraft::default();
    email_draft.texts.insert("email".to_owned(), TextEdit::new("not-an-email"));
    assert!(features::build_form_answer(&email_form, &email_draft).is_err());
    email_draft.texts.insert("email".to_owned(), TextEdit::new("a@b.co"));
    assert!(features::build_form_answer(&email_form, &email_draft).is_ok());
}

#[test]
fn headless_permission_always_hidden_when_save_empty() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1200.0, 900.0));
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Permission chat"));
        s.messages.clear();
        s.pending.clear();
        s.features.permissions = vec![
            PermissionRequest {
                id: "p1".to_owned(),
                session_id: "s1".to_owned(),
                action: "shell".to_owned(),
                resources: vec!["ls".to_owned()],
                save: Vec::new(),
                metadata: serde_json::json!({"command": "ls"}),
                source: Value::Null,
                message: None,
            },
            PermissionRequest {
                id: "p2".to_owned(),
                session_id: "s1".to_owned(),
                action: "shell".to_owned(),
                resources: vec!["ls".to_owned()],
                save: vec!["shell".to_owned()],
                metadata: serde_json::json!({"command": "ls"}),
                source: Value::Null,
                message: None,
            },
        ];
    });
    rt.frame(0.0);
    assert!(rt.find("permission-once-p1").is_some());
    assert!(rt.find("permission-always-p1").is_none());
    assert!(rt.find("permission-queue-count-p1").is_some());
    assert!(rt.find("permission-once-p2").is_none());
    rt.update(|s, _| {
        s.features.permissions.retain(|request| request.id != "p1");
    });
    rt.frame(0.0);
    assert!(rt.find("permission-once-p2").is_some());
    assert!(rt.find("permission-always-p2").is_some());
}

#[test]
fn headless_search_archived_restores_and_project_filter_narrows_sessions() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1200.0, 900.0));
    let mut archived = session("s_arch", "Archived chat");
    archived.time.archived = Some(1.0);
    let mut other = session("s2", "Beta chat");
    other.project_id = "p2".to_owned();
    other.location.directory = "/tmp/p2".to_owned();
    rt.update(|s, _| {
        s.features.search.sessions = vec![session("s1", "Alpha chat"), archived.clone(), other.clone()];
        s.features.search.open = true;
        s.features.search.scope = search::SearchScope::Archived;
        s.pending.clear();
    });
    rt.frame(0.0);
    assert!(rt.find("unified-search-result-0").is_some());
    rt.click("unified-search-result-0");
    rt.frame(0.0);
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::SetSessionArchived { session, archived: false } if session == "s_arch"
    )));

    rt.update(|s, _| {
        s.features.search.open = true;
        s.features.search.scope = search::SearchScope::Sessions;
        s.features.search.project_filter = Some("p2".to_owned());
        s.features.search.selected = 0;
        s.pending.clear();
    });
    rt.frame(0.0);
    rt.click("unified-search-result-0");
    rt.frame(0.0);
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::Session(session) if session == "s2"
    )));
}

#[test]
fn headless_quote_cards_preserve_source_comments_and_render_sent_cards() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1200.0, 1200.0));
    seed_conversation(&mut rt);
    rt.update(|s, _| {
        s.composer = TextEdit::new("please fix");
        s.features.comments.clear();
        let mut quote = crate::quote::PendingComment::quote(
            "fn x() {}",
            Some(serde_json::json!({
                "label": "src.rs",
                "icon": "file",
                "subject": "src.rs"
            })),
        );
        quote.comment = TextEdit::new("rename this");
        s.features.comments.push(quote);
    });
    rt.frame(0.0);
    assert!(rt.find("composer-quote-0").is_some());
    assert!(rt.find("composer-quote-comment-0").is_some());
    ctrl(&mut rt, Key::Enter);
    let sent = rt
        .state
        .pending
        .values()
        .find_map(|request| match request {
            Request::Prompt { session, input } if session == "s1" => Some(input.clone()),
            _ => None,
        })
        .expect("prompt queued");
    let metadata = sent.metadata.clone().expect("quote metadata");
    assert_eq!(metadata["displayText"], "please fix");
    assert_eq!(metadata["comments"][0]["type"], "quote");
    assert_eq!(metadata["comments"][0]["source"]["label"], "src.rs");
    assert_eq!(
        sent.text,
        "From src.rs:\n> fn x() {}\n\nrename this\n\nplease fix"
    );
    assert!(rt.state.features.comments.is_empty());

    let mut bubble = user_message("u2", &sent.text);
    bubble.extra.insert("metadata".to_owned(), metadata);
    rt.update(|s, _| {
        s.messages = vec![bubble];
        s.pending.clear();
    });
    rt.frame(0.0);
    assert!(rt.find("sent-comment-0").is_some());
    assert!(rt.find("sent-quote-text-0").is_some());
    assert!(rt.find("sent-quote-comment-0").is_some());

    // A file comment from the review panel becomes a structured metadata comment.
    rt.update(|s, _| {
        crate::quote_file_comment(s, "a.rs", 3, "new", "explain this");
    });
    assert!(matches!(
        &rt.state.features.comments[0].kind,
        crate::quote::PendingKind::File { path, lines: Some((3, 3)), .. } if path == "a.rs"
    ));
}

#[test]
fn headless_quote_clamps_long_selections() {
    let long = "x".repeat(quote::MAX_LEN + 50);
    let (clamped, truncated) = quote::clamp_selection(&long);
    assert!(truncated);
    assert_eq!(clamped.chars().count(), quote::MAX_LEN);
    let comment = quote::PendingComment::quote(clamped, None);
    assert_eq!(comment.json()["text"].as_str().unwrap().chars().count(), quote::MAX_LEN);
}

#[test]
fn headless_queue_edit_stash_escape_and_failed_send_outbox_retry() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1200.0, 1000.0));
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Queue chat"));
        s.messages.clear();
        s.pending.clear();
        s.features.inbox = vec![InboxItem {
            id: "i1".to_owned(),
            session_id: "s1".to_owned(),
            time: opencode_sdk::InboxTime { created: 0.0 },
            kind: "user".to_owned(),
            payload: serde_json::json!({"text": "queued prompt"}),
            delivery: Some(InboxDelivery::Queue),
        }];
        s.composer = TextEdit::new("current draft");
    });
    rt.frame(0.0);
    rt.click("inbox-edit-i1");
    rt.frame(0.0);
    assert_eq!(rt.state.composer.text, "queued prompt");
    assert!(rt.find("inbox-edit-banner").is_some());
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::CancelInboxItem { session, item } if session == "s1" && item == "i1"
    )));
    key(&mut rt, Key::Escape, Mods::default());
    assert_eq!(rt.state.composer.text, "current draft");
    assert!(rt.state.features.inbox_edit.is_none());
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::Prompt { session, input }
            if session == "s1"
                && input.text == "queued prompt"
                && input.delivery == Some(InboxDelivery::Queue)
    )));

    rt.update(|s, _| {
        s.composer = TextEdit::new("will fail");
        s.pending.clear();
    });
    rt.frame(0.0);
    ctrl(&mut rt, Key::Enter);
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::Prompt { input, .. } if input.text == "will fail"
    )));
    deliver(
        &mut rt,
        Request::Prompt {
            session: "s1".to_owned(),
            input: SessionPromptInput {
                text: "will fail".to_owned(),
                metadata: None,
                ..Default::default()
            },
        },
        Err("network down".to_owned()),
    );
    assert_eq!(rt.state.features.outbox.len(), 1);
    assert!(rt.find("outbox-item-0").is_some());
    rt.click("outbox-retry-0");
    rt.frame(0.0);
    assert!(rt.state.features.outbox.is_empty());
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::Prompt { input, .. } if input.text == "will fail"
    )));
}

#[test]
fn headless_files_filter_markdown_csv_tabs_and_pdf_pages() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1300.0, 1100.0));
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Files chat"));
        s.pending.clear();
        s.features.files.open = true;
        s.features.side_panel = features::SidePanel::Files;
        s.features.files.directory = Some("/tmp/p1".to_owned());
        s.features.files.entries.insert(
            String::new(),
            vec![
                FileSystemEntry { path: "a.txt".to_owned(), kind: FileSystemKind::File },
                FileSystemEntry { path: "b.md".to_owned(), kind: FileSystemKind::File },
                FileSystemEntry { path: "data.csv".to_owned(), kind: FileSystemKind::File },
            ],
        );
    });
    rt.frame(0.0);
    assert!(rt.find("files-search-input").is_some());
    assert!(rt.find("files-entry-a.txt").is_some());
    rt.update(|s, _| {
        s.features.files.search = TextEdit::new("b.md");
    });
    rt.frame(0.0);
    assert!(rt.find("files-entry-b.md").is_some());
    assert!(rt.find("files-entry-a.txt").is_none());
    rt.update(|s, _| {
        s.features.files.search = TextEdit::default();
    });

    rt.update(|s, _| files::request_file(s, "/tmp/p1", "b.md"));
    deliver(
        &mut rt,
        Request::FsRead { directory: "/tmp/p1".to_owned(), path: "b.md".to_owned() },
        Ok(Payload::FsFile {
            directory: "/tmp/p1".to_owned(),
            path: "b.md".to_owned(),
            bytes: b"# Hello\n\nworld".to_vec(),
        }),
    );
    rt.frame(0.0);
    assert!(rt.find("files-md-preview-btn").is_some());
    assert!(rt.find("files-markdown-preview").is_some());
    assert!(rt.find("files-tab-b.md").is_some());
    rt.click("files-md-source-btn");
    rt.frame(0.0);
    assert!(rt.find("files-viewer-text").is_some());

    rt.update(|s, _| files::request_file(s, "/tmp/p1", "data.csv"));
    deliver(
        &mut rt,
        Request::FsRead { directory: "/tmp/p1".to_owned(), path: "data.csv".to_owned() },
        Ok(Payload::FsFile {
            directory: "/tmp/p1".to_owned(),
            path: "data.csv".to_owned(),
            bytes: b"name,age\nAda,36\n".to_vec(),
        }),
    );
    rt.frame(0.0);
    assert!(rt.find("files-csv-table").is_some());
    assert!(rt.find("files-csv-cell-0-0").is_some());
    rt.click("files-csv-source-btn");
    rt.frame(0.0);
    assert!(rt.find("files-viewer-text").is_some());
    rt.click("files-tab-close-b.md");
    rt.frame(0.0);
    assert!(rt.find("files-tab-b.md").is_none());

    let pdf = b"%PDF-1.4\n/Type /Page\n/Type /Page\n".to_vec();
    rt.update(|s, _| files::request_file(s, "/tmp/p1", "doc.pdf"));
    deliver(
        &mut rt,
        Request::FsRead { directory: "/tmp/p1".to_owned(), path: "doc.pdf".to_owned() },
        Ok(Payload::FsFile {
            directory: "/tmp/p1".to_owned(),
            path: "doc.pdf".to_owned(),
            bytes: pdf,
        }),
    );
    rt.frame(0.0);
    assert!(rt.find("files-pdf-controls").is_some());
    assert!(rt.find("files-pdf-page-label").is_some());
    rt.click("files-pdf-next");
    rt.frame(0.0);
    assert_eq!(rt.state.features.files.pdf_page, 2);
}

#[test]
fn headless_review_modes_split_folders_and_comment_metadata() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1300.0, 1100.0));
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Review chat"));
        s.pending.clear();
        s.features.review.open = true;
        s.features.side_panel = features::SidePanel::Review;
        s.features.review.mode = review::ReviewMode::Turn;
        s.features.review.split = false;
        s.features.review.selected = Some("src/a.rs".to_owned());
        s.features.review.files = vec![
            FileDiffInfo {
                file: "src/a.rs".to_owned(),
                patch: "@@ -1,2 +1,3 @@\n keep\n-old\n+new\n+extra".to_owned(),
                additions: 2,
                deletions: 1,
                status: "modified".to_owned(),
                more: None,
            },
            FileDiffInfo {
                file: "docs/b.md".to_owned(),
                patch: "@@ -1 +1 @@\n-a\n+b".to_owned(),
                additions: 1,
                deletions: 1,
                status: "modified".to_owned(),
                more: None,
            },
        ];
    });
    rt.frame(0.0);
    assert!(rt.find("review-mode-turn").is_some());
    assert!(rt.find("review-mode-git").is_some());
    assert!(rt.find("review-mode-branch").is_some());
    assert!(rt.find("review-mode-committed").is_none());
    assert!(rt.find("review-folder-src").is_some());
    assert!(rt.find("review-folder-docs").is_some());
    rt.click("review-layout-split");
    rt.frame(0.0);
    assert!(rt.find("review-split-line-src/a.rs-old-1").is_some());
    rt.click("review-layout-unified");
    rt.frame(0.0);
    assert!(rt.find("review-line-src/a.rs-0").is_some());

    rt.update(|s, _| {
        s.features.review.comments.push(review::ReviewComment {
            file: "src/a.rs".to_owned(),
            line: 2,
            side: "new".to_owned(),
            text: "explain".to_owned(),
        });
        s.composer = TextEdit::new("please address");
    });
    rt.frame(0.0);
    rt.click("review-comments-quote-all");
    rt.frame(0.0);
    assert!(rt.state.features.review.comments.is_empty());
    assert!(matches!(
        &rt.state.features.comments.last().unwrap().kind,
        quote::PendingKind::File { path, .. } if path == "src/a.rs"
    ));
    ctrl(&mut rt, Key::Enter);
    let sent = rt
        .state
        .pending
        .values()
        .find_map(|request| match request {
            Request::Prompt { session, input } if session == "s1" => Some(input.clone()),
            _ => None,
        })
        .expect("prompt queued");
    let metadata = sent.metadata.expect("file comment metadata");
    assert_eq!(metadata["comments"][0]["path"], "src/a.rs");
    assert_eq!(metadata["comments"][0]["selection"]["startLine"], 2);
    assert!(sent.text.contains("The user made the following comment regarding line 2 (new) in src/a.rs: explain"));
}

#[test]
fn headless_search_transcript_files_settings_and_tab_scopes() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1200.0, 1000.0));
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Search chat"));
        s.messages = vec![user_message("u1", "needle in transcript")];
        s.pending.clear();
    });
    rt.frame(0.0);
    rt.update(|s, tx| search::open_search(s, tx));
    rt.update(|s, _| {
        s.features.search.query = TextEdit::new("needle");
    });
    rt.frame(0.0);
    assert!(rt.find("unified-search-result-0").is_some());
    rt.click("unified-search-result-0");
    rt.frame(0.0);
    assert_eq!(rt.state.focused_target.as_deref(), Some("user-u1"));
    assert!(!rt.state.features.search.open);

    rt.update(|s, tx| search::open_search(s, tx));
    rt.frame(0.0);
    key(&mut rt, Key::Tab, Mods::default());
    assert_eq!(rt.state.features.search.scope, search::SearchScope::Sessions);

    rt.update(|s, _| {
        s.features.search.open = true;
        s.features.search.query = TextEdit::new("csv");
        s.features.search.scope = search::SearchScope::Files;
        s.features.search.files.clear();
        s.features.search.files_query.clear();
        search::request_files(s);
    });
    assert!(rt.state.pending.values().any(|request| matches!(
        request,
        Request::FindFiles { query, .. } if query == "csv"
    )));
    deliver(
        &mut rt,
        Request::FindFiles {
            directory: Some("/tmp/p1".to_owned()),
            query: "csv".to_owned(),
        },
        Ok(Payload::FilesFound {
            query: "csv".to_owned(),
            entries: vec![FileSystemEntry {
                path: "data.csv".to_owned(),
                kind: FileSystemKind::File,
            }],
        }),
    );
    rt.frame(0.0);
    assert!(rt.find("unified-search-result-0").is_some());
    rt.click("unified-search-result-0");
    rt.frame(0.0);
    assert!(rt.state.features.files.open);
    assert_eq!(rt.state.features.files.selected.as_deref(), Some("data.csv"));

    rt.update(|s, tx| search::open_search(s, tx));
    rt.update(|s, _| {
        s.features.search.query = TextEdit::new("appearance");
        s.features.search.scope = search::SearchScope::All;
    });
    rt.frame(0.0);
    assert!(rt.find("unified-search-result-0").is_some(), "settings result rendered");
    rt.click("unified-search-result-0");
    rt.frame(0.0);
    assert!(rt.state.show_settings, "settings opened");
}

#[test]
fn headless_tabs_persist_sections_pin_groups_and_hide_until_reply() {
    let _lock = lock();
    let config = TestConfig::new();
    let mut rt = runtime((1200.0, 900.0));
    rt.update(|s, _| {
        s.projects = vec![project("p1", "Project One")];
        s.session_meta.insert(
            "s1".to_owned(),
            SessionMeta {
                is_subagent: false,
                project_id: "p1".to_owned(),
                title: Some("Alpha".to_owned()),
                idle: Some(1.0),
                viewed: Some(1.0),
                archived: false,
            },
        );
        s.session_meta.insert(
            "s2".to_owned(),
            SessionMeta {
                is_subagent: false,
                project_id: "p1".to_owned(),
                title: Some("Beta".to_owned()),
                idle: Some(2.0),
                viewed: Some(1.0),
                archived: false,
            },
        );
        s.pending.clear();
    });
    rt.update(|s, _| {
        open_session(s, "s2".to_owned());
        tabs::toggle_pinned(s, "s1");
        tabs::add_to_new_pin_group(s, "s2");
        tabs::add_to_new_section(s, "s1");
        tabs::toggle_hidden_until_reply(s, "s1");
    });
    rt.frame(0.0);
    assert!(rt.find("pin-group-heading-pin-group-1").is_some());
    assert!(rt.find("section-heading-section-2").is_some());
    rt.update(|s, _| {
        s.features.tabs.hidden_open = true;
    });
    rt.frame(0.0);
    assert!(rt.find("hidden-session-s1").is_some());
    let mut finished = server_event(
        "evt-reply-s1",
        "session.execution.succeeded",
        serde_json::json!({ "sessionID": "s1" }),
    );
    finished.created = Some(500.0);
    deliver_event(&mut rt, finished);
    assert!(!tabs::is_hidden_until_reply(&rt.state, "s1"));
    assert!(!tabs::is_hidden(&rt.state, "s1"));

    rt.update(|s, _| {
        tabs::toggle_hidden_until_reply(s, "s2");
        tabs::move_tab(s, "session:s2", -1);
    });
    let path = config.root.join("echochamber").join("tabs.json");
    let value: Value = serde_json::from_str(&fs::read_to_string(&path).expect("tabs file"))
        .expect("valid tabs json");
    assert!(value["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tab| tab["session_id"] == "s2"));
    assert!(value["sections"]
        .as_array()
        .unwrap()
        .iter()
        .any(|section| section["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|id| id == "s1")));
    assert!(!value["pin_groups"].as_array().unwrap().is_empty());
    assert!(value["hidden_until_reply"]
        .as_array()
        .unwrap()
        .iter()
        .any(|id| id == "s2"));
    drop(rt);

    let rt2 = runtime((1200.0, 900.0));
    assert!(rt2
        .state
        .features
        .tabs
        .tabs
        .iter()
        .any(|tab| tab.session_id.as_deref() == Some("s2")));
    assert!(rt2
        .state
        .features
        .tabs
        .sections
        .iter()
        .any(|section| section.sessions.iter().any(|id| id == "s1")));
    assert!(rt2
        .state
        .features
        .tabs
        .pin_groups
        .iter()
        .any(|group| group.sessions.iter().any(|id| id == "s2")));
    assert!(rt2
        .state
        .features
        .tabs
        .hidden_until_reply
        .iter()
        .any(|id| id == "s2"));
}


#[test]
fn headless_review_split_cell_creates_line_comment() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1300.0, 1100.0));
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Split chat"));
        s.pending.clear();
        s.features.review.open = true;
        s.features.side_panel = features::SidePanel::Review;
        s.features.review.split = true;
        s.features.review.selected = Some("src/a.rs".to_owned());
        s.features.review.files = vec![FileDiffInfo {
            file: "src/a.rs".to_owned(),
            patch: "@@ -1,2 +1,3 @@\n keep\n-old\n+new\n+extra".to_owned(),
            additions: 2,
            deletions: 1,
            status: "modified".to_owned(),
            more: None,
        }];
    });
    rt.frame(0.0);
    assert!(rt.find("review-split-line-src/a.rs-new-2").is_some());
    rt.click("review-split-line-src/a.rs-new-2");
    rt.frame(0.0);
    assert!(rt.find("review-comment-input-src/a.rs-3").is_some());
    rt.update(|s, _| {
        s.features.review.comment_edit = TextEdit::new("split note");
    });
    rt.frame(0.0);
    rt.click("review-comment-add-src/a.rs-3");
    rt.frame(0.0);
    assert_eq!(rt.state.features.review.comments.len(), 1);
    let comment = &rt.state.features.review.comments[0];
    assert_eq!(comment.file, "src/a.rs");
    assert_eq!(comment.line, 2);
    assert_eq!(comment.side, "new");
    assert_eq!(comment.text, "split note");

    rt.click("review-split-line-src/a.rs-old-2");
    rt.frame(0.0);
    assert!(rt.find("review-comment-input-src/a.rs-2").is_some());
}

#[test]
fn headless_sent_quotes_show_more_after_five() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1200.0, 1200.0));
    let comments: Vec<Value> = (0..6)
        .map(|index| {
            serde_json::json!({
                "type": "quote",
                "text": format!("quoted {index}"),
                "comment": format!("note {index}")
            })
        })
        .collect();
    let mut message = user_message("u1", "body");
    message.extra.insert(
        "metadata".to_owned(),
        serde_json::json!({
            "displayText": "body",
            "comments": comments
        }),
    );
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Quotes chat"));
        s.messages = vec![message];
        s.pending.clear();
        s.features.sent_quote_more.clear();
    });
    rt.frame(0.0);
    assert!(rt.find("sent-comment-0").is_some());
    assert!(rt.find("sent-comment-4").is_some());
    assert!(rt.find("sent-comment-5").is_none());
    assert!(rt.find("sent-quotes-show-more-u1").is_some());
    rt.click("sent-quotes-show-more-u1");
    rt.frame(0.0);
    assert!(rt.find("sent-comment-5").is_some());
    assert!(rt.find("sent-quotes-show-more-u1").is_none());
}

#[test]
fn headless_files_mermaid_markdown_and_mmd_preview() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1300.0, 1100.0));
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Mermaid chat"));
        s.pending.clear();
        s.features.files.open = true;
        s.features.side_panel = features::SidePanel::Files;
        s.features.files.directory = Some("/tmp/p1".to_owned());
    });
    let markdown = format!(
        "# Diagram\n\n```mermaid\nflowchart TD\nA[Start] --> B[Finish]\n```\n\nAfter"
    );
    rt.update(|s, _| files::request_file(s, "/tmp/p1", "doc.md"));
    deliver(
        &mut rt,
        Request::FsRead {
            directory: "/tmp/p1".to_owned(),
            path: "doc.md".to_owned(),
        },
        Ok(Payload::FsFile {
            directory: "/tmp/p1".to_owned(),
            path: "doc.md".to_owned(),
            bytes: markdown.into_bytes(),
        }),
    );
    rt.frame(0.0);
    let frame = rt.frame_snapshot(0.0);
    let painted: String = frame
        .snapshot
        .commands
        .iter()
        .filter_map(|command| match command {
            rune::PaintCommand::Text(run) => Some(run.display.as_ref()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ");
    assert!(painted.contains("Start") && painted.contains("Finish"));

    rt.update(|s, _| files::request_file(s, "/tmp/p1", "flow.mmd"));
    deliver(
        &mut rt,
        Request::FsRead {
            directory: "/tmp/p1".to_owned(),
            path: "flow.mmd".to_owned(),
        },
        Ok(Payload::FsFile {
            directory: "/tmp/p1".to_owned(),
            path: "flow.mmd".to_owned(),
            bytes: b"flowchart LR\nA[One] --> B[Two]\n".to_vec(),
        }),
    );
    rt.frame(0.0);
    assert!(rt.find("files-mermaid-controls").is_some());
    assert!(rt.find("files-mermaid-diagram").is_some());
    rt.click("files-mermaid-source-btn");
    rt.frame(0.0);
    assert!(rt.find("files-viewer-text").is_some());
    assert!(rt.find("files-mermaid-diagram").is_none());
}


#[test]
fn headless_files_tree_shows_directory_names_and_expands_when_idle() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1200.0, 900.0));
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Files chat"));
        s.pending.clear();
        s.features.files.open = true;
        s.features.side_panel = features::SidePanel::Files;
        s.features.files.directory = Some("/tmp/p1".to_owned());
        s.features.files.selected = None;
        s.features.files.file = None;
        s.features.files.entries.insert(
            String::new(),
            vec![
                FileSystemEntry {
                    path: "src/".to_owned(),
                    kind: FileSystemKind::Directory,
                },
                FileSystemEntry {
                    path: "readme.md".to_owned(),
                    kind: FileSystemKind::File,
                },
            ],
        );
    });
    rt.frame(0.0);
    let frame = rt.frame_snapshot(0.0);
    let painted: Vec<String> = frame
        .snapshot
        .commands
        .iter()
        .filter_map(|command| match command {
            rune::PaintCommand::Text(run) => Some(run.display.to_string()),
            _ => None,
        })
        .collect();
    assert!(painted.iter().any(|text| text == "src"), "directory name paints");
    assert!(
        !painted
            .iter()
            .any(|text| text.contains("Choose a file to preview")),
        "empty preview label removed"
    );
    assert!(rt.find("files-preview-scroll").is_none());

    rt.update(|s, _| files::request_file(s, "/tmp/p1", "readme.md"));
    deliver(
        &mut rt,
        Request::FsRead {
            directory: "/tmp/p1".to_owned(),
            path: "readme.md".to_owned(),
        },
        Ok(Payload::FsFile {
            directory: "/tmp/p1".to_owned(),
            path: "readme.md".to_owned(),
            bytes: b"hello".to_vec(),
        }),
    );
    rt.frame(0.0);
    assert!(rt.find("files-preview-scroll").is_some());
    assert!(rt.find("files-tree-scroll").is_some());
}


#[test]
fn headless_panels_resize_and_open_in_sidebar_tab_floating_overlay() {
    let _lock = lock();
    let config = TestConfig::new();
    let mut rt = runtime((1300.0, 900.0));
    rt.update(|s, _| {
        s.open_session = Some("s1".to_owned());
        s.session = Some(session("s1", "Panels chat"));
        s.messages = vec![user_message("u1", "panel message")];
        s.pending.clear();
        s.settings.panel_placement = panels::PanelPlacement::Sidebar;
    });
    for _ in 0..2 {
        rt.frame(0.0);
    }

    // Timeline opens in the resizable sidebar by default.
    rt.click("session-timeline-button");
    rt.frame(0.0);
    assert!(rt.state.timeline_open);
    assert_eq!(rt.state.features.side_panel, features::SidePanel::Timeline);
    assert!(rt.find("panel-sidebar-timeline").is_some());
    assert!(rt.find("panel-mode-tab-timeline").is_some());
    assert!(rt.find("panel-mode-floating-timeline").is_some());
    assert!(rt.find("panel-mode-overlay-timeline").is_some());

    let (handle, _) = rt.presented("panel-resize-handle").expect("resize handle");
    let x = handle[0] + handle[2] * 0.5;
    let y = handle[1] + handle[3] * 0.5;
    let before = rt.state.settings.panel_width;
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x - 80.0, y);
    rt.frame(0.0);
    rt.pointer_up(x - 80.0, y);
    rt.frame(0.0);
    assert!(
        (rt.state.settings.panel_width - (before + 80.0)).abs() < 2.0,
        "dragging the handle left widens the panel: {} -> {}",
        before,
        rt.state.settings.panel_width
    );

    // The header icons move the same panel into a tab, floating card, overlay and back.
    rt.click("panel-mode-tab-timeline");
    rt.frame(0.0);
    assert_eq!(
        panels::placement(&rt.state, features::SidePanel::Timeline),
        panels::PanelPlacement::Tab
    );
    assert_eq!(
        tabs::active_panel_tab(&rt.state),
        Some(features::SidePanel::Timeline)
    );
    assert!(rt.find("panel-tab-view-timeline").is_some());
    assert!(rt.find("tab-panel:timeline").is_some());

    rt.click("panel-mode-floating-timeline");
    rt.frame(0.0);
    assert_eq!(
        panels::placement(&rt.state, features::SidePanel::Timeline),
        panels::PanelPlacement::Floating
    );
    assert!(rt.find("panel-floating-timeline").is_some());
    assert!(rt.state.timeline_open);

    rt.click("panel-mode-overlay-timeline");
    rt.frame(0.0);
    assert_eq!(
        panels::placement(&rt.state, features::SidePanel::Timeline),
        panels::PanelPlacement::Overlay
    );
    assert!(rt.find("session-timeline-overlay").is_some());

    rt.click("panel-mode-sidebar-timeline");
    rt.frame(0.0);
    assert_eq!(
        panels::placement(&rt.state, features::SidePanel::Timeline),
        panels::PanelPlacement::Sidebar
    );
    assert_eq!(rt.state.features.side_panel, features::SidePanel::Timeline);
    assert!(rt.find("panel-sidebar-timeline").is_some());
    rt.click("session-timeline-close");
    rt.frame(0.0);
    assert!(!rt.state.timeline_open);
    assert_eq!(rt.state.features.side_panel, features::SidePanel::None);

    // The settings default chooses where new panels open.
    rt.update(|s, _| s.show_settings = true);
    rt.frame(0.0);
    assert!(rt.find("panel-placement-floating").is_some());
    rt.click("panel-placement-tab");
    rt.frame(0.0);
    assert_eq!(
        rt.state.settings.panel_placement,
        panels::PanelPlacement::Tab
    );
    rt.update(|s, _| s.show_settings = false);
    rt.frame(0.0);
    rt.click("session-timeline-button");
    rt.frame(0.0);
    assert_eq!(
        panels::placement(&rt.state, features::SidePanel::Timeline),
        panels::PanelPlacement::Tab
    );
    assert!(rt.find("panel-tab-view-timeline").is_some());

    // Closing a panel tab closes the panel and returns to the session tab.
    rt.click("tab-close-panel:timeline");
    rt.frame(0.0);
    assert!(!rt.state.timeline_open);
    assert!(tabs::active_panel_tab(&rt.state).is_none());

    // The chosen default is persisted to settings.json.
    let saved: Value = serde_json::from_str(
        &fs::read_to_string(config.settings_path()).expect("settings saved"),
    )
    .expect("valid settings json");
    assert_eq!(saved["panel_placement"], "tab");
    assert_eq!(saved["panel_width"], before + 80.0);
}


#[test]
fn headless_restored_panel_tab_keeps_underlying_session_and_reopen() {
    let _lock = lock();
    let config = TestConfig::new();
    let app_dir = config.root.join("echochamber");
    fs::create_dir_all(&app_dir).expect("config dir");
    fs::write(
        app_dir.join("tabs.json"),
        serde_json::json!({
            "tabs": [
                {
                    "id": "session:s1",
                    "session_id": "s1",
                    "title": "Restored chat",
                    "directory": "/tmp/p1",
                    "draft": false,
                    "panel": null,
                },
                {
                    "id": "panel:media",
                    "title": "Media",
                    "directory": null,
                    "draft": false,
                    "panel": "media",
                }
            ],
            "active": "panel:media",
        })
        .to_string(),
    )
    .expect("write tabs.json");
    let mut rt = runtime((1300.0, 900.0));
    assert!(rt.state.media_grid_open);
    assert_eq!(
        panels::placement(&rt.state, features::SidePanel::Media),
        panels::PanelPlacement::Tab
    );
    assert_eq!(
        tabs::active_panel_tab(&rt.state),
        Some(features::SidePanel::Media)
    );
    assert_eq!(tabs::active_session_id(&rt.state).as_deref(), Some("s1"));

    // The app setup opens the underlying session without dismissing the restored panel tab.
    rt.update(|s, _| {
        tabs::restore_active_session(s, "s1".to_owned());
        s.session = Some(session("s1", "Restored chat"));
        s.messages = vec![user_message("u1", "hello")];
        s.pending.clear();
    });
    rt.frame(0.0);
    assert!(rt.state.media_grid_open);
    assert!(rt.find("panel-tab-view-media").is_some());
    assert!(rt.find("tab-panel:media").is_some());

    // Closing the active panel tab returns to the underlying session, and Reopen restores it.
    rt.click("tab-close-panel:media");
    rt.frame(0.0);
    assert!(!rt.state.media_grid_open);
    assert!(tabs::active_panel_tab(&rt.state).is_none());
    rt.click("tab-reopen");
    rt.frame(0.0);
    assert!(rt.state.media_grid_open);
    assert_eq!(
        panels::placement(&rt.state, features::SidePanel::Media),
        panels::PanelPlacement::Tab
    );
    assert!(rt.find("panel-tab-view-media").is_some());
}


#[test]
fn headless_tab_shortcuts_navigate_cycle_close_and_rebind() {
    let _lock = lock();
    let config = TestConfig::new();
    let mut rt = runtime((1100.0, 4000.0));
    rt.update(|s, _| {
        open_session(s, "s1".to_owned());
        open_session(s, "s2".to_owned());
        open_session(s, "s3".to_owned());
        s.pending.clear();
    });
    rt.frame(0.0);
    let active = |rt: &Runtime<State>| rt.state.features.tabs.active.clone();
    let alt_shift = Mods {
        alt: true,
        shift: true,
        ..Mods::default()
    };
    let ctrl_shift = Mods {
        ctrl: true,
        shift: true,
        ..Mods::default()
    };
    assert_eq!(active(&rt).as_deref(), Some("session:s3"));

    // Alt+Shift+Right/Left move to the next/previous tab in strip order (wrapping).
    key(&mut rt, Key::Right, alt_shift);
    assert_eq!(active(&rt).as_deref(), Some("session:s1"));
    key(&mut rt, Key::Left, alt_shift);
    assert_eq!(active(&rt).as_deref(), Some("session:s3"));
    key(&mut rt, Key::Right, alt_shift);
    assert_eq!(active(&rt).as_deref(), Some("session:s1"));

    // Ctrl+Tab walks the recently-used order and Ctrl+Shift+Tab walks it backwards.
    ctrl(&mut rt, Key::Tab);
    assert_eq!(active(&rt).as_deref(), Some("session:s3"));
    ctrl(&mut rt, Key::Tab);
    assert_eq!(active(&rt).as_deref(), Some("session:s2"));
    ctrl(&mut rt, Key::Tab);
    assert_eq!(active(&rt).as_deref(), Some("session:s1"));
    key(&mut rt, Key::Tab, ctrl_shift);
    assert_eq!(active(&rt).as_deref(), Some("session:s2"));
    key(&mut rt, Key::Tab, ctrl_shift);
    assert_eq!(active(&rt).as_deref(), Some("session:s3"));

    // Ctrl+Q closes the active tab and activates the neighboring tab.
    ctrl(&mut rt, Key::Text("q".into()));
    assert_eq!(rt.state.features.tabs.tabs.len(), 2);
    assert_eq!(active(&rt).as_deref(), Some("session:s2"));
    assert!(rt.find("tab-session:s3").is_none());

    // Tab actions are editable in Settings alongside the other shortcuts.
    rt.click("settings-nav");
    assert!(rt.find("shortcut-next_tab").is_some());
    assert!(rt.find("shortcut-previous_tab").is_some());
    assert!(rt.find("shortcut-next_recent_tab").is_some());
    assert!(rt.find("shortcut-previous_recent_tab").is_some());
    assert!(rt.find("shortcut-close_tab").is_some());
    rt.click("shortcut-close_tab");
    assert!(rt.state.shortcut_capture.is_some());
    key(
        &mut rt,
        Key::Text("w".into()),
        Mods {
            alt: true,
            shift: true,
            ..Mods::default()
        },
    );
    rt.frame(0.0);
    assert_eq!(
        rt.state
            .shortcut_capture
            .as_ref()
            .expect("capturing shortcut")
            .chords
            .len(),
        1
    );
    key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(
        rt.state
            .settings
            .shortcuts
            .spec(ShortcutAction::CloseTab),
        "alt+shift+w"
    );
    assert_eq!(config.settings()["shortcuts"]["close_tab"], "alt+shift+w");
    rt.click("settings-nav");
    assert!(!rt.state.show_settings);

    // The rebound shortcut works, and the old binding no longer closes the tab.
    key(
        &mut rt,
        Key::Text("w".into()),
        Mods {
            alt: true,
            shift: true,
            ..Mods::default()
        },
    );
    assert_eq!(rt.state.features.tabs.tabs.len(), 1);
    assert_eq!(active(&rt).as_deref(), Some("session:s1"));
    ctrl(&mut rt, Key::Text("q".into()));
    assert_eq!(rt.state.features.tabs.tabs.len(), 1);
}


#[test]
fn headless_chord_shortcut_binds_and_runs_sequence() {
    let _lock = lock();
    let config = TestConfig::new();
    let mut rt = runtime((1100.0, 2400.0));

    // The recorder captures a multi-chord sequence without typing.
    rt.click("settings-nav");
    rt.click("shortcut-quote_message");
    assert!(rt.state.shortcut_capture.is_some());
    ctrl(&mut rt, Key::Text("x".into()));
    rt.frame(0.0);
    assert!(rt.find("shortcut-capture-chord-0").is_some());
    key(&mut rt, Key::Escape, Mods::default());
    assert!(rt.state.shortcut_capture.is_none());
    assert_eq!(
        rt.state
            .settings
            .shortcuts
            .spec(ShortcutAction::QuoteMessage),
        "alt+q",
        "cancel leaves the binding unchanged"
    );

    rt.click("shortcut-quote_message");
    ctrl(&mut rt, Key::Text("x".into()));
    ctrl(&mut rt, Key::Text("r".into()));
    rt.frame(0.0);
    assert_eq!(
        rt.state
            .shortcut_capture
            .as_ref()
            .expect("capturing shortcut")
            .chords
            .len(),
        2
    );
    assert!(rt.find("shortcut-capture-chord-0").is_some());
    assert!(rt.find("shortcut-capture-chord-1").is_some());
    key(&mut rt, Key::Backspace, Mods::default());
    assert_eq!(
        rt.state
            .shortcut_capture
            .as_ref()
            .expect("capturing shortcut")
            .chords
            .len(),
        1,
        "Backspace removes the last captured chord"
    );
    ctrl(&mut rt, Key::Text("r".into()));
    rt.frame(0.0);
    key(&mut rt, Key::Enter, Mods::default());
    assert!(rt.state.shortcut_capture.is_none());
    assert_eq!(
        rt.state
            .settings
            .shortcuts
            .spec(ShortcutAction::QuoteMessage),
        "ctrl+x ctrl+r"
    );
    assert_eq!(
        config.settings()["shortcuts"]["quote_message"],
        "ctrl+x ctrl+r"
    );
    let label = rt.state.compiled_shortcuts[ShortcutAction::QuoteMessage.index()]
        .as_ref()
        .expect("compiled chord shortcut")
        .label();
    assert!(
        label.contains('X') && label.contains('R') && label.contains(' '),
        "chord label shows both chords: {label}"
    );
    rt.click("settings-nav");
    assert!(!rt.state.show_settings);

    seed_conversation(&mut rt);
    alt(&mut rt, 'c');
    alt_key(&mut rt, Key::Up);

    // The first chord arms the shortcut; Escape cancels it without firing.
    ctrl(&mut rt, Key::Text("x".into()));
    assert_eq!(rt.state.shortcut_chord_pending.len(), 1);
    assert!(rt.state.features.comments.is_empty());
    key(&mut rt, Key::Escape, Mods::default());
    assert!(rt.state.shortcut_chord_pending.is_empty());
    assert!(rt.state.features.comments.is_empty());

    // Prefix + final chord executes the bound action.
    ctrl(&mut rt, Key::Text("x".into()));
    ctrl(&mut rt, Key::Text("r".into()));
    assert!(rt.state.shortcut_chord_pending.is_empty());
    assert!(matches!(
        &rt.state.features.comments[0].kind,
        crate::quote::PendingKind::Quote { text, .. } if text == "answer\nsecond line"
    ));

    // A mismatched chord cancels the prefix, and the old binding no longer fires.
    rt.update(|s, _| s.features.comments.clear());
    ctrl(&mut rt, Key::Text("x".into()));
    ctrl(&mut rt, Key::Text("z".into()));
    assert!(rt.state.shortcut_chord_pending.is_empty());
    ctrl(&mut rt, Key::Text("r".into()));
    assert!(rt.state.features.comments.is_empty());
    alt(&mut rt, 'q');
    assert!(rt.state.features.comments.is_empty());
}


#[test]
fn headless_shortcut_collisions_highlighted_in_settings() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1100.0, 4000.0));
    rt.click("settings-nav");
    assert!(rt.find("shortcut-collisions-summary").is_none());

    // Recording a chord already used by another action warns live and after save.
    rt.click("shortcut-close_tab");
    ctrl(&mut rt, Key::Text("c".into()));
    rt.frame(0.0);
    assert!(rt.find("shortcut-capture-conflict").is_some());
    rt.click("shortcut-capture-save");
    rt.frame(0.0);
    assert!(rt.state.shortcut_capture.is_none());
    assert!(rt.find("shortcut-collisions-summary").is_some());
    assert!(rt.find("shortcut-collision-close_tab").is_some());
    assert!(rt.find("shortcut-collision-copy_message").is_some());

    // Prefix collisions between a chord sequence and a shorter binding are highlighted too.
    rt.click("shortcut-open_timeline");
    ctrl(&mut rt, Key::Text("d".into()));
    ctrl(&mut rt, Key::Text("x".into()));
    rt.frame(0.0);
    assert!(rt.find("shortcut-capture-conflict").is_some());
    rt.click("shortcut-capture-save");
    rt.frame(0.0);
    assert!(rt.find("shortcut-collision-open_timeline").is_some());

    // Clear unbinds the action and removes its warning; Default restores the factory chord.
    rt.click("shortcut-open_timeline");
    rt.frame(0.0);
    rt.click("shortcut-capture-clear");
    rt.frame(0.0);
    assert!(rt.state.compiled_shortcuts[ShortcutAction::OpenTimeline.index()].is_none());
    assert!(rt.find("shortcut-collision-open_timeline").is_none());
    rt.click("shortcut-open_timeline");
    rt.frame(0.0);
    rt.click("shortcut-capture-default");
    rt.frame(0.0);
    assert_eq!(
        rt.state
            .settings
            .shortcuts
            .spec(ShortcutAction::OpenTimeline),
        "alt+g"
    );
    assert!(rt.state.compiled_shortcuts[ShortcutAction::OpenTimeline.index()].is_some());
}


#[test]
fn headless_new_high_and_medium_actions_unbound_and_executable() {
    let _lock = lock();
    let _config = TestConfig::new();
    let mut rt = runtime((1100.0, 4000.0));
    let new_actions = [
        ShortcutAction::OpenCommandPalette,
        ShortcutAction::OpenSearch,
        ShortcutAction::OpenFilesPanel,
        ShortcutAction::OpenReviewPanel,
        ShortcutAction::OpenMediaPanel,
        ShortcutAction::OpenBrainstorm,
        ShortcutAction::OpenSettings,
        ShortcutAction::NewDraftTab,
        ShortcutAction::ReopenClosedTab,
        ShortcutAction::ReopenClosedWindow,
        ShortcutAction::CloseActivePanel,
        ShortcutAction::MoveTabLeft,
        ShortcutAction::MoveTabRight,
        ShortcutAction::ExportSession,
        ShortcutAction::UsageStatistics,
        ShortcutAction::McpServers,
        ShortcutAction::OpenForkDialog,
        ShortcutAction::TogglePinCurrentSession,
        ShortcutAction::ToggleHideCurrentSession,
        ShortcutAction::ToggleArchiveCurrentSession,
        ShortcutAction::CyclePanelPlacement,
        ShortcutAction::UsageLimits,
    ];
    for action in new_actions {
        assert_eq!(action.default_spec(), "none", "{} starts unbound", action.label());
        assert!(rt.state.compiled_shortcuts[action.index()].is_none());
        assert!(
            command_palette_matches(action.label()).contains(&action),
            "{} is in the command palette",
            action.label()
        );
    }

    rt.update(|s, _| {
        open_session(s, "s1".to_owned());
        s.session = Some(session("s1", "Actions chat"));
        s.messages = vec![user_message("u1", "hello")];
        s.pending.clear();
    });
    rt.frame(0.0);

    // Panel actions.
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::OpenFilesPanel, tx));
    });
    assert!(rt.state.features.files.open);
    assert_eq!(rt.state.features.side_panel, features::SidePanel::Files);
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::CloseActivePanel, tx));
    });
    assert!(!rt.state.features.files.open);
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::OpenReviewPanel, tx));
    });
    assert!(rt.state.features.review.open);
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::OpenMediaPanel, tx));
    });
    assert!(rt.state.media_grid_open);
    assert_eq!(rt.state.features.side_panel, features::SidePanel::Media);
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::CyclePanelPlacement, tx));
    });
    assert_eq!(
        panels::placement(&rt.state, features::SidePanel::Media),
        panels::PanelPlacement::Tab
    );
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::CloseActivePanel, tx));
    });
    assert!(!rt.state.media_grid_open);
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::OpenBrainstorm, tx));
    });
    assert!(rt.state.brainstorm.open);
    rt.update(|s, _| brainstorm::close_brainstorm(s));

    // Global overlays and dialogs.
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::OpenSearch, tx));
    });
    assert!(rt.state.features.search.open);
    rt.update(|s, _| search::close_search(s));
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::OpenSettings, tx));
    });
    assert!(rt.state.show_settings);
    rt.update(|s, _| s.show_settings = false);
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::OpenForkDialog, tx));
    });
    assert!(rt.state.fork_dialog_open);
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::UsageStatistics, tx));
    });
    assert!(rt.state.show_stats);
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::McpServers, tx));
    });
    assert!(rt.state.show_mcps);
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::UsageLimits, tx));
    });
    assert!(rt.state.show_usage_limits);
    rt.update(|s, _| close_session_dialogs(s));

    // Session commands.
    rt.update(|s, _| s.pending.clear());
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::ExportSession, tx));
    });
    assert!(rt.state.pending.values().any(|request| {
        matches!(request, Request::ExportSession { session, .. } if session == "s1")
    }));
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::TogglePinCurrentSession, tx));
    });
    assert!(rt.state.features.tabs.pinned_sessions.contains(&"s1".to_owned()));
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::ToggleHideCurrentSession, tx));
    });
    assert!(rt.state.features.tabs.hidden_sessions.contains(&"s1".to_owned()));
    rt.update(|s, _| s.pending.clear());
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::ToggleArchiveCurrentSession, tx));
    });
    assert!(rt.state.pending.values().any(|request| {
        matches!(
            request,
            Request::SetSessionArchived { session, archived: true } if session == "s1"
        )
    }));

    // Tabs, new draft and reopen commands.
    rt.update(|s, _| {
        open_session(s, "s2".to_owned());
        s.session = Some(session("s2", "Second chat"));
        s.pending.clear();
    });
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::MoveTabLeft, tx));
    });
    assert_eq!(rt.state.features.tabs.tabs[0].id, "session:s2");
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::MoveTabRight, tx));
    });
    assert_eq!(rt.state.features.tabs.tabs[1].id, "session:s2");
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::NewDraftTab, tx));
    });
    assert!(rt.state.pending.values().any(|request| {
        matches!(request, Request::CreateSession { .. })
    }));
    rt.update(|s, _| {
        assert!(tabs::close_active_tab(s));
    });
    assert_eq!(rt.state.features.tabs.tabs.len(), 1);
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::ReopenClosedTab, tx));
    });
    assert_eq!(rt.state.features.tabs.tabs.len(), 2);
    rt.update(|s, _| {
        while s.features.tabs.active.is_some() {
            let id = s.features.tabs.active.clone().expect("active tab");
            tabs::close_tab_by_id(s, &id);
        }
    });
    assert!(rt.state.features.tabs.tabs.is_empty());
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::ReopenClosedWindow, tx));
    });
    assert_eq!(rt.state.features.tabs.tabs.len(), 1);
    rt.update(|s, tx| {
        assert!(execute_shortcut_action(s, ShortcutAction::OpenCommandPalette, tx));
    });
    assert!(rt.state.command_palette_open);
    rt.update(|s, _| close_command_palette(s));
}

#[test]
fn headless_new_action_can_be_recorded_and_bound() {
    let _lock = lock();
    let config = TestConfig::new();
    let mut rt = runtime((1100.0, 4000.0));
    rt.update(|s, _| {
        open_session(s, "s1".to_owned());
        s.session = Some(session("s1", "Bind chat"));
        s.messages = vec![user_message("u1", "hello")];
        s.pending.clear();
    });
    rt.frame(0.0);
    rt.click("settings-nav");
    assert!(rt.find("shortcut-open_media_panel").is_some());
    rt.click("shortcut-open_media_panel");
    key(
        &mut rt,
        Key::Text("m".into()),
        Mods {
            ctrl: true,
            shift: true,
            ..Mods::default()
        },
    );
    rt.frame(0.0);
    key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(
        rt.state
            .settings
            .shortcuts
            .spec(ShortcutAction::OpenMediaPanel),
        "ctrl+shift+m"
    );
    assert_eq!(
        config.settings()["shortcuts"]["open_media_panel"],
        "ctrl+shift+m"
    );
    rt.click("settings-nav");
    key(
        &mut rt,
        Key::Text("m".into()),
        Mods {
            ctrl: true,
            shift: true,
            ..Mods::default()
        },
    );
    assert!(rt.state.media_grid_open);
    assert_eq!(rt.state.features.side_panel, features::SidePanel::Media);
}
