use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use echo_sdk::client::EchochamberClient;
use opencode_sdk::{OpencodeClient, Project, Session};
use rune::tok::{self, Theme, type_};
use rune::{AppSpec, Cx, El, PropId, ScrollSpec, Tx, Waker, col, el, row, text, theme};

const HOST: &str = "127.0.0.1";
const PORT: u16 = 4096;
const PASSWORD: &str = "REDACTED";
const WORKERS: usize = 3;
/// How often the sidebar re-reads the server, in seconds.
const REFRESH_SECS: f64 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Request {
    Running,
    Projects,
}

struct Cmd {
    id: u64,
    request: Request,
}

enum Payload {
    Running(Vec<Session>),
    Projects(Vec<Project>),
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
            error: None,
        }
    }

    fn request(&mut self, request: Request) {
        if self.pending.values().any(|pending| *pending == request) {
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.pending.insert(id, request);
        if self.cmd_tx.send(Cmd { id, request }).is_err() {
            self.pending.remove(&id);
            self.error = Some("worker pool stopped".to_owned());
        }
    }
}

fn dispatch(client: &EchochamberClient, request: Request) -> Result<Payload, String> {
    match request {
        Request::Running => client
            .list_running()
            .map(Payload::Running)
            .map_err(|error| error.to_string()),
        Request::Projects => client
            .list_projects()
            .map(Payload::Projects)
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
        let result = dispatch(&client, cmd.request);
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

fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    while let Ok(res) = s.res_rx.try_recv() {
        changed = true;
        s.pending.remove(&res.cmd.id);
        match res.result {
            Ok(Payload::Running(running)) => {
                s.running = running;
                s.error = None;
            }
            Ok(Payload::Projects(projects)) => {
                s.projects = projects;
                s.error = None;
            }
            Err(error) => s.error = Some(error),
        }
    }

    // Rune draws no frames at rest, so arm the next refresh with the runtime; otherwise a
    // session started outside the client would never reach the sidebar.
    if now - s.last_refresh >= REFRESH_SECS {
        s.last_refresh = now;
        s.request(Request::Running);
        s.request(Request::Projects);
    }
    tx.wake_at(s.last_refresh + REFRESH_SECS);

    changed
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
        root = root.child(note("No runnig sessions", t));
    }

    for session in running {
        let label = session.title.clone().unwrap_or_else(|| session.id.clone());
        let new_item = item(format!("session-{}", session.id), label, t);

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

fn view(s: &State, _: &mut Cx<State>) -> El {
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

    row()
        .w_full()
        .h_full()
        .fill(t.bg)
        .child(sidebar)
        .child(el().key("main").grow(1.0).h_full())
}

fn main() {
    let client = OpencodeClient::new_with_password(HOST, PORT, PASSWORD);
    AppSpec {
        setup: Some(setup),
        poll: Some(poll),
        ..AppSpec::without_init("EchoChamber", (960.0, 640.0), view)
    }
    .with_init(move || State::new(EchochamberClient::new(client)))
    .run();
}
