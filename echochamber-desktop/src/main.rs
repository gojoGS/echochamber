use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use echo_sdk::client::EchochamberClient;
use opencode_sdk::{
    ContentKind, MessageContent, MessageKind, OpencodeClient, Project, Session, SessionMessage,
};
use rune::tok::{self, Theme, type_};
use rune::{
    AppSpec, Cx, El, GrowthSpec, ScrollSpec, Span, TextEdit, Transition, Tx, Waker, col, el, row,
    text, text_input,
};
use rune_kit::syntax::{Highlighter, SyntaxTheme, lang_for_path};

const HOST: &str = "127.0.0.1";
const PORT: u16 = 4096;
const WORKERS: usize = 3;
/// How often the sidebar re-reads the server, in seconds.
const REFRESH_SECS: f64 = 2.0;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Request {
    Running,
    Projects,
    ProjectSessions(String),
    Session(String),
    Messages(String),
    Prompt { session: String, text: String },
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
    Group {
        parts: Vec<PartRef>,
        label: String,
    },
}

#[derive(Clone, Debug)]
struct ConversationRow {
    key: String,
    kind: ConversationRowKind,
}

struct Cmd {
    id: u64,
    request: Request,
}

enum Payload {
    Running(Vec<Session>),
    Projects(Vec<Project>),
    ProjectSessions {
        project_id: String,
        sessions: Vec<ProjectSession>,
    },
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
    expanded_projects: HashSet<String>,
    project_sessions: HashMap<String, Vec<ProjectSession>>,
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
            expanded_projects: HashSet::new(),
            project_sessions: HashMap::new(),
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
        Request::ProjectSessions(project_id) => {
            let sessions = client
                .list_project_sessions(project_id)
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
                    s.enqueue(Request::Messages(session.clone()));
                }
                for project_id in s.expanded_projects.iter().cloned().collect::<Vec<_>>() {
                    s.request(Request::ProjectSessions(project_id));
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
        for project_id in s.expanded_projects.iter().cloned().collect::<Vec<_>>() {
            s.request(Request::ProjectSessions(project_id));
        }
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

fn toggle_project(s: &mut State, project_id: String) {
    if s.expanded_projects.remove(&project_id) {
        s.project_sessions.remove(&project_id);
    } else {
        s.expanded_projects.insert(project_id.clone());
        s.request(Request::ProjectSessions(project_id));
    }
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

fn projects_list(s: &State, t: Theme) -> El {
    let mut root = col();
    root = root.child(heading("Projects", t));
    if s.projects.is_empty() {
        root = root.child(note("No projects", t));
    }
    for project in &s.projects {
        let label = project
            .name
            .clone()
            .or_else(|| {
                std::path::Path::new(&project.canonical)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| project.canonical.clone());
        let id = project.id.clone();
        let open = s.expanded_projects.contains(&id);
        let toggle_id = id.clone();
        root = root.child(
            row()
                .key(format!("project-{}", project.id))
                .h(32.0)
                .px(10.0)
                .gap(6.0)
                .center_y()
                .radius(6.0)
                .child(
                    text(if open { "▾" } else { "▸" })
                        .font(type_::LABEL)
                        .color(t.text_secondary),
                )
                .child(
                    text(label)
                        .font(type_::BODY)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .max_lines(1),
                )
                .on_press(move |s: &mut State| toggle_project(s, toggle_id.clone())),
        );
        if !open {
            continue;
        }
        match s.project_sessions.get(&id) {
            None => root = root.child(note("Loading…", t)),
            Some(items) if items.is_empty() => root = root.child(note("No sessions", t)),
            Some(items) => {
                let mut nested = col().w_full().min_w(0.0).gap(2.0).padding(4.0);
                for ps in items {
                    let session_id = ps.session.id.clone();
                    let session_label = ps
                        .session
                        .title
                        .clone()
                        .unwrap_or_else(|| ps.session.id.clone());
                    nested = nested.child(
                        row()
                            .key(format!("project-session-{}-{}", id, ps.session.id))
                            .h(30.0)
                            .px(8.0)
                            .gap(6.0)
                            .center_y()
                            .radius(6.0)
                            .child(el().w(10.0).h(1.0))
                            .child(
                                text(session_label)
                                    .font(type_::BODY)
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

fn note(label: &str, t: Theme) -> El {
    row().padding(10.0).child(
        text(label.to_owned())
            .font(type_::LABEL)
            .color(t.text_secondary)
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
                    1 => span.italic = true,
                    2 => span.weight = Some(700.0),
                    _ => {
                        span.weight = Some(700.0);
                        span.italic = true;
                    }
                }
                spans.push(span);
                scan_inline_emphasis(line, line_offset, after_open, close, spans);
                index = close + open_len;
                continue;
            }
            index += run;
            continue;
        }
        index += line[index..].chars().next().map_or(1, char::len_utf8);
    }
}

fn extra_markdown_spans(body: &str, accent: rune::Color) -> Vec<Span> {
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
            let mut span = Span::new(line_offset + start, line_offset + end);
            span.color = Some(accent);
            span.weight = Some(600.0);
            spans.push(span);
            scan_start = end;
        }
        scan_inline_emphasis(line, line_offset, scan_start, line.len(), &mut spans);
    }
    spans
}

fn highlighted_text(key: String, body: &str, mono: bool, t: Theme, width: f32) -> El {
    let base = Highlighter::builtin().shared_spans(
        Some("markdown"),
        body,
        &SyntaxTheme::neutral(true),
        0,
    );
    let mut spans = base.to_vec();
    spans.extend(extra_markdown_spans(body, tok::accent(0, true)));
    let spans: Rc<[Span]> = rune::text::flatten_spans(&spans).into();
    let font = if mono {
        type_::BODY.mono().lh(17.0)
    } else {
        type_::BODY.lh(18.0)
    };
    text(body.to_owned())
        .key(key)
        .font(font)
        .color(t.text)
        .selectable(true)
        .wrap_anywhere()
        .spans_shared(spans)
        .w_full()
        .min_w(0.0)
        .max_w(width.max(80.0))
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

fn table_max_chars(width: f32) -> usize {
    let font = type_::BODY.mono().lh(17.0);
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

fn parse_table(lines: &[&str], start: usize, width: f32) -> Option<(String, usize)> {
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
        format_table(&header, &aligns, &rows, table_max_chars(width)),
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

fn message_parts(body: &str, width: f32) -> Vec<MessagePart> {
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
        if let Some((table, next)) = parse_table(&lines, index, width) {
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

fn highlighted(key: String, body: &str, t: Theme, width: f32) -> El {
    let parts = message_parts(body, width);
    if parts.len() == 1
        && let MessagePart::Text(text) = &parts[0]
    {
        return highlighted_text(key, text, false, t, width);
    }
    let mut root = col().w_full().min_w(0.0).gap(8.0);
    for (index, part) in parts.iter().enumerate() {
        let part_key = format!("{key}:{index}");
        root = root.child(match part {
            MessagePart::Text(text) => highlighted_text(part_key, text, false, t, width),
            MessagePart::Table(table) => highlighted_text(part_key, table, true, t, width),
        });
    }
    root
}

fn bubble(key: String, author: &str, body: &str, t: Theme, width: f32) -> El {
    let content_width = (width - 24.0).max(80.0);
    col()
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .padding(12.0)
        .radius(8.0)
        .fill(t.card)
        .child(text(author).font(type_::LABEL).color(t.text_secondary))
        .child(highlighted(key, body, t, content_width))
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

fn toggle_drawer(s: &mut State, key: String) {
    if !s.open_blocks.remove(&key) {
        s.open_blocks.insert(key);
    }
}

fn drawer_header(key: &str, label: String, open: bool, t: Theme) -> El {
    let toggle = key.to_owned();
    row()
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
        .on_press(move |s: &mut State| toggle_drawer(s, toggle.clone()))
}

/// A collapsed step. Its markdown body is built only while open so large groups stay cheap.
fn drawer(
    key: String,
    label: String,
    open: bool,
    t: Theme,
    width: f32,
    body: impl FnOnce() -> String,
) -> El {
    let header = drawer_header(&key, label, open, t);
    let mut block = col().w_full().min_w(0.0).gap(4.0).child(header);
    if open {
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
                    .child(highlighted(format!("md-{key}"), &body, t, body_width)),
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

fn conversation_descriptors(messages: &[SessionMessage]) -> Vec<ConversationRow> {
    let mut rows = Vec::new();
    let mut pending: Vec<PartRef> = Vec::new();
    let mut pending_key: Option<String> = None;

    for (message_index, message) in messages.iter().enumerate() {
        match message.kind {
            MessageKind::User => {
                flush_pending(&mut rows, messages, &mut pending, &mut pending_key);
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
                        }
                        ContentKind::Other => {}
                    }
                }
            }
            _ => {}
        }
    }
    flush_pending(&mut rows, messages, &mut pending, &mut pending_key);
    rows
}

fn conversation_row(
    s: &State,
    descriptor: &ConversationRow,
    t: Theme,
    width: f32,
) -> El {
    match &descriptor.kind {
        ConversationRowKind::User { message } => s
            .messages
            .get(*message)
            .and_then(|message| message.text.as_deref())
            .map(|body| bubble(descriptor.key.clone(), "You", body, t, width))
            .unwrap_or_else(|| el().key(format!("missing-{}", descriptor.key))),
        ConversationRowKind::AssistantText { message, part } => s
            .messages
            .get(*message)
            .and_then(|message| message.content.get(*part))
            .and_then(|part| part.text.as_deref())
            .map(|body| bubble(descriptor.key.clone(), "Assistant", body, t, width))
            .unwrap_or_else(|| el().key(format!("missing-{}", descriptor.key))),
        ConversationRowKind::Group { parts, label } => {
            let open = s.open_blocks.contains(&descriptor.key);
            let header = drawer_header(&descriptor.key, label.clone(), open, t);
            let mut block = col().w_full().min_w(0.0).gap(4.0).child(header);
            if open {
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
                    match part.kind {
                        ContentKind::Reasoning => {
                            let body = part.text.clone();
                            steps = steps.child(drawer(
                                step_key,
                                "Thinking".to_owned(),
                                step_open,
                                t,
                                step_width,
                                move || body.unwrap_or_default(),
                            ));
                        }
                        ContentKind::Tool => {
                            let label = tool_label(part);
                            steps = steps.child(drawer(
                                step_key,
                                label,
                                step_open,
                                t,
                                step_width,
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

fn messages_view(s: &State, t: Theme, width: f32) -> El {
    let scroll = col()
        .key("messages-scroll")
        .w(width)
        .min_w(0.0)
        .shrink()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::stick_bottom());
    if s.messages.is_empty() {
        return scroll.child(
            col()
                .key("messages")
                .w_full()
                .min_w(0.0)
                .padding(24.0)
                .child(note("No messages yet", t)),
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
                Some(descriptor) => conversation_row(s, descriptor, t, text_width),
                None => el(),
            },
        );
    scroll.child(rows)
}

fn composer(s: &State, t: Theme) -> El {
    let spans = Highlighter::builtin().shared_spans(
        Some("markdown"),
        &s.composer.text,
        &SyntaxTheme::neutral(true),
        0,
    );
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
        .spans_shared(spans)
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
        .child(messages_view(s, t, width))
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
    sidebar = sidebar.child(projects_list(s, t));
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

    // Explicit `transition` registers Rune's layer-effects hook. The default presence fade
    // (opacity on mounts/unmounts) emits an isolated `Kind::Layer` without registering it.
    row()
        .transition(Transition::opacity())
        .w_full()
        .h_full()
        .fill(t.bg)
        .child(sidebar)
        .child(main)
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
    .run();
}

