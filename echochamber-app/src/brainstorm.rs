//! Brainstorming workspace: a canvas graph of sessions linked by fork provenance.

use std::collections::{HashMap, VecDeque};

use opencode_sdk::{Session, SessionContextUsage, SessionOutcome};
use rune::{Drag, El, Mods, Phase, Shape, Tx, col, el, icon, row, text};

use crate::*;

const NODE_W: f32 = 248.0;
const NODE_H: f32 = 104.0;
const PAD: f32 = 32.0;
const GAP_X: f32 = 72.0;
const GAP_Y: f32 = 28.0;
const FORK_DRAG_THRESHOLD: f32 = 12.0;

#[derive(Default)]
pub(crate) struct BrainstormState {
    pub open: bool,
    pub loaded: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub sessions: Vec<Session>,
    pub usage: HashMap<String, SessionContextUsage>,
    /// Canvas positions chosen for sessions dropped by a canvas fork gesture.
    pub positions: HashMap<String, [f32; 2]>,
    /// Session whose connected fork component is shown; `None` shows every loaded session.
    pub focus: Option<String>,
    pub drag: Option<BrainstormDrag>,
    pub pending_fork: Option<BrainstormPendingFork>,
}

pub(crate) struct BrainstormDrag {
    pub source: String,
    pub origin: [f32; 2],
    pub dx: f32,
    pub dy: f32,
    pub ctrl: bool,
    pub moved: bool,
}

pub(crate) struct BrainstormPendingFork {
    pub source: String,
    pub position: [f32; 2],
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BrainstormPlacement {
    pub session: usize,
    pub id: String,
    pub x: f32,
    pub y: f32,
    pub depth: usize,
}

pub(crate) fn open_brainstorm(s: &mut State) {
    s.show_settings = false;
    s.mobile_drawer_open = false;
    s.brainstorm.open = true;
    s.brainstorm.focus = s.open_session.clone();
    s.brainstorm.drag = None;
    s.brainstorm.error = None;
    s.brainstorm.loading = true;
    s.autocomplete.close_popup();
    s.session_options.close_popup();
    s.attachment_menu_open = false;
    close_session_dialogs(s);
    request_brainstorm_refresh(s);
}

pub(crate) fn close_brainstorm(s: &mut State) {
    s.brainstorm.open = false;
    s.brainstorm.focus = None;
    s.brainstorm.drag = None;
}

pub(crate) fn request_brainstorm_refresh(s: &mut State) {
    s.request(Request::BrainstormSessions);
    let focus = s.brainstorm.focus.clone();
    let ids: Vec<String> = brainstorm_visible_sessions(&s.brainstorm.sessions, focus.as_deref())
        .into_iter()
        .map(|session| session.id)
        .collect();
    for id in ids {
        s.request(Request::ContextUsage(id));
    }
}

/// Applies a fresh brainstorm session snapshot and asks for context usage for each node.
pub(crate) fn receive_brainstorm_sessions(s: &mut State, sessions: Vec<Session>) -> bool {
    let mut changed = s.brainstorm.loading || s.brainstorm.error.take().is_some();
    s.brainstorm.loading = false;
    s.brainstorm.loaded = true;
    if s.brainstorm.sessions != sessions {
        s.brainstorm.sessions = sessions;
        changed = true;
    }
    let focus = s.brainstorm.focus.clone();
    let ids: Vec<String> = brainstorm_visible_sessions(&s.brainstorm.sessions, focus.as_deref())
        .into_iter()
        .map(|session| session.id)
        .collect();
    for id in ids {
        s.request(Request::ContextUsage(id));
    }
    changed
}

pub(crate) fn set_brainstorm_usage(
    s: &mut State,
    session_id: &str,
    usage: &SessionContextUsage,
) -> bool {
    if s.brainstorm.usage.get(session_id) == Some(usage) {
        return false;
    }
    s.brainstorm
        .usage
        .insert(session_id.to_owned(), usage.clone());
    s.brainstorm.open
}

pub(crate) fn brainstorm_fork_edges(sessions: &[Session]) -> Vec<(String, String)> {
    let ids: std::collections::HashSet<&str> =
        sessions.iter().map(|session| session.id.as_str()).collect();
    sessions
        .iter()
        .filter_map(|session| {
            let fork = session.fork.as_ref()?;
            if fork.session_id == session.id || !ids.contains(fork.session_id.as_str()) {
                return None;
            }
            Some((fork.session_id.clone(), session.id.clone()))
        })
        .collect()
}

/// Whether `session` is a fork child of another loaded session.
pub(crate) fn brainstorm_is_child_node(session: &Session, sessions: &[Session]) -> bool {
    session.fork.as_ref().is_some_and(|fork| {
        fork.session_id != session.id
            && sessions
                .iter()
                .any(|candidate| candidate.id == fork.session_id)
    })
}

/// Sessions in the connected fork component containing `focus`; all sessions when unscoped.
pub(crate) fn brainstorm_visible_sessions(
    sessions: &[Session],
    focus: Option<&str>,
) -> Vec<Session> {
    let Some(focus) = focus else {
        return sessions.to_vec();
    };
    let Some(start) = sessions.iter().position(|session| session.id == focus) else {
        return Vec::new();
    };
    let index: HashMap<&str, usize> = sessions
        .iter()
        .enumerate()
        .map(|(index, session)| (session.id.as_str(), index))
        .collect();
    let mut neighbors = vec![Vec::<usize>::new(); sessions.len()];
    for session in sessions {
        let Some(fork) = session.fork.as_ref() else {
            continue;
        };
        if fork.session_id == session.id {
            continue;
        }
        let (Some(&parent), Some(&child)) = (
            index.get(fork.session_id.as_str()),
            index.get(session.id.as_str()),
        ) else {
            continue;
        };
        neighbors[parent].push(child);
        neighbors[child].push(parent);
    }
    let mut visited = vec![false; sessions.len()];
    let mut queue = VecDeque::new();
    visited[start] = true;
    queue.push_back(start);
    while let Some(current) = queue.pop_front() {
        for &next in &neighbors[current] {
            if !visited[next] {
                visited[next] = true;
                queue.push_back(next);
            }
        }
    }
    sessions
        .iter()
        .zip(visited)
        .filter_map(|(session, seen)| seen.then(|| session.clone()))
        .collect()
}

pub(crate) fn brainstorm_layout(
    sessions: &[Session],
    custom: &HashMap<String, [f32; 2]>,
) -> (Vec<BrainstormPlacement>, f32, f32) {
    let count = sessions.len();
    if count == 0 {
        return (Vec::new(), 0.0, 0.0);
    }
    let index: HashMap<&str, usize> = sessions
        .iter()
        .enumerate()
        .map(|(index, session)| (session.id.as_str(), index))
        .collect();
    let parent: Vec<Option<usize>> = sessions
        .iter()
        .enumerate()
        .map(|(_, session)| {
            let fork = session.fork.as_ref()?;
            if fork.session_id == session.id {
                return None;
            }
            index.get(fork.session_id.as_str()).copied()
        })
        .collect();
    let mut children = vec![Vec::<usize>::new(); count];
    let mut roots = Vec::new();
    for (i, parent) in parent.iter().enumerate() {
        if let Some(parent) = *parent {
            children[parent].push(i);
        } else {
            roots.push(i);
        }
    }
    let sort_ids = |ids: &mut Vec<usize>| {
        ids.sort_by(|&a, &b| {
            sessions[b]
                .time
                .updated
                .total_cmp(&sessions[a].time.updated)
                .then_with(|| sessions[a].id.cmp(&sessions[b].id))
        });
    };
    sort_ids(&mut roots);
    for kids in &mut children {
        sort_ids(kids);
    }

    let mut visited = vec![false; count];
    let mut depth = vec![0usize; count];
    let mut row = vec![0.0f32; count];
    let mut next_row = 0usize;
    fn place(
        index: usize,
        level: usize,
        children: &[Vec<usize>],
        visited: &mut [bool],
        depth: &mut [usize],
        row: &mut [f32],
        next_row: &mut usize,
    ) -> f32 {
        if visited[index] {
            return row[index];
        }
        visited[index] = true;
        depth[index] = level;
        let kids = &children[index];
        let placed = if kids.is_empty() {
            let row_index = *next_row;
            *next_row += 1;
            row_index as f32
        } else {
            let mut total = 0.0;
            let mut placed_kids = 0usize;
            for &kid in kids {
                if !visited[kid] {
                    total += place(kid, level + 1, children, visited, depth, row, next_row);
                    placed_kids += 1;
                }
            }
            if placed_kids == 0 {
                let row_index = *next_row;
                *next_row += 1;
                row_index as f32
            } else {
                total / placed_kids as f32
            }
        };
        row[index] = placed;
        placed
    }
    for &root in &roots {
        place(
            root,
            0,
            &children,
            &mut visited,
            &mut depth,
            &mut row,
            &mut next_row,
        );
    }
    for index in 0..count {
        if !visited[index] {
            place(
                index,
                0,
                &children,
                &mut visited,
                &mut depth,
                &mut row,
                &mut next_row,
            );
        }
    }

    let mut placements = Vec::with_capacity(count);
    let mut max_x = 0.0f32;
    let mut max_y = 0.0f32;
    for index in 0..count {
        let default_x = PAD + depth[index] as f32 * (NODE_W + GAP_X);
        let default_y = PAD + row[index] * (NODE_H + GAP_Y);
        let (x, y) = custom
            .get(&sessions[index].id)
            .map(|position| (position[0], position[1]))
            .unwrap_or((default_x, default_y));
        max_x = max_x.max(x + NODE_W);
        max_y = max_y.max(y + NODE_H);
        placements.push(BrainstormPlacement {
            session: index,
            id: sessions[index].id.clone(),
            x,
            y,
            depth: depth[index],
        });
    }
    (
        placements,
        (max_x + PAD).max(320.0),
        (max_y + PAD).max(240.0),
    )
}

fn brainstorm_mods(mods: Mods) -> bool {
    mods.ctrl || mods.cmd
}

fn format_token_count(count: u64) -> String {
    if count >= 1_000_000 {
        format!("{:.1}M", count as f64 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{:.1}k", count as f64 / 1_000.0)
    } else {
        count.to_string()
    }
}

fn context_node_text(usage: Option<&SessionContextUsage>) -> String {
    let Some(usage) = usage else {
        return "Context —".to_owned();
    };
    let tokens = format_token_count(usage.estimated_total);
    if usage.window.limit > 0 {
        let percent =
            ((usage.estimated_total as f64 / usage.window.limit as f64) * 100.0).round() as u32;
        format!("Context {tokens} · {percent}%")
    } else {
        format!("Context {tokens}")
    }
}

fn worktree_basename(directory: &str) -> String {
    Path::new(directory)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| directory.to_owned())
}

pub(crate) fn brainstorm_worktree_label(s: &State, session: &Session) -> String {
    let directory = session.location.directory.as_str();
    let project = s.projects.iter().find(|project| {
        project.id == session.project_id
            || project.canonical == directory
            || project.sandboxes.iter().any(|sandbox| sandbox == directory)
    });
    if let Some(project) = project {
        if directory == project.canonical {
            return "main".to_owned();
        }
        return worktree_basename(directory);
    }
    if directory.is_empty() {
        "—".to_owned()
    } else {
        worktree_basename(directory)
    }
}

pub(crate) fn brainstorm_status_label(s: &State, session: &Session) -> (&'static str, bool, bool) {
    let running = s.running.iter().any(|item| item.id == session.id);
    let forking = s
        .brainstorm
        .pending_fork
        .as_ref()
        .is_some_and(|pending| pending.source == session.id);
    if forking {
        ("Forking…", false, true)
    } else if running {
        ("Running", true, false)
    } else if matches!(session.outcome, Some(SessionOutcome::Failed)) {
        ("Failed", false, false)
    } else {
        ("Idle", false, false)
    }
}

fn edge_curve(from: [f32; 2], to: [f32; 2]) -> Vec<[f32; 2]> {
    let direction = if to[0] >= from[0] { 1.0 } else { -1.0 };
    let pull = ((to[0] - from[0]).abs() * 0.45).max(24.0);
    let p1 = [from[0] + direction * pull, from[1]];
    let p2 = [to[0] - direction * pull, to[1]];
    (0..=16)
        .map(|step| {
            let t = step as f32 / 16.0;
            let u = 1.0 - t;
            let a = u * u * u;
            let b = 3.0 * u * u * t;
            let c = 3.0 * u * t * t;
            let d = t * t * t;
            [
                a * from[0] + b * p1[0] + c * p2[0] + d * to[0],
                a * from[1] + b * p1[1] + c * p2[1] + d * to[1],
            ]
        })
        .collect()
}

fn node_origin(placements: &[BrainstormPlacement], session_id: &str) -> [f32; 2] {
    placements
        .iter()
        .find(|placement| placement.id == session_id)
        .map(|placement| [placement.x, placement.y])
        .unwrap_or([PAD, PAD])
}

fn drag_ghost_position(drag: &BrainstormDrag) -> [f32; 2] {
    [
        (drag.origin[0] + drag.dx).max(16.0),
        (drag.origin[1] + drag.dy).max(16.0),
    ]
}

fn handle_brainstorm_drag(s: &mut State, source: &str, d: &mut Drag) {
    let ctrl = brainstorm_mods(d.press_mods());
    match d.phase {
        Phase::Down => {
            if ctrl {
                let (placements, _, _) =
                    brainstorm_layout(&s.brainstorm.sessions, &s.brainstorm.positions);
                s.brainstorm.drag = Some(BrainstormDrag {
                    source: source.to_owned(),
                    origin: node_origin(&placements, source),
                    dx: 0.0,
                    dy: 0.0,
                    ctrl,
                    moved: false,
                });
            } else {
                s.brainstorm.drag = None;
            }
        }
        Phase::Move => {
            if let Some(drag) = s.brainstorm.drag.as_mut()
                && drag.source == source
            {
                drag.dx = d.dx;
                drag.dy = d.dy;
                if d.dx * d.dx + d.dy * d.dy >= FORK_DRAG_THRESHOLD * FORK_DRAG_THRESHOLD {
                    drag.moved = true;
                }
            }
        }
        Phase::Up => {
            let Some(drag) = s.brainstorm.drag.take() else {
                return;
            };
            if drag.source != source
                || d.cancelled()
                || !ctrl
                || !drag.ctrl
                || !(drag.moved
                    || d.dx * d.dx + d.dy * d.dy >= FORK_DRAG_THRESHOLD * FORK_DRAG_THRESHOLD)
            {
                return;
            }
            if s.pending
                .values()
                .any(|request| matches!(request, Request::ForkSession { .. }))
            {
                return;
            }
            let position = [
                (drag.origin[0] + d.dx).max(16.0),
                (drag.origin[1] + d.dy).max(16.0),
            ];
            s.brainstorm.pending_fork = Some(BrainstormPendingFork {
                source: drag.source.clone(),
                position,
            });
            s.enqueue(Request::ForkSession {
                session: drag.source,
                before: None,
            });
        }
    }
}

fn open_brainstorm_node_menu(tx: &mut Tx, session_id: String, press: PointerPress) {
    let menu =
        PopupMenu::new().item(PopupItem::new("delete-session", "Delete session").destructive(true));
    tx.popup_menu(menu, press, move |s: &mut State, picked, _tx| {
        if picked == Some("delete-session") {
            delete_brainstorm_node(s, &session_id);
        }
    });
}

pub(crate) fn delete_brainstorm_node(s: &mut State, session_id: &str) {
    let Some(session) = s
        .brainstorm
        .sessions
        .iter()
        .find(|session| session.id == session_id)
    else {
        return;
    };
    if !brainstorm_is_child_node(session, &s.brainstorm.sessions) {
        return;
    }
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

fn ghost_card(key: &str, label: &str, position: [f32; 2], l: Look, accent: bool) -> El {
    let t = l.theme.t;
    let color = if accent {
        l.theme.accent
    } else {
        t.text_secondary
    };
    col()
        .key(key.to_owned())
        .absolute(position[0], position[1])
        .size(NODE_W, NODE_H)
        .center()
        .radius(10.0)
        .fill(if accent {
            l.theme.accent.alpha(0.08)
        } else {
            t.card
        })
        .border_dash(5.0, 4.0)
        .border(1.5, color)
        .a11y_hidden()
        .child(text(label.to_owned()).font(l.styles.ui_label).color(color))
}

pub(crate) fn brainstorm_view(s: &State, l: Look, compact: bool) -> El {
    let t = l.theme.t;
    let hint = if compact {
        "Tap to open · Ctrl+drag to fork · Long-press child to delete"
    } else {
        "Click a session to open it · Ctrl+drag to fork · Right-click a child to delete"
    };
    let header = row()
        .key("brainstorm-header")
        .w_full()
        .min_h(52.0)
        .px(if compact { 12.0 } else { 24.0 })
        .py(10.0)
        .gap(8.0)
        .center_y()
        .fill(t.card)
        .child(session_header_button(
            "brainstorm-back-button",
            "Back to conversation",
            &ICON_CHEVRON_LEFT,
            l,
            |s, _tx| close_brainstorm(s),
        ))
        .child(
            col()
                .key("brainstorm-title-group")
                .grow(1.0)
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text("Brainstorm")
                        .key("brainstorm-title")
                        .font(l.styles.ui_title)
                        .color(t.text)
                        .max_lines(1),
                )
                .child(
                    text(hint)
                        .key("brainstorm-hint")
                        .font(l.styles.ui_label)
                        .color(t.text_secondary)
                        .max_lines(1)
                        .truncate(),
                ),
        )
        .child(session_header_button(
            "brainstorm-refresh-button",
            "Refresh sessions",
            &ICON_REFRESH,
            l,
            |s, _tx| request_brainstorm_refresh(s),
        ));

    let mut root = col()
        .key("brainstorm")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(t.bg)
        .child(header);

    if let Some(error) = &s.brainstorm.error
        && !s.brainstorm.sessions.is_empty()
    {
        root = root.child(
            row()
                .key("brainstorm-error")
                .w_full()
                .px(if compact { 12.0 } else { 24.0 })
                .py(6.0)
                .gap(8.0)
                .center_y()
                .fill(error_color(l.theme.dark).alpha(0.12))
                .child(
                    text(error.clone())
                        .font(l.styles.ui_label)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap_anywhere(),
                ),
        );
    }

    let sessions =
        brainstorm_visible_sessions(&s.brainstorm.sessions, s.brainstorm.focus.as_deref());
    if sessions.is_empty() {
        let (label, show_retry) = if let Some(error) = &s.brainstorm.error {
            (error.clone(), true)
        } else if s.brainstorm.loading || !s.brainstorm.loaded {
            ("Loading sessions…".to_owned(), false)
        } else {
            ("No sessions yet".to_owned(), false)
        };
        let mut empty = col()
            .key("brainstorm-empty")
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .center()
            .gap(10.0)
            .padding(24.0)
            .child(text(label).font(l.styles.ui_body).color(t.text_secondary));
        if show_retry {
            empty = empty.child(
                el().key("brainstorm-retry")
                    .role("button")
                    .label("Retry loading sessions")
                    .min_h(34.0)
                    .px(14.0)
                    .center()
                    .radius(8.0)
                    .fill(t.card)
                    .border(1.0, t.card_border)
                    .hover(t.hover)
                    .press(t.press)
                    .focusable(true)
                    .child(text("Retry").font(l.styles.ui_label).color(t.text))
                    .on_press(|s: &mut State, _tx: &mut Tx| request_brainstorm_refresh(s)),
            );
        }
        return root.child(empty);
    }

    let (placements, mut content_w, mut content_h) =
        brainstorm_layout(&sessions, &s.brainstorm.positions);
    let mut preview: Option<([f32; 2], [f32; 2], bool)> = None;
    if let Some(drag) = &s.brainstorm.drag {
        let position = drag_ghost_position(drag);
        content_w = content_w.max(position[0] + NODE_W + PAD);
        content_h = content_h.max(position[1] + NODE_H + PAD);
        preview = Some((node_origin(&placements, &drag.source), position, drag.moved));
    } else if let Some(pending) = &s.brainstorm.pending_fork {
        let position = pending.position;
        content_w = content_w.max(position[0] + NODE_W + PAD);
        content_h = content_h.max(position[1] + NODE_H + PAD);
        preview = Some((node_origin(&placements, &pending.source), position, true));
    }

    let placement_by_id: HashMap<&str, &BrainstormPlacement> = placements
        .iter()
        .map(|placement| (placement.id.as_str(), placement))
        .collect();
    let edge_color = t.text_secondary.alpha(0.35);
    let preview_color = l.theme.accent.alpha(0.8);
    let mut edge_shape = Shape::new();
    for (source_id, target_id) in brainstorm_fork_edges(&sessions) {
        let (Some(source), Some(target)) = (
            placement_by_id.get(source_id.as_str()),
            placement_by_id.get(target_id.as_str()),
        ) else {
            continue;
        };
        let from = [source.x + NODE_W, source.y + NODE_H * 0.5];
        let to = [target.x, target.y + NODE_H * 0.5];
        edge_shape = edge_shape.stroke(edge_curve(from, to), 1.5, edge_color);
    }
    if let Some((origin, position, _)) = preview {
        let from = [origin[0] + NODE_W, origin[1] + NODE_H * 0.5];
        let to = [position[0], position[1] + NODE_H * 0.5];
        edge_shape = edge_shape.stroke(edge_curve(from, to), 2.0, preview_color);
    }

    let mut canvas = el()
        .key("brainstorm-canvas")
        .size(content_w, content_h)
        .child(
            el().key("brainstorm-edges")
                .absolute(0.0, 0.0)
                .size(content_w, content_h)
                .a11y_hidden()
                .shape(edge_shape),
        );

    for placement in &placements {
        let session = &sessions[placement.session];
        let title = session
            .title
            .clone()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| session.id.clone());
        let (status_label, running, forking) = brainstorm_status_label(s, session);
        let status_color = if running || forking {
            l.theme.accent
        } else if status_label == "Failed" {
            error_color(l.theme.dark)
        } else {
            t.text_secondary
        };
        let context_text = context_node_text(s.brainstorm.usage.get(&session.id));
        let worktree = brainstorm_worktree_label(s, session);
        let is_current = s.open_session.as_deref() == Some(session.id.as_str());
        let dot = if running || forking {
            running_status_dot(l)
        } else {
            el().size(8.0, 8.0)
                .radius(4.0)
                .fill(t.card_border)
                .a11y_hidden()
        };
        let accessible = format!("{title}. {status_label}. {context_text}. Worktree {worktree}");
        let press_id = session.id.clone();
        let drag_id = session.id.clone();
        let is_child = brainstorm_is_child_node(session, &sessions);
        let card = col()
            .key(format!("brainstorm-node-{}", session.id))
            .role("button")
            .label(accessible)
            .absolute(placement.x, placement.y)
            .size(NODE_W, NODE_H)
            .padding(12.0)
            .gap(7.0)
            .radius(10.0)
            .fill(t.card)
            .border(
                if is_current { 2.0 } else { 1.0 },
                if is_current {
                    l.theme.accent
                } else {
                    t.card_border
                },
            )
            .shadow(3.0, 10.0, t.shadow)
            .hover(t.hover)
            .press(t.press)
            .focusable(true)
            .control_click_presses()
            .child(
                row()
                    .key(format!("brainstorm-node-head-{}", session.id))
                    .w_full()
                    .min_w(0.0)
                    .gap(7.0)
                    .center_y()
                    .child(dot)
                    .child(
                        text(title)
                            .key(format!("brainstorm-node-title-{}", session.id))
                            .font(l.styles.ui_label)
                            .color(t.text)
                            .grow(1.0)
                            .min_w(0.0)
                            .max_lines(1)
                            .truncate(),
                    ),
            )
            .child(
                row()
                    .key(format!("brainstorm-node-meta-{}", session.id))
                    .w_full()
                    .min_w(0.0)
                    .gap(6.0)
                    .center_y()
                    .child(
                        text(status_label)
                            .key(format!("brainstorm-node-status-{}", session.id))
                            .font(l.styles.ui_label)
                            .color(status_color)
                            .max_lines(1),
                    )
                    .child(el().grow(1.0))
                    .child(
                        text(context_text)
                            .key(format!("brainstorm-node-context-{}", session.id))
                            .font(l.styles.ui_label)
                            .color(l.theme.accent)
                            .max_lines(1),
                    ),
            )
            .child(
                row()
                    .key(format!("brainstorm-node-worktree-row-{}", session.id))
                    .w_full()
                    .min_w(0.0)
                    .gap(5.0)
                    .center_y()
                    .child(icon(&ICON_WORKTREE, 12.0).color(t.text_secondary))
                    .child(
                        text(worktree)
                            .key(format!("brainstorm-node-worktree-{}", session.id))
                            .font(l.styles.ui_label)
                            .color(t.text_secondary)
                            .grow(1.0)
                            .min_w(0.0)
                            .max_lines(1)
                            .truncate(),
                    ),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if brainstorm_mods(tx.mods()) {
                    return;
                }
                open_session(s, press_id.clone());
            })
            .on_drag(move |s: &mut State, d: &mut Drag, _tx: &mut Tx| {
                handle_brainstorm_drag(s, &drag_id, d)
            });
        let card = if is_child {
            let menu_id = session.id.clone();
            card.on_secondary_press(move |_s: &mut State, press: PointerPress, tx: &mut Tx| {
                open_brainstorm_node_menu(tx, menu_id.clone(), press);
            })
        } else {
            card
        };
        canvas = canvas.child(card);
    }

    if let Some(drag) = &s.brainstorm.drag {
        let position = drag_ghost_position(drag);
        let label = if drag.moved {
            "New fork"
        } else {
            "Ctrl+drag to fork"
        };
        canvas = canvas.child(ghost_card(
            "brainstorm-fork-preview",
            label,
            position,
            l,
            drag.moved,
        ));
    } else if let Some(pending) = &s.brainstorm.pending_fork {
        canvas = canvas.child(ghost_card(
            "brainstorm-fork-pending",
            "Forking…",
            pending.position,
            l,
            true,
        ));
    }

    let scroll = col()
        .key("brainstorm-scroll")
        .grow(1.0)
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .scroll_xy()
        .child(canvas);
    root.child(scroll)
}
