//! Headless end-to-end tests driven through Rune's windowless `Runtime`.
//!
//! These use the real app `view`, `poll`, key-capture, and popup-menu wiring, but seed state
//! directly instead of opening an OpenCode server connection and never touch the real user
//! configuration directory.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use opencode_sdk::{
    AgentInfo, CommandInfo, FileSystemEntry, FileSystemKind, MessageTime, PromptMention,
    ProjectTime, ReferenceInfo, SessionContextUsage, SessionContextWindow, SessionLocation,
    SessionTime, SkillInfo, TokenCache, TokenUsage,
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
                Request::Prompt { session, input }
                    if session == "s1"
                        && input.text == "> answer\n> second line\ndraft"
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
    let trigger = rt.state.autocomplete.trigger.as_ref().expect("mention popup opens");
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
    let (composer_rect, _) = rt.presented("composer").expect("composer field is presented");
    let (popup_rect, _) = rt.presented("autocomplete").expect("autocomplete popup is presented");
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
    let (messages_before, _) = rt.presented("messages-scroll").expect("messages are presented");

    deliver(
        &mut rt,
        Request::AutocompleteCatalog { directory: directory.clone() },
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
    let (messages_after, _) = rt.presented("messages-scroll").expect("messages are presented");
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
    let prompt = rt.state.pending.values().find_map(|request| match request {
        Request::Prompt { session, input } if session == "s1" => Some(input.clone()),
        _ => None,
    }).expect("prompt request");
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
    let prompt = rt.state.pending.values().find_map(|request| match request {
        Request::Prompt { session, input } if session == "s1" => Some(input.clone()),
        _ => None,
    }).expect("prompt request");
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
    let prompt = rt.state.pending.values().find_map(|request| match request {
        Request::Prompt { session, input } if session == "s1" => Some(input.clone()),
        _ => None,
    }).expect("prompt request");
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
    let trigger = rt.state.autocomplete.trigger.as_ref().expect("command popup opens");
    assert_eq!(trigger.mode, AutocompleteMode::Command);
    assert_eq!(trigger.query, "");
    let directory = Some("/tmp/p1".to_owned());
    deliver(
        &mut rt,
        Request::AutocompleteCatalog { directory: directory.clone() },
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
    assert_eq!(displays, ["/init", "/review"]);

    // Up wraps to the end; Down wraps to the start; Ctrl+P/Ctrl+N mirror Up/Down.
    key(&mut rt, Key::Up, Mods::default());
    assert_eq!(rt.state.autocomplete.selected, 1);
    key(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.autocomplete.selected, 0);
    ctrl(&mut rt, Key::Command('p'));
    assert_eq!(rt.state.autocomplete.selected, 1);
    ctrl(&mut rt, Key::Command('n'));
    assert_eq!(rt.state.autocomplete.selected, 0);

    // Query filters commands by name and Enter completes the selected command.
    paste_text(&mut rt, "rev");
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
    let command = rt.state.pending.values().find_map(|request| match request {
        Request::Command { session, input } if session == "s1" => Some(input.clone()),
        _ => None,
    }).expect("command request");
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
    let trigger = rt.state.autocomplete.trigger.clone().expect("reopened after typing");
    assert_eq!(trigger.query, "i");
    let candidates = autocomplete_candidates(&rt.state);
    assert_eq!(candidates[0].display, "/init");
    key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.composer.text, "/init ");
}

fn model_info(
    id: &str,
    provider_id: &str,
    name: &str,
    variants: &[&str],
) -> ModelInfo {
    ModelInfo {
        id: id.to_owned(),
        model_id: id.to_owned(),
        provider_id: provider_id.to_owned(),
        name: name.to_owned(),
        kind: Some("chat".to_owned()),
        variants: variants
            .iter()
            .map(|id| opencode_sdk::ModelVariant { id: (*id).to_owned() })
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
        Request::SessionOptions { directory: directory.clone() },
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
    let (options, _) = rt.presented("composer-options").expect("composer options bar");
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
    assert_eq!(rt.state.session.as_ref().unwrap().agent.as_deref(), Some("plan"));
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
        !rt
            .state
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
        let (viewport, _) = rt
            .presented("messages-scroll")
            .expect("messages viewport");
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
        messages.push(user_message(&format!("u{index}"), &format!("question {index}")));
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
        let (viewport, _) = rt
            .presented("messages-scroll")
            .expect("messages viewport");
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

    let make = |id: &str, kind: MessageKind, text: Option<&str>, extra: Value| {
        SessionMessage {
            id: id.to_owned(),
            time: MessageTime::default(),
            kind,
            text: text.map(str::to_owned),
            content: Vec::new(),
            extra: extra.as_object().cloned().unwrap_or_default(),
        }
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
            "idle-i1",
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
    for body in [
        "synthetic body",
        "system body",
        "other body",
        "unknown content body",
    ] {
        assert!(has_text(body), "rendered message body missing: {body}");
    }
    assert!(
        elements
            .iter()
            .any(|element| element.text.as_deref().is_some_and(|text| text.contains("{}"))),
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
        "Turn succeeded",
        "Turn failed · idle failed",
    ] {
        assert!(has_text(label), "rendered label missing: {label}");
    }
    assert!(rt.find("md-skill-sk").is_none());
    assert!(rt.find("md-shell-sh").is_none());
    assert!(rt.find("md-compaction-c1").is_none());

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
    assert_eq!(rt.state.inspect_target.as_deref(), Some("agent-switched-ag"));
    assert_eq!(rt.state.inspect_edit.text, "Agent switched to build · from plan");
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
    let (header, _) = rt.presented("conversation-header").expect("conversation header");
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
        }),
    );
    assert_eq!(rt.state.read_images.len(), 2);
    assert_eq!(
        session_media_keys(&rt.state.messages),
        ["user:u1:file:0", "a1:0:0"]
    );

    // The pictures icon opens a grid of every image in the session.
    rt.click("session-media-button");
    rt.frame(0.0);
    assert!(rt.state.media_grid_open);
    assert!(rt.find("media-grid-overlay").is_some());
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
    assert!(rt.find("media-grid-overlay").is_none());

    // Opening a session queues its context usage request alongside session and messages.
    rt.update(|s, _| {
        s.pending.clear();
        open_session(s, "s2".to_owned());
    });
    assert!(rt.state.pending.values().any(|request| {
        matches!(request, Request::ContextUsage(session) if session == "s2")
    }));
}
