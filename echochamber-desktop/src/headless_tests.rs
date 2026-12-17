//! Headless end-to-end tests driven through Rune's windowless `Runtime`.
//!
//! These use the real app `view`, `poll`, key-capture, and popup-menu wiring, but seed state
//! directly instead of opening an OpenCode server connection and never touch the real user
//! configuration directory.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use opencode_sdk::{
    MessageTime, ProjectTime, SessionLocation, SessionTime, TokenCache, TokenUsage,
};
use rune::{Env, Key, KeyEvent, Mods, Runtime};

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
            vec![
                part(ContentKind::Reasoning, Some("thinking body")),
                tool,
            ],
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

    // Alt+Q quotes the focused multiline message as a markdown blockquote in the composer.
    alt(&mut rt, 'q');
    assert_eq!(rt.state.composer.text, "> answer\n> second line\n");
    assert_eq!(focused_key(&rt).as_deref(), Some("composer"));

    // Enter inserts a newline; Ctrl+Enter sends the trimmed composer and clears it.
    rt.paste("draft");
    rt.frame(0.0);
    key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.composer.text, "> answer\n> second line\ndraft\n");
    ctrl(&mut rt, Key::Enter);
    assert!(rt.state.composer.text.is_empty());
    assert!(
        rt.state.pending.values().any(|request| {
            matches!(
                request,
                Request::Prompt { session, text }
                    if session == "s1" && text == "> answer\n> second line\ndraft"
            )
        }),
        "ctrl+enter should enqueue the prompt with the multiline blockquote"
    );

    // Opening the group with alt+right focuses its first step; quoting it uses the step body.
    alt(&mut rt, 'c');
    alt_key(&mut rt, Key::Right);
    assert!(rt.state.open_blocks.contains("a2:0"));
    assert_eq!(rt.state.focused_target.as_deref(), Some("a2:0/step-0"));
    alt(&mut rt, 'q');
    assert_eq!(rt.state.composer.text, "> thinking body\n");

    // Refocusing the conversation then alt+left on an open step closes the parent group.
    alt(&mut rt, 'c');
    alt_key(&mut rt, Key::Left);
    assert!(!rt.state.open_blocks.contains("a2:0"));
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

    // Rebind "Quote in composer" through its settings field.
    rt.click("shortcut-quote_message");
    assert_eq!(focused_key(&rt).as_deref(), Some("shortcut-quote_message"));
    ctrl(&mut rt, Key::Command('a'));
    rt.paste("ctrl+q");
    rt.frame(0.0);
    assert_eq!(
        rt.state.shortcut_edits[ShortcutAction::QuoteMessage.index()].text,
        "ctrl+q"
    );

    // Closing settings commits and persists the edit.
    rt.click("settings-nav");
    assert!(!rt.state.show_settings);
    assert_eq!(
        rt.state
            .settings
            .shortcuts
            .spec(ShortcutAction::QuoteMessage),
        "ctrl+q"
    );
    assert_eq!(config.settings()["shortcuts"]["quote_message"], "ctrl+q");

    // The rebound shortcut drives the conversation; the old alt+q no longer quotes.
    seed_conversation(&mut rt);
    alt(&mut rt, 'c');
    alt_key(&mut rt, Key::Up);
    alt(&mut rt, 'q');
    assert!(rt.state.composer.text.is_empty());
    ctrl(&mut rt, Key::Text("q".into()));
    assert_eq!(rt.state.composer.text, "> answer\n> second line\n");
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
            latest_finished: [
                ("p1", 100.0),
                ("p2", 300.0),
                ("p3", 200.0),
                ("p5", 300.0),
            ]
            .into_iter()
            .map(|(id, latest)| (id.to_owned(), latest))
            .collect(),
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
    assert!(rt.state.popup_menu.as_ref().is_some_and(|menu| menu.is_open()));
    assert!(rt.find("context-menu-item-toggle-pin").is_some());
    rt.click("context-menu-item-toggle-pin");
    assert_eq!(rt.state.settings.pinned_projects, ["p3"]);
    assert_eq!(config.settings()["pinned_projects"], serde_json::json!(["p3"]));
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
    assert_eq!(config.settings()["pinned_projects"], serde_json::json!(["p1"]));

    // A fresh runtime loads the saved pin list from settings.
    drop(rt);
    let mut reloaded = runtime((900.0, 1000.0));
    reloaded.frame(0.0);
    assert_eq!(reloaded.state.settings.pinned_projects, ["p1"]);
}
