use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use echo_sdk::client::EchochamberClient;
use opencode_sdk::{
    ContentKind, MessageContent, MessageKind, OpencodeClient, Project, Session, SessionMessage,
};
use rune::tok::{self, Theme, type_};
use rune::{AppSpec, Cx, El, ScrollSpec, TextEdit, Tx, Waker, col, el, row, text, text_input};

const HOST: &str = "127.0.0.1";
const PORT: u16 = 4096;
const WORKERS: usize = 3;
/// How often the sidebar re-reads the server, in seconds.
const REFRESH_SECS: f64 = 2.0;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Request {
    Running,
    Projects,
    Session(String),
    Messages(String),
    Prompt { session: String, text: String },
}

struct Cmd {
    id: u64,
    request: Request,
}

enum Payload {
    Running(Vec<Session>),
    Projects(Vec<Project>),
    Session(Box<Session>),
    Messages {
        session_id: String,
        messages: Vec<SessionMessage>,
    },
    Prompted,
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

struct State {
    services: Option<Services>,
    cmd_tx: mpsc::Sender<Cmd>,
    res_rx: mpsc::Receiver<Res>,
    next_id: u64,
    last_refresh: f64,
    pending: HashMap<u64, Request>,
    running: Vec<Session>,
    projects: Vec<Project>,
    open_session: Option<String>,
    session: Option<Session>,
    messages: Vec<SessionMessage>,
    open_blocks: HashSet<String>,
    composer: TextEdit,
    error: Option<String>,
}

impl State {
    fn new(client: EchochamberClient) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (res_tx, res_rx) = mpsc::channel();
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
            open_session: None,
            session: None,
            messages: Vec::new(),
            open_blocks: HashSet::new(),
            composer: TextEdit::default(),
            error: None,
        }
    }

    /// Queues `request` unless the same one is already in flight.
    fn request(&mut self, request: Request) {
        if self.pending.values().any(|pending| *pending == request) {
            return;
        }
        self.enqueue(request);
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

fn dispatch(client: &EchochamberClient, request: &Request) -> Result<Payload, String> {
    match request {
        Request::Running => client
            .list_running()
            .map(Payload::Running)
            .map_err(|error| error.to_string()),
        Request::Projects => client
            .list_projects()
            .map(Payload::Projects)
            .map_err(|error| error.to_string()),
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
        Request::Prompt { session, text } => client
            .send_prompt(session, text)
            .map(|()| Payload::Prompted)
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
    while let Ok(Res { cmd, result }) = s.res_rx.try_recv() {
        s.pending.remove(&cmd.id);
        let ok = result.is_ok();
        match result {
            Ok(Payload::Running(running)) => set_if_changed(&mut s.running, running, &mut changed),
            Ok(Payload::Projects(projects)) => {
                set_if_changed(&mut s.projects, projects, &mut changed)
            }
            Ok(Payload::Session(session)) => {
                if s.open_session.as_deref() == Some(session.id.as_str()) {
                    set_if_changed(&mut s.session, Some(*session), &mut changed);
                }
            }
            Ok(Payload::Messages {
                session_id,
                messages,
            }) => {
                if s.open_session.as_deref() == Some(session_id.as_str()) {
                    set_if_changed(&mut s.messages, messages, &mut changed);
                }
            }
            Ok(Payload::Prompted) => {
                if let Request::Prompt { session, .. } = &cmd.request {
                    s.request(Request::Messages(session.clone()));
                }
            }
            Err(error) => {
                if s.error.as_deref() != Some(error.as_str()) {
                    s.error = Some(error);
                    changed = true;
                }
            }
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
        if let Some(session_id) = s.open_session.clone() {
            s.request(Request::Session(session_id.clone()));
            s.request(Request::Messages(session_id));
        }
    }
    tx.wake_at(s.last_refresh + REFRESH_SECS);

    changed
}

fn open_session(s: &mut State, session_id: String) {
    s.open_session = Some(session_id.clone());
    s.session = None;
    s.messages.clear();
    s.request(Request::Session(session_id.clone()));
    s.request(Request::Messages(session_id));
}

fn send_prompt(s: &mut State) {
    let Some(session_id) = s.open_session.clone() else {
        return;
    };
    let text = s.composer.text.trim().to_owned();
    if text.is_empty() {
        return;
    }
    s.composer.clear();
    s.enqueue(Request::Prompt {
        session: session_id,
        text,
    });
}

fn heading(label: &str, t: Theme) -> El {
    row()
        .h(28.0)
        .px(10.0)
        .center_y()
        .child(text(label).font(type_::TITLE).color(t.text))
}

fn item(key: String, label: String, t: Theme) -> El {
    row()
        .key(key)
        .h(32.0)
        .px(10.0)
        .center_y()
        .radius(6.0)
        .child(
            text(label)
                .font(type_::BODY)
                .color(t.text)
                .grow(1.0)
                .min_w(0.0)
                .max_lines(1),
        )
}

fn running_sessions(running: &[Session], t: Theme) -> El {
    let mut root = col();
    root = root.child(heading("Running", t));
    if running.is_empty() {
        root = root.child(note("No running sessions", t));
    }

    for session in running {
        let label = session.title.clone().unwrap_or_else(|| session.id.clone());
        let id = session.id.clone();
        let new_item = item(format!("session-{}", session.id), label, t)
            .on_press(move |s: &mut State| open_session(s, id.clone()));

        root = root.child(new_item);
    }
    root
}

fn projects_list(projects: &[Project], t: Theme) -> El {
    let mut root = col();
    root = root.child(heading("Projects", t));
    if projects.is_empty() {
        root = root.child(note("No projects", t));
    }
    for project in projects {
        let label = project
            .name
            .clone()
            .or_else(|| {
                std::path::Path::new(&project.canonical)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| project.canonical.clone());
        root = root.child(item(format!("project-{}", project.id), label, t));
    }
    root
}

fn note(label: &str, t: Theme) -> El {
    row().padding(10.0).child(
        text(label.to_owned())
            .font(type_::LABEL)
            .color(t.text_secondary)
            .max_lines(2),
    )
}

fn bubble(author: &str, body: &str, t: Theme, width: f32) -> El {
    col()
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .padding(12.0)
        .radius(8.0)
        .fill(t.card)
        .child(text(author).font(type_::LABEL).color(t.text_secondary))
        .child(
            text(body.to_owned())
                .font(type_::BODY)
                .color(t.text)
                .wrap()
                .w_full()
                .max_w(width)
                .min_w(0.0),
        )
}

fn tool_detail(part: &MessageContent) -> String {
    let Some(state) = part.extra.get("state") else {
        return String::new();
    };
    let mut detail = String::new();
    if let Some(input) = state.get("input") {
        detail.push_str(&input.to_string());
    }
    if let Some(items) = state.get("content").and_then(|content| content.as_array()) {
        for text in items
            .iter()
            .filter_map(|item| item.get("text").and_then(|text| text.as_str()))
        {
            if !detail.is_empty() {
                detail.push_str("\n\n");
            }
            detail.push_str(text);
        }
    }
    if detail.is_empty() {
        state.to_string()
    } else {
        detail
    }
}

fn drawer(key: String, label: String, body: String, open: bool, t: Theme, width: f32) -> El {
    let toggle = key.clone();
    let header = row()
        .key(format!("drawer-{key}"))
        .w_full()
        .min_w(0.0)
        .padding(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(t.card)
        .child(
            text(if open { "▾" } else { "▸" })
                .font(type_::LABEL)
                .color(t.text_secondary),
        )
        .child(
            text(label)
                .font(type_::LABEL)
                .color(t.text_secondary)
                .grow(1.0)
                .min_w(0.0)
                .max_lines(1),
        )
        .on_press(move |s: &mut State| {
            if !s.open_blocks.remove(&toggle) {
                s.open_blocks.insert(toggle.clone());
            }
        });
    let mut block = col().w_full().min_w(0.0).gap(4.0).child(header);
    if open {
        block = block.child(
            col()
                .w_full()
                .min_w(0.0)
                .padding(12.0)
                .radius(6.0)
                .fill(t.card)
                .child(
                    text(body)
                        .font(type_::LABEL)
                        .color(t.text_secondary)
                        .wrap()
                        .max_w((width - 24.0).max(80.0)),
                ),
        );
    }
    block
}

fn message_rows(
    message: &SessionMessage,
    open_blocks: &HashSet<String>,
    t: Theme,
    width: f32,
) -> Vec<El> {
    let mut rows = Vec::new();
    match message.kind {
        MessageKind::User => {
            if let Some(body) = &message.text {
                rows.push(bubble("You", body, t, width));
            }
        }
        MessageKind::Assistant => {
            for (index, part) in message.content.iter().enumerate() {
                match part.kind {
                    ContentKind::Text => {
                        if let Some(body) = &part.text {
                            rows.push(bubble("Assistant", body, t, width));
                        }
                    }
                    ContentKind::Reasoning => {
                        if let Some(body) = &part.text {
                            let key = format!("{}:{index}", message.id);
                            let open = open_blocks.contains(&key);
                            rows.push(drawer(
                                key,
                                "Reasoning".to_owned(),
                                body.clone(),
                                open,
                                t,
                                width,
                            ));
                        }
                    }
                    ContentKind::Tool => {
                        let name = part
                            .extra
                            .get("name")
                            .and_then(|name| name.as_str())
                            .unwrap_or("tool");
                        let key = format!("{}:{index}", message.id);
                        let open = open_blocks.contains(&key);
                        rows.push(drawer(
                            key,
                            format!("tool: {name}"),
                            tool_detail(part),
                            open,
                            t,
                            width,
                        ));
                    }
                    ContentKind::Other => {}
                }
            }
        }
        _ => {}
    }
    rows
}

fn composer(s: &State, t: Theme) -> El {
    let field = text_input(&s.composer, type_::BODY)
        .key("composer")
        .label("Message")
        .placeholder("Message…", t.text_secondary)
        .color(t.text)
        .single_line()
        .grow(1.0)
        .min_w(0.0)
        .h(40.0)
        .padding(10.0)
        .radius(8.0)
        .fill(t.bg)
        .on_edit(|s: &mut State| &mut s.composer)
        .on_submit(|s: &mut State, _| send_prompt(s));
    let send = el()
        .key("send")
        .h(40.0)
        .px(16.0)
        .center()
        .radius(8.0)
        .fill(tok::accent(0, true))
        .child(text("Send").font(type_::LABEL).color(t.bg))
        .on_press(|s: &mut State| send_prompt(s));
    row()
        .key("composer")
        .w_full()
        .gap(8.0)
        .padding(12.0)
        .center_y()
        .fill(t.card)
        .child(field)
        .child(send)
}

fn session_view(s: &State, session_id: &str, t: Theme, width: f32) -> El {
    let title = s
        .session
        .as_ref()
        .and_then(|session| session.title.clone())
        .unwrap_or_else(|| session_id.to_owned());
    let mut messages = col()
        .key("messages")
        .w(width)
        .min_w(0.0)
        .shrink()
        .gap(10.0)
        .padding(24.0);
    if s.messages.is_empty() {
        messages = messages.child(note("No messages yet", t));
    }
    let text_width = (width - 72.0).max(100.0);
    for message in &s.messages {
        for row in message_rows(message, &s.open_blocks, t, text_width) {
            messages = messages.child(row);
        }
    }
    col()
        .key("convo")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(t.bg)
        .child(
            row()
                .w_full()
                .h(52.0)
                .px(24.0)
                .center_y()
                .fill(t.card)
                .child(text(title).font(type_::TITLE).color(t.text).max_lines(1)),
        )
        .child(
            messages
                .scroll(ScrollSpec::stick_bottom())
                .grow(1.0)
                .min_h(0.0),
        )
        .child(composer(s, t))
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok::theme(true);
    let mut sidebar = col()
        .key("sidebar")
        .w(220.0)
        .h_full()
        .padding(8.0)
        .gap(2.0)
        .fill(t.card)
        .scroll(ScrollSpec::default());

    sidebar = sidebar.child(running_sessions(&s.running, t));
    sidebar = sidebar.child(projects_list(&s.projects, t));
    if !s.pending.is_empty() && s.running.is_empty() && s.projects.is_empty() {
        sidebar = sidebar.child(note("Loading…", t));
    }
    if let Some(error) = &s.error {
        sidebar = sidebar.child(note(error, t));
    }

    let (window_width, _) = cx.window_size();
    let main = match &s.open_session {
        Some(session_id) => session_view(s, session_id, t, window_width - 220.0),
        None => el().key("main").grow(1.0).h_full(),
    };

    row()
        .w_full()
        .h_full()
        .fill(t.bg)
        .child(sidebar)
        .child(main)
}

fn main() {
    let password = std::env::var("OPENCODE_SERVER_PASSWORD")
        .expect("OPENCODE_SERVER_PASSWORD must be set");
    let client = OpencodeClient::new_with_password(HOST, PORT, &password);
    AppSpec {
        setup: Some(setup),
        poll: Some(poll),
        ..AppSpec::without_init("EchoChamber", (960.0, 640.0), view)
    }
    .with_init(move || State::new(EchochamberClient::new(client)))
    .run();
}
