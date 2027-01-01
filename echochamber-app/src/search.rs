//! Unified search: sessions, commands, projects and archived sessions.

use rune::{ScrollSpec, TextEdit, col, el, row, text, Tx};

use crate::*;

#[derive(Default)]
pub(crate) struct SearchState {
    pub open: bool,
    pub query: TextEdit,
    pub scope: SearchScope,
    pub project_filter: Option<String>,
    pub selected: usize,
    pub sessions: Vec<Session>,
    pub loading: bool,
    pub error: Option<String>,
    pub files: Vec<FileSystemEntry>,
    pub files_query: String,
    pub files_loading: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum SearchScope {
    #[default]
    All,
    Sessions,
    Files,
    Commands,
    Projects,
    Archived,
}

impl SearchScope {
    const ALL: [Self; 6] = [
        Self::All,
        Self::Sessions,
        Self::Files,
        Self::Commands,
        Self::Projects,
        Self::Archived,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Sessions => "Sessions",
            Self::Files => "Files",
            Self::Commands => "Commands",
            Self::Projects => "Projects",
            Self::Archived => "Archived",
        }
    }
}

#[derive(Clone, Debug)]
enum SearchAction {
    Session(String),
    Target {
        session: String,
        target: String,
        query: String,
    },
    Draft,
    Queued {
        session: String,
        item: String,
    },
    File {
        directory: Option<String>,
        path: String,
    },
    Setting(&'static str, f32),
    Project(String),
    Builtin(&'static str),
    Extra(&'static str),
}

#[derive(Clone, Debug)]
struct SearchResult {
    title: String,
    detail: String,
    action: SearchAction,
    rank: i32,
}

fn match_rank(query: &str, values: &[&str]) -> i32 {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return 0;
    }
    let mut best = 0;
    for value in values {
        let lowered = value.to_lowercase();
        let score = if lowered == query {
            100
        } else if lowered.starts_with(&query) {
            80
        } else if lowered
            .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
            .any(|word| word == query)
        {
            65
        } else if lowered.contains(&query) {
            45
        } else {
            0
        };
        best = best.max(score);
    }
    best
}

fn finish(mut out: Vec<SearchResult>) -> Vec<SearchResult> {
    out.sort_by(|a, b| b.rank.cmp(&a.rank));
    out.truncate(120);
    out
}

const EXTRA_COMMANDS: &[(&str, &str, &str)] = &[
    (
        "files",
        "Open files panel",
        "Browse project files and preview HTML, PDF, Office and media",
    ),
    (
        "review",
        "Open change review",
        "Per-file diffs, line comments, apply/revert and reveal",
    ),
    (
        "new-draft",
        "New draft tab",
        "Start a new draft session in a tab",
    ),
    (
        "reopen-tab",
        "Reopen closed tab",
        "Restore the most recently closed tab and its draft",
    ),
    (
        "reopen-window",
        "Reopen closed window",
        "Restore tabs from the most recently closed window",
    ),
];

pub(crate) fn open_search(s: &mut State, tx: &mut Tx) {
    close_session_dialogs(s);
    s.features.search.open = true;
    s.features.search.selected = 0;
    s.features.search.query = TextEdit::default();
    s.features.search.project_filter = None;
    s.features.search.error = None;
    s.features.search.files.clear();
    s.features.search.files_query.clear();
    s.features.search.files_loading = false;
    if s.features.search.sessions.is_empty() {
        s.features.search.loading = true;
        s.enqueue(Request::SearchSessions);
    }
    tx.focus_when_shown("unified-search-input", false);
}

pub(crate) fn close_search(s: &mut State) {
    s.features.search.open = false;
    s.features.search.query = TextEdit::default();
    s.features.search.project_filter = None;
    s.features.search.selected = 0;
    s.features.search.error = None;
}

pub(crate) fn handle_sessions(s: &mut State, sessions: Vec<Session>) -> bool {
    s.features.search.sessions = sessions;
    s.features.search.loading = false;
    s.features.search.error = None;
    s.features.search.selected = 0;
    true
}

pub(crate) fn handle_error(s: &mut State, error: String) -> bool {
    s.features.search.loading = false;
    s.features.search.error = Some(error);
    true
}

pub(crate) fn handle_files(
    s: &mut State,
    query: String,
    entries: Vec<FileSystemEntry>,
) -> bool {
    if s.features.search.query.text.trim() != query || !s.features.search.open {
        return false;
    }
    s.features.search.files = entries;
    s.features.search.files_query = query;
    s.features.search.files_loading = false;
    s.features.search.selected = 0;
    true
}

pub(crate) fn handle_files_error(s: &mut State, _error: String) -> bool {
    if s.features.search.files_loading {
        s.features.search.files_loading = false;
        return true;
    }
    false
}

pub(crate) fn request_files(s: &mut State) {
    let query = s.features.search.query.text.trim().to_owned();
    if query.is_empty() {
        if !s.features.search.files.is_empty() || !s.features.search.files_query.is_empty() {
            s.features.search.files.clear();
            s.features.search.files_query.clear();
            s.features.search.files_loading = false;
            return;
        }
        return;
    }
    if s.features.search.files_query == query {
        return;
    }
    let directory = current_session_directory(s).or_else(|| {
        s.features
            .review
            .directory
            .clone()
            .or_else(|| s.features.files.directory.clone())
    });
    s.features.search.files_query = query.clone();
    s.features.search.files_loading = true;
    s.enqueue(Request::FindFiles { directory, query });
}

const SETTINGS_ENTRIES: &[(&str, &str, &str, f32)] = &[
    (
        "appearance",
        "Settings: Appearance",
        "Theme, dark mode, fonts and text sizes",
        0.0,
    ),
    (
        "text-size",
        "Settings: Text size",
        "UI, conversation and composer text size",
        360.0,
    ),
    (
        "fonts",
        "Settings: Fonts",
        "UI, conversation, composer and monospace fonts",
        620.0,
    ),
    (
        "device-pairing",
        "Settings: Device pairing",
        "Pair another device with a QR code",
        900.0,
    ),
    (
        "shortcuts",
        "Settings: Keyboard shortcuts",
        "Bind keys for sending, quoting, navigating and commands",
        1080.0,
    ),
    (
        "markdown",
        "Settings: Markdown",
        "Render or highlight markdown in conversations",
        140.0,
    ),
    (
        "servers",
        "Settings: Servers",
        "Local, remote and paired server connections",
        0.0,
    ),
    (
        "pair",
        "Settings: Pair device",
        "Show QR code and credentials for mobile pairing",
        900.0,
    ),
    (
        "permissions",
        "Settings: Permissions",
        "Tool permission prompts and saved permissions",
        0.0,
    ),
];

fn search_session_title(s: &State, id: &str) -> String {
    s.session
        .as_ref()
        .filter(|session| session.id == id)
        .and_then(|session| session.title.clone())
        .or_else(|| {
            s.features
                .search
                .sessions
                .iter()
                .find(|session| session.id == id)
                .and_then(|session| session.title.clone())
        })
        .or_else(|| s.session_meta.get(id).and_then(|meta| meta.title.clone()))
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| id.to_owned())
}

fn snippet_around(text: &str, query: &str) -> String {
    let lower = text.to_lowercase();
    let needle = query.to_lowercase();
    let Some(position) = lower.find(&needle) else {
        return text.chars().take(120).collect();
    };
    let char_index = lower[..position].chars().count();
    let start = char_index.saturating_sub(40);
    let snippet: String = text.chars().skip(start).take(160).collect();
    snippet.replace('\n', " ")
}

fn query_matches(query: &str, values: &[&str]) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    let query = query.to_lowercase();
    values
        .iter()
        .any(|value| value.to_lowercase().contains(&query))
}

fn session_archived(s: &State, session: &Session) -> bool {
    session.time.archived.is_some()
        || s.session_meta
            .get(&session.id)
            .is_some_and(|meta| meta.archived)
        || project_is_archived(s, &session.project_id)
}

fn session_in_project(s: &State, session: &Session, project_id: &str) -> bool {
    if session.project_id == project_id {
        return true;
    }
    s.session_meta
        .get(&session.id)
        .is_some_and(|meta| meta.project_id == project_id)
}

fn results(s: &State) -> Vec<SearchResult> {
    let search = &s.features.search;
    let query = search.query.text.as_str();
    let mut out = Vec::new();
    let include_sessions = matches!(
        search.scope,
        SearchScope::All | SearchScope::Sessions | SearchScope::Archived
    );
    if include_sessions {
        let mut sessions: Vec<&Session> = match search.scope {
            SearchScope::Archived => search
                .sessions
                .iter()
                .filter(|session| session_archived(s, session))
                .collect(),
            SearchScope::Sessions => search.sessions.iter().collect(),
            _ => search
                .sessions
                .iter()
                .filter(|session| !session_archived(s, session))
                .collect(),
        };
        if let Some(project_id) = search.project_filter.as_deref() {
            sessions.retain(|session| session_in_project(s, session, project_id));
        }
        if search.sessions.is_empty() && !search.loading {
            if let Some(session) = &s.session {
                sessions.push(session);
            }
        }
        sessions.sort_by(|a, b| {
            let a_archived = session_archived(s, a);
            let b_archived = session_archived(s, b);
            a_archived
                .cmp(&b_archived)
                .then_with(|| b.time.updated.total_cmp(&a.time.updated))
                .then_with(|| a.id.cmp(&b.id))
        });
        for session in sessions {
            let title = session
                .title
                .clone()
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| "Untitled session".to_owned());
            let directory = session.location.directory.as_str();
            if !query_matches(query, &[&title, &session.id, directory]) {
                continue;
            }
            let detail = if session_archived(s, session) {
                format!("Archived · {directory}")
            } else {
                directory.to_owned()
            };
            let rank = match_rank(query, &[&title, &session.id, directory]);
            out.push(SearchResult {
                title,
                detail,
                action: SearchAction::Session(session.id.clone()),
                rank,
            });
            if out.len() >= 120 {
                return finish(out);
            }
        }
    }
    let query_trim = query.trim();
    if matches!(search.scope, SearchScope::All | SearchScope::Sessions)
        && !query_trim.is_empty()
    {
        let mut scanned: Vec<String> = Vec::new();
        if let Some(open_id) = s.open_session.clone() {
            scanned.push(open_id.clone());
            let session_title = search_session_title(s, &open_id);
            for item in crate::find_results(&s.messages, query_trim) {
                let rank = match_rank(
                    query_trim,
                    &[&item.title, &item.snippet, &session_title],
                );
                out.push(SearchResult {
                    title: format!("{session_title} · {}", item.title),
                    detail: item.snippet,
                    action: SearchAction::Target {
                        session: open_id.clone(),
                        target: item.target,
                        query: query_trim.to_owned(),
                    },
                    rank,
                });
                if out.len() >= 120 {
                    return finish(out);
                }
            }
            if s.composer.text.to_lowercase().contains(&query_trim.to_lowercase()) {
                out.push(SearchResult {
                    title: format!("Draft · {session_title}"),
                    detail: snippet_around(&s.composer.text, query_trim),
                    action: SearchAction::Draft,
                    rank: match_rank(query_trim, &[&s.composer.text]),
                });
            }
        }
        for (session_id, cached) in &s.message_cache {
            if scanned.contains(session_id) {
                continue;
            }
            if matches!(search.scope, SearchScope::Sessions)
                || !s
                    .session_meta
                    .get(session_id)
                    .is_some_and(|meta| meta.archived)
            {
                let session_title = search_session_title(s, session_id);
                for item in crate::find_results(&cached.messages, query_trim) {
                    let rank = match_rank(
                        query_trim,
                        &[&item.title, &item.snippet, &session_title],
                    );
                    out.push(SearchResult {
                        title: format!("{session_title} · {}", item.title),
                        detail: item.snippet,
                        action: SearchAction::Target {
                            session: session_id.clone(),
                            target: item.target,
                            query: query_trim.to_owned(),
                        },
                        rank,
                    });
                    if out.len() >= 120 {
                        return finish(out);
                    }
                }
            }
        }
        for item in &s.features.inbox {
            let body = item
                .payload
                .get("metadata")
                .and_then(|metadata| metadata.get("displayText"))
                .and_then(Value::as_str)
                .or_else(|| item.payload.get("text").and_then(Value::as_str))
                .unwrap_or("");
            if body.to_lowercase().contains(&query_trim.to_lowercase()) {
                let session_title = search_session_title(s, &item.session_id);
                out.push(SearchResult {
                    title: format!("Queued · {session_title}"),
                    detail: snippet_around(body, query_trim),
                    action: SearchAction::Queued {
                        session: item.session_id.clone(),
                        item: item.id.clone(),
                    },
                    rank: match_rank(query_trim, &[body, &session_title]),
                });
                if out.len() >= 120 {
                    return finish(out);
                }
            }
        }
    }
    let include_projects = matches!(search.scope, SearchScope::Projects)
        || (matches!(search.scope, SearchScope::All)
            && !query.trim().is_empty()
            && search.project_filter.is_none());
    if include_projects {
        for project in ordered_projects(s) {
            let label = project_label(project);
            if !query_matches(query, &[&label, &project.canonical, &project.id]) {
                continue;
            }
            let rank = match_rank(query, &[&label, &project.canonical, &project.id]);
            out.push(SearchResult {
                title: label,
                detail: project.canonical.clone(),
                action: SearchAction::Project(project.id.clone()),
                rank,
            });
            if out.len() >= 120 {
                return finish(out);
            }
        }
    }
    if matches!(search.scope, SearchScope::All | SearchScope::Files) && !query_trim.is_empty() {
        let directory = current_session_directory(s)
            .or_else(|| s.features.files.directory.clone())
            .or_else(|| ordered_projects(s).first().map(|project| project.canonical.clone()));
        let mut seen: Vec<String> = Vec::new();
        if search.files_query == query_trim {
            for entry in &search.files {
                if !seen.contains(&entry.path) {
                    seen.push(entry.path.clone());
                }
                let name = entry
                    .path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&entry.path)
                    .to_owned();
                let rank = match_rank(query, &[&name, &entry.path]);
                out.push(SearchResult {
                    title: name,
                    detail: entry.path.clone(),
                    action: SearchAction::File {
                        directory: directory.clone(),
                        path: entry.path.clone(),
                    },
                    rank,
                });
                if out.len() >= 120 {
                    return finish(out);
                }
            }
        }
        for entries in s.features.files.entries.values() {
            for entry in entries {
                if matches!(entry.kind, FileSystemKind::Directory) {
                    continue;
                }
                if query_matches(query, &[&entry.path]) && !seen.contains(&entry.path) {
                    seen.push(entry.path.clone());
                    let name = entry
                        .path
                        .rsplit('/')
                        .next()
                        .unwrap_or(&entry.path)
                        .to_owned();
                    let rank = match_rank(query, &[&name, &entry.path]);
                    out.push(SearchResult {
                        title: name,
                        detail: entry.path.clone(),
                        action: SearchAction::File {
                            directory: directory.clone(),
                            path: entry.path.clone(),
                        },
                        rank,
                    });
                    if out.len() >= 120 {
                        return finish(out);
                    }
                }
            }
        }
    }
    if matches!(search.scope, SearchScope::Files) && query_trim.is_empty() {
        for (directory, path) in &s.features.files.recent {
            let name = path.rsplit('/').next().unwrap_or(path).to_owned();
            out.push(SearchResult {
                title: format!("Recent · {name}"),
                detail: path.clone(),
                action: SearchAction::File {
                    directory: Some(directory.clone()),
                    path: path.clone(),
                },
                rank: 0,
            });
        }
    }
    if matches!(search.scope, SearchScope::All) && !query_trim.is_empty() {
        for (id, title, detail, scroll) in SETTINGS_ENTRIES {
            if query_matches(query, &[id, title, detail]) {
                let rank = match_rank(query, &[id, title, detail]);
                out.push(SearchResult {
                    title: (*title).to_owned(),
                    detail: (*detail).to_owned(),
                    action: SearchAction::Setting(id, *scroll),
                    rank,
                });
                if out.len() >= 120 {
                    return finish(out);
                }
            }
        }
    }
    if matches!(search.scope, SearchScope::All | SearchScope::Commands) {
        for command in BUILTIN_COMMANDS {
            if !query_matches(query, &[command.name, command.description]) {
                continue;
            }
            let rank = match_rank(query, &[command.name, command.description]);
            out.push(SearchResult {
                title: format!("/{}", command.name),
                detail: command.description.to_owned(),
                action: SearchAction::Builtin(command.name),
                rank,
            });
        }
        for (id, title, detail) in EXTRA_COMMANDS {
            if !query_matches(query, &[id, title, detail]) {
                continue;
            }
            let rank = match_rank(query, &[id, title, detail]);
            out.push(SearchResult {
                title: (*title).to_owned(),
                detail: (*detail).to_owned(),
                action: SearchAction::Extra(id),
                rank,
            });
        }
    }
    finish(out)
}

fn execute_result(s: &mut State, result: &SearchResult, tx: &mut Tx) {
    match &result.action {
        SearchAction::Session(id) => {
            let archived = s.features.search.sessions.iter().any(|session| {
                session.id == *id
                    && (session.time.archived.is_some()
                        || s.session_meta
                            .get(&session.id)
                            .is_some_and(|meta| meta.archived))
            }) || s
                .session_meta
                .get(id)
                .is_some_and(|meta| meta.archived);
            if archived {
                crate::archive_session(s, id, false);
            }
            close_search(s);
            open_session(s, id.clone());
        }
        SearchAction::Target {
            session,
            target,
            query,
        } => {
            close_search(s);
            let same = s.open_session.as_deref() == Some(session.as_str());
            if !same {
                open_session(s, session.clone());
            }
            let has_target = crate::conversation_targets(&s.messages, &s.open_blocks)
                .iter()
                .any(|candidate| candidate == target);
            if has_target {
                crate::jump_to_target(s, tx, target.clone());
            } else {
                s.find_open = true;
                s.find_edit = TextEdit::new(query.clone());
                tx.focus_when_shown("session-find-input", false);
            }
        }
        SearchAction::Draft => {
            close_search(s);
            tx.focus("composer", true);
        }
        SearchAction::Queued { session, item } => {
            close_search(s);
            if s.open_session.as_deref() != Some(session.as_str()) {
                open_session(s, session.clone());
            }
            s.notice = Some(format!("Queued prompt {item} shown in inbox"));
        }
        SearchAction::File { directory, path } => {
            close_search(s);
            let directory = directory.clone().or_else(|| {
                current_session_directory(s)
                    .or_else(|| ordered_projects(s).first().map(|project| project.canonical.clone()))
            });
            if let Some(directory) = directory {
                s.features.files.reveal_path = Some(format!("{directory}::{path}"));
                files::open_files_panel(s, Some(directory));
            }
        }
        SearchAction::Setting(id, scroll) => {
            close_search(s);
            s.show_settings = true;
            s.command_palette_open = false;
            if *id == "pair" || *id == "device-pairing" {
                s.show_pair = true;
            }
            tx.scroll_to_y("settings-scroll", *scroll);
        }
        SearchAction::Project(id) => {
            close_search(s);
            if let Some(project) = s.projects.iter().find(|project| project.id == *id).cloned() {
                let label = project_label(&project);
                if !s.expanded_projects.contains(&project.id) {
                    toggle_project(s, project.id.clone());
                } else {
                    s.request_project_sessions(&project.id);
                }
                s.notice = Some(format!("Showing project {label}"));
            }
        }
        SearchAction::Builtin(name) => {
            close_search(s);
            execute_builtin_command(s, name, "", tx);
        }
        SearchAction::Extra(id) => {
            close_search(s);
            match *id {
                "files" => files::open_files_panel(s, None),
                "review" => review::open_review_panel(s),
                "new-draft" => tabs::new_draft_tab(s),
                "reopen-tab" => {
                    if !tabs::reopen_closed_tab(s) {
                        s.notice = Some("No closed tab to reopen".to_owned());
                    }
                }
                "reopen-window" => {
                    if !tabs::reopen_closed_window(s) {
                        s.notice = Some("No closed window to reopen".to_owned());
                    }
                }
                _ => {}
            }
        }
    }
}

pub(crate) fn handle_key(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    match event.key {
        Key::Escape => {
            close_search(s);
            true
        }
        Key::Tab => {
            let scopes = SearchScope::ALL;
            let index = scopes
                .iter()
                .position(|scope| *scope == s.features.search.scope)
                .unwrap_or(0);
            let delta = if event.mods.shift {
                scopes.len() - 1
            } else {
                1
            };
            s.features.search.scope = scopes[(index + delta) % scopes.len()];
            s.features.search.selected = 0;
            true
        }
        Key::Down => {
            let count = results(s).len();
            if count > 0 {
                s.features.search.selected = (s.features.search.selected + 1).min(count - 1);
            }
            true
        }
        Key::Up => {
            s.features.search.selected = s.features.search.selected.saturating_sub(1);
            true
        }
        Key::Enter => {
            let list = results(s);
            if let Some(result) = list.get(
                s.features
                    .search
                    .selected
                    .min(list.len().saturating_sub(1)),
            ) {
                execute_result(s, result, tx);
            }
            true
        }
        _ => {
            let _ = tx;
            false
        }
    }
}

pub(crate) fn search_overlay(s: &State, l: Look, ww: f32, wh: f32) -> Option<El> {
    if !s.features.search.open {
        return None;
    }
    let t = l.theme.t;
    let search = &s.features.search;
    let mut root = modal_root("unified-search-overlay", "Search", l, ww, wh);
    let panel = modal_panel(
        "unified-search-dialog",
        l,
        ww,
        wh,
        (ww - 100.0).max(360.0).min(720.0),
        (wh - 100.0).max(300.0).min(660.0),
    );
    let header = modal_header("unified-search", "Search", l, "unified-search-close", |s| {
        close_search(s)
    });
    let mut scopes = row()
        .key("unified-search-scopes")
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .scroll_x();
    for scope in SearchScope::ALL {
        let active = search.scope == scope;
        scopes = scopes.child(
            el().key(format!("unified-search-scope-{}", scope.label().to_lowercase().replace(' ', "-")))
                .role("button")
                .label(format!("Search {}", scope.label()))
                .min_h(26.0)
                .px(8.0)
                .center()
                .radius(5.0)
                .fill(if active {
                    l.theme.accent.alpha(0.18)
                } else {
                    t.hover
                })
                .border(1.0, if active { l.theme.accent } else { t.card_border })
                .focusable(true)
                .child(
                    text(scope.label())
                        .font(l.styles.ui_label)
                        .color(if active { t.text } else { t.text_secondary }),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.features.search.scope = scope;
                    s.features.search.selected = 0;
                    request_files(s);
                }),
        );
    }
    let mut project_filters = row()
        .key("unified-search-project-filters")
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .scroll_x();
    if matches!(
        search.scope,
        SearchScope::All | SearchScope::Sessions | SearchScope::Archived
    ) {
        let all_active = search.project_filter.is_none();
        project_filters = project_filters.child(
            el().key("unified-search-project-all")
                .role("button")
                .label("Filter sessions: All projects")
                .min_h(24.0)
                .px(8.0)
                .center()
                .radius(5.0)
                .fill(if all_active {
                    l.theme.accent.alpha(0.18)
                } else {
                    t.hover
                })
                .border(1.0, if all_active { l.theme.accent } else { t.card_border })
                .focusable(true)
                .child(
                    text("All projects")
                        .font(l.styles.ui_label)
                        .color(if all_active { t.text } else { t.text_secondary }),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.features.search.project_filter = None;
                    s.features.search.selected = 0;
                }),
        );
        let projects: Vec<(String, String)> = ordered_projects(s)
            .iter()
            .map(|project| (project.id.clone(), project_label(project)))
            .collect();
        for (id, label) in projects {
            let active = search.project_filter.as_deref() == Some(id.as_str());
            let filter_id = id.clone();
            project_filters = project_filters.child(
                el().key(format!("unified-search-project-{id}"))
                    .role("button")
                    .label(format!("Filter sessions: {label}"))
                    .min_h(24.0)
                    .px(8.0)
                    .center()
                    .radius(5.0)
                    .fill(if active {
                        l.theme.accent.alpha(0.18)
                    } else {
                        t.hover
                    })
                    .border(1.0, if active { l.theme.accent } else { t.card_border })
                    .focusable(true)
                    .child(
                        text(label)
                            .font(l.styles.ui_label)
                            .color(if active { t.text } else { t.text_secondary }),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.features.search.project_filter = Some(filter_id.clone());
                        s.features.search.selected = 0;
                    }),
            );
        }
    }
    let input = text_input(&search.query, l.styles.ui_body)
        .key("unified-search-input")
        .label("Search sessions and commands")
        .placeholder("Search sessions, projects and commands…", t.text_secondary)
        .color(t.text)
        .single_line()
        .w_full()
        .min_w(0.0)
        .h(36.0)
        .padding(8.0)
        .radius(6.0)
        .fill(t.bg)
        .border(1.0, t.card_border)
        .on_edit(|s: &mut State| {
            request_files(s);
            &mut s.features.search.query
        })
        .on_submit(|s: &mut State, tx: &mut Tx| {
            let list = results(s);
            if let Some(result) = list.get(
                s.features
                    .search
                    .selected
                    .min(list.len().saturating_sub(1)),
            ) {
                execute_result(s, result, tx);
            }
        });
    let mut panel = panel.child(header).child(scopes).child(project_filters).child(input);
    if search.loading && search.sessions.is_empty() {
        panel = panel.child(note("Searching sessions…", l));
    }
    if search.files_loading && !search.query.text.trim().is_empty() {
        panel = panel.child(note("Searching files…", l));
    }
    if let Some(error) = &search.error {
        panel = panel.child(
            text(error.clone())
                .font(l.styles.ui_label)
                .color(error_color(l.theme.dark))
                .wrap_anywhere(),
        );
    }
    let list = results(s);
    if list.is_empty() {
        panel = panel.child(note(
            if search.query.text.trim().is_empty() {
                "No items"
            } else {
                "No matches"
            },
            l,
        ));
    } else {
        let mut rows = col()
            .key("unified-search-results")
            .w_full()
            .min_w(0.0)
            .gap(2.0);
        for (index, result) in list.iter().enumerate() {
            let selected = index == search.selected;
            let action = result.action.clone();
            let row_el = row()
                .key(format!("unified-search-result-{index}"))
                .role("button")
                .label(format!("Open {}", result.title))
                .w_full()
                .min_w(0.0)
                .min_h(38.0)
                .px(10.0)
                .py(6.0)
                .gap(10.0)
                .center_y()
                .radius(6.0)
                .fill(if selected { t.hover } else { t.bg })
                .hover(t.hover)
                .focusable(true)
                .child(
                    text(result.title.clone())
                        .font(l.styles.ui_body)
                        .color(t.text)
                        .max_lines(1)
                        .truncate(),
                )
                .child(
                    text(result.detail.clone())
                        .font(l.styles.ui_label)
                        .color(t.text_secondary)
                        .grow(1.0)
                        .min_w(0.0)
                        .max_lines(1)
                        .truncate(),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    let result = SearchResult {
                        title: String::new(),
                        detail: String::new(),
                        action: action.clone(),
                        rank: 0,
                    };
                    execute_result(s, &result, tx);
                });
            rows = rows.child(row_el);
        }
        panel = panel.child(
            col()
                .key("unified-search-scroll")
                .w_full()
                .min_w(0.0)
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(rows),
        );
    }
    root = root.child(panel);
    Some(root)
}

fn note(label: &str, l: Look) -> El {
    text(label.to_owned())
        .font(l.styles.ui_label)
        .color(l.theme.t.text_secondary)
}
