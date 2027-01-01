//! Tabs, draft tabs, tab tear-out, recently closed tabs/windows and sidebar
//! pinned/recent/hidden sections.

use std::process::Command;

use rune::{Drag, Phase, PointerPress, PopupItem, PopupMenu, col, el, icon, row, text, Tx};

use crate::*;

#[derive(Default)]
pub(crate) struct TabsState {
    pub tabs: Vec<Tab>,
    pub active: Option<String>,
    pub next_draft: u64,
    pub recently_closed: Vec<ClosedTab>,
    pub closed_windows: Vec<Vec<Tab>>,
    pub pinned_sessions: Vec<String>,
    pub pin_groups: Vec<PinGroup>,
    pub hidden_sessions: Vec<String>,
    pub hidden_until_reply: Vec<String>,
    pub recent_sessions: Vec<String>,
    pub sections: Vec<SidebarSection>,
    pub next_group: u64,
    pub section_rename: Option<(String, rune::TextEdit)>,
    pub hidden_open: bool,
    pub drag_tab: Option<String>,
    pub drag_started: bool,
    pub recent_tabs: Vec<String>,
    pub tab_cycle: Option<TabCycle>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PinGroup {
    pub id: String,
    pub name: String,
    pub sessions: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SidebarSection {
    pub id: String,
    pub name: String,
    pub sessions: Vec<String>,
}

fn tabs_path() -> std::path::PathBuf {
    crate::app_config_dir().join("tabs.json")
}

fn tab_to_json(tab: &Tab) -> serde_json::Value {
    serde_json::json!({
        "id": tab.id,
        "session_id": tab.session_id,
        "title": tab.title,
        "directory": tab.directory,
        "draft": tab.draft,
        "panel": tab.panel.map(|panel| panel.id()),
    })
}

fn tab_from_json(value: &serde_json::Value) -> Option<Tab> {
    Some(Tab {
        id: value.get("id")?.as_str()?.to_owned(),
        session_id: value
            .get("session_id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        title: value
            .get("title")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("Session")
            .to_owned(),
        directory: value
            .get("directory")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        draft: value
            .get("draft")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        panel: value
            .get("panel")
            .and_then(serde_json::Value::as_str)
            .map(features::SidePanel::from_id)
            .filter(|panel| *panel != features::SidePanel::None),
    })
}

fn string_vec(value: Option<&serde_json::Value>) -> Vec<String> {
    value
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn persist(s: &State) {
    let tabs = &s.features.tabs;
    let value = serde_json::json!({
        "tabs": tabs.tabs.iter().map(tab_to_json).collect::<Vec<_>>(),
        "active": tabs.active,
        "pinned_sessions": tabs.pinned_sessions,
        "pin_groups": tabs.pin_groups.iter().map(|group| serde_json::json!({
            "id": group.id,
            "name": group.name,
            "sessions": group.sessions,
        })).collect::<Vec<_>>(),
        "hidden_sessions": tabs.hidden_sessions,
        "hidden_until_reply": tabs.hidden_until_reply,
        "recent_sessions": tabs.recent_sessions,
        "sections": tabs.sections.iter().map(|section| serde_json::json!({
            "id": section.id,
            "name": section.name,
            "sessions": section.sessions,
        })).collect::<Vec<_>>(),
        "next_group": tabs.next_group,
        "recently_closed": tabs.recently_closed.iter().map(|closed| tab_to_json(&closed.tab)).collect::<Vec<_>>(),
        "closed_windows": tabs.closed_windows.iter().map(|tabs| tabs.iter().map(tab_to_json).collect::<Vec<_>>()).collect::<Vec<_>>(),
    });
    let path = tabs_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(
        path,
        serde_json::to_string_pretty(&value).unwrap_or_default(),
    );
}

pub(crate) fn restore_persisted(s: &mut State) {
    let Ok(text) = std::fs::read_to_string(tabs_path()) else {
        return;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return;
    };
    let tabs = &mut s.features.tabs;
    tabs.tabs = value
        .get("tabs")
        .and_then(serde_json::Value::as_array)
        .map(|items| items.iter().filter_map(tab_from_json).collect())
        .unwrap_or_default();
    tabs.active = value
        .get("active")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .filter(|id| tabs.tabs.iter().any(|tab| &tab.id == id));
    tabs.pinned_sessions = string_vec(value.get("pinned_sessions"));
    tabs.pin_groups = value
        .get("pin_groups")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|group| {
                    Some(PinGroup {
                        id: group.get("id")?.as_str()?.to_owned(),
                        name: group
                            .get("name")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("Pin group")
                            .to_owned(),
                        sessions: string_vec(group.get("sessions")),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    tabs.hidden_sessions = string_vec(value.get("hidden_sessions"));
    tabs.hidden_until_reply = string_vec(value.get("hidden_until_reply"));
    tabs.recent_sessions = string_vec(value.get("recent_sessions"));
    tabs.sections = value
        .get("sections")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|section| {
                    Some(SidebarSection {
                        id: section.get("id")?.as_str()?.to_owned(),
                        name: section
                            .get("name")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("Section")
                            .to_owned(),
                        sessions: string_vec(section.get("sessions")),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    tabs.next_group = value
        .get("next_group")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    tabs.recently_closed = value
        .get("recently_closed")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(tab_from_json)
                .map(|tab| ClosedTab { tab, buffer: None })
                .collect()
        })
        .unwrap_or_default();
    tabs.closed_windows = value
        .get("closed_windows")
        .and_then(serde_json::Value::as_array)
        .map(|windows| {
            windows
                .iter()
                .filter_map(|tabs| {
                    tabs.as_array()
                        .map(|items| items.iter().filter_map(tab_from_json).collect())
                })
                .collect()
        })
        .unwrap_or_default();
    tabs.recent_tabs = tabs.tabs.iter().map(|tab| tab.id.clone()).collect();
    if let Some(active) = tabs.active.clone() {
        tabs.recent_tabs.retain(|id| id != &active);
        tabs.recent_tabs.insert(0, active);
    }
    tabs.tab_cycle = None;
    let panel_tabs: Vec<features::SidePanel> = tabs
        .tabs
        .iter()
        .filter_map(|tab| tab.panel)
        .collect();
    for kind in panel_tabs {
        open_panel_tab_state(s, kind);
    }
}

fn open_panel_tab_state(s: &mut State, kind: features::SidePanel) {
    s.features
        .panel_modes
        .insert(kind, panels::PanelPlacement::Tab);
    panels::set_open(s, kind, true);
    if s.features.side_panel == kind {
        s.features.side_panel = features::SidePanel::None;
    }
    if s.features.floating_panel == Some(kind) {
        s.features.floating_panel = None;
    }
    if s.features.overlay_panel == Some(kind) {
        s.features.overlay_panel = None;
    }
}

pub(crate) fn active_session_id(s: &State) -> Option<String> {
    let tabs = &s.features.tabs;
    let active = tabs.active.as_deref()?;
    let index = tabs.tabs.iter().position(|tab| tab.id == active)?;
    if let Some(session_id) = &tabs.tabs[index].session_id {
        return Some(session_id.clone());
    }
    tabs.tabs[..index]
        .iter()
        .rev()
        .find_map(|tab| tab.session_id.clone())
        .or_else(|| tabs.tabs.iter().find_map(|tab| tab.session_id.clone()))
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Tab {
    pub id: String,
    pub session_id: Option<String>,
    pub title: String,
    pub directory: Option<String>,
    pub draft: bool,
    pub panel: Option<features::SidePanel>,
}

#[derive(Clone)]
pub(crate) struct ClosedTab {
    pub tab: Tab,
    pub buffer: Option<ComposerBuffer>,
}

#[derive(Clone, Debug)]
pub(crate) struct TabCycle {
    pub order: Vec<String>,
    pub index: usize,
}

fn touch_recent_tab(s: &mut State, id: &str) {
    let recent = &mut s.features.tabs.recent_tabs;
    recent.retain(|existing| existing != id);
    recent.insert(0, id.to_owned());
    recent.truncate(32);
}

pub(crate) fn record_opened(
    s: &mut State,
    session_id: &str,
    draft: bool,
    directory_hint: Option<String>,
) {
    let id = format!("session:{session_id}");
    let title = s
        .session
        .as_ref()
        .filter(|session| session.id == session_id)
        .and_then(|session| session.title.clone())
        .or_else(|| {
            s.session_meta
                .get(session_id)
                .and_then(|meta| meta.title.clone())
        })
        .unwrap_or_else(|| "Session".to_owned());
    let directory = directory_hint
        .or_else(|| cached_session(s, session_id).map(|session| session.location.directory))
        .or_else(|| s.features.review.directory.clone());
    let tabs = &mut s.features.tabs;
    if let Some(existing) = tabs
        .tabs
        .iter_mut()
        .find(|tab| tab.session_id.as_deref() == Some(session_id))
    {
        existing.title = title;
        if !draft {
            existing.draft = false;
        }
        if let Some(directory) = directory {
            existing.directory = Some(directory);
        }
    } else {
        tabs.tabs.push(Tab {
            id: id.clone(),
            session_id: Some(session_id.to_owned()),
            title,
            directory,
            draft,
            panel: None,
        });
    }
    tabs.active = Some(id.clone());
    tabs.recent_tabs.retain(|existing| existing != &id);
    tabs.recent_tabs.insert(0, id);
    tabs.recent_tabs.truncate(32);
    tabs.recent_sessions.retain(|id| id != session_id);
    tabs.recent_sessions.insert(0, session_id.to_owned());
    tabs.recent_sessions.truncate(12);
    persist(s);
}

pub(crate) fn pending_draft(s: &mut State) -> bool {
    std::mem::take(&mut s.features.pending_draft)
}

pub(crate) fn mark_active_not_draft(s: &mut State) {
    let Some(active) = s.features.tabs.active.clone() else {
        return;
    };
    if let Some(tab) = s.features.tabs.tabs.iter_mut().find(|tab| tab.id == active) {
        tab.draft = false;
    }
}

pub(crate) fn is_pinned(s: &State, session_id: &str) -> bool {
    s.features
        .tabs
        .pinned_sessions
        .iter()
        .any(|id| id == session_id)
        || s.features
            .tabs
            .pin_groups
            .iter()
            .any(|group| group.sessions.iter().any(|id| id == session_id))
}

pub(crate) fn is_hidden(s: &State, session_id: &str) -> bool {
    s.features
        .tabs
        .hidden_sessions
        .iter()
        .any(|id| id == session_id)
}

pub(crate) fn toggle_pinned(s: &mut State, session_id: &str) {
    if is_pinned(s, session_id) {
        s.features
            .tabs
            .pinned_sessions
            .retain(|id| id != session_id);
        for group in &mut s.features.tabs.pin_groups {
            group.sessions.retain(|id| id != session_id);
        }
        s.features.tabs.pin_groups.retain(|group| !group.sessions.is_empty());
        s.notice = Some("Session unpinned".to_owned());
    } else {
        s.features.tabs.pinned_sessions.push(session_id.to_owned());
        s.notice = Some("Session pinned".to_owned());
    }
    persist(s);
}

pub(crate) fn toggle_hidden(s: &mut State, session_id: &str) {
    let hidden = &mut s.features.tabs.hidden_sessions;
    if let Some(index) = hidden.iter().position(|id| id == session_id) {
        hidden.remove(index);
        s.features.tabs.hidden_until_reply.retain(|id| id != session_id);
        s.notice = Some("Session unhidden".to_owned());
    } else {
        hidden.push(session_id.to_owned());
        s.notice = Some("Session hidden".to_owned());
    }
    persist(s);
}

pub(crate) fn toggle_hidden_until_reply(s: &mut State, session_id: &str) {
    if s.features
        .tabs
        .hidden_until_reply
        .iter()
        .any(|id| id == session_id)
    {
        s.features.tabs.hidden_until_reply.retain(|id| id != session_id);
        s.features.tabs.hidden_sessions.retain(|id| id != session_id);
        s.notice = Some("Session unhidden".to_owned());
    } else {
        if !is_hidden(s, session_id) {
            s.features.tabs.hidden_sessions.push(session_id.to_owned());
        }
        if !s
            .features
            .tabs
            .hidden_until_reply
            .iter()
            .any(|id| id == session_id)
        {
            s.features.tabs.hidden_until_reply.push(session_id.to_owned());
        }
        s.notice = Some("Session hidden until it replies".to_owned());
    }
    persist(s);
}

pub(crate) fn is_hidden_until_reply(s: &State, session_id: &str) -> bool {
    s.features
        .tabs
        .hidden_until_reply
        .iter()
        .any(|id| id == session_id)
}

/// A reply or finished turn brings a hidden-until-reply session back into the sidebar.
pub(crate) fn reveal_hidden_until_reply(s: &mut State, session_id: &str) -> bool {
    if !s
        .features
        .tabs
        .hidden_until_reply
        .iter()
        .any(|id| id == session_id)
    {
        return false;
    }
    s.features.tabs.hidden_until_reply.retain(|id| id != session_id);
    s.features.tabs.hidden_sessions.retain(|id| id != session_id);
    s.notice = Some("Hidden session surfaced after reply".to_owned());
    persist(s);
    true
}

pub(crate) fn add_to_new_pin_group(s: &mut State, session_id: &str) {
    for group in &mut s.features.tabs.pin_groups {
        group.sessions.retain(|id| id != session_id);
    }
    s.features.tabs.pinned_sessions.retain(|id| id != session_id);
    s.features.tabs.next_group = s.features.tabs.next_group.saturating_add(1);
    let number = s.features.tabs.next_group;
    let group = PinGroup {
        id: format!("pin-group-{number}"),
        name: format!("Pin group {number}"),
        sessions: vec![session_id.to_owned()],
    };
    s.features.tabs.pin_groups.push(group);
    s.notice = Some("Session pinned in new group".to_owned());
    persist(s);
}

pub(crate) fn add_to_new_section(s: &mut State, session_id: &str) {
    for section in &mut s.features.tabs.sections {
        section.sessions.retain(|id| id != session_id);
    }
    s.features.tabs.sections.retain(|section| !section.sessions.is_empty());
    s.features.tabs.next_group = s.features.tabs.next_group.saturating_add(1);
    let number = s.features.tabs.next_group;
    s.features.tabs.sections.push(SidebarSection {
        id: format!("section-{number}"),
        name: format!("Section {number}"),
        sessions: vec![session_id.to_owned()],
    });
    s.notice = Some("Session added to new section".to_owned());
    persist(s);
}

pub(crate) fn remove_from_sections(s: &mut State, session_id: &str) -> bool {
    let mut removed = false;
    for section in &mut s.features.tabs.sections {
        if section.sessions.iter().any(|id| id == session_id) {
            section.sessions.retain(|id| id != session_id);
            removed = true;
        }
    }
    s.features.tabs.sections.retain(|section| !section.sessions.is_empty());
    if removed {
        persist(s);
    }
    removed
}

pub(crate) fn move_active_tab(s: &mut State, delta: isize) -> bool {
    let Some(id) = s.features.tabs.active.clone() else {
        return false;
    };
    let tabs = &s.features.tabs.tabs;
    let Some(index) = tabs.iter().position(|tab| tab.id == id) else {
        return false;
    };
    let target = index as isize + delta;
    if target < 0 || target >= tabs.len() as isize {
        return false;
    }
    move_tab(s, &id, delta);
    true
}

pub(crate) fn move_tab(s: &mut State, id: &str, delta: isize) {
    let tabs = &mut s.features.tabs.tabs;
    let Some(index) = tabs.iter().position(|tab| tab.id == id) else {
        return;
    };
    let target = index as isize + delta;
    if target < 0 || target >= tabs.len() as isize {
        return;
    }
    tabs.swap(index, target as usize);
    persist(s);
}

pub(crate) fn tabs_bar(s: &State, l: Look, width: f32) -> Option<El> {
    let tabs = &s.features.tabs;
    if tabs.tabs.is_empty() {
        return None;
    }
    let t = l.theme.t;
    let mut strip = row()
        .key("tabs-strip")
        .w(width)
        .min_w(0.0)
        .min_h(34.0)
        .gap(2.0)
        .padding(4.0)
        .fill(t.card)
        .border(1.0, t.separator)
        .scroll_x();
    for tab in &tabs.tabs {
        let active = tabs.active.as_deref() == Some(tab.id.as_str());
        let tab_id = tab.id.clone();
        let close_id = tab.id.clone();
        let menu_id = tab.id.clone();
        let title = tab_display_title(s, tab);
        let draft = tab.draft;
        let mut tab_row = row()
            .key(format!("tab-{}", tab.id))
            .min_h(26.0)
            .px(8.0)
            .gap(6.0)
            .center_y()
            .radius(5.0)
            .fill(if active { t.hover } else { t.bg })
            .border(
                1.0,
                if active {
                    l.theme.accent.alpha(0.5)
                } else {
                    Color::TRANSPARENT
                },
            )
            .focusable(true)
            .on_press(move |s: &mut State, _tx: &mut Tx| activate_tab(s, &tab_id))
            .on_secondary_press(move |_s: &mut State, press: PointerPress, tx: &mut Tx| {
                open_tab_menu(tx, menu_id.clone(), press);
            })
            .on_drag({
                let drag_id = tab.id.clone();
                move |s: &mut State, drag: &mut Drag, _tx: &mut Tx| match drag.phase {
                    Phase::Down => {
                        s.features.tabs.drag_tab = Some(drag_id.clone());
                        s.features.tabs.drag_started = false;
                    }
                    Phase::Move => {
                        if drag.dx.abs() > 14.0 || drag.dy.abs() > 14.0 {
                            s.features.tabs.drag_started = true;
                        }
                    }
                    Phase::Up => {
                        let dragged = s.features.tabs.drag_tab.take();
                        let tear = drag.dx.abs() > 110.0 || drag.dy.abs() > 60.0;
                        if tear
                            && let Some(id) = dragged
                        {
                            tear_out_tab(s, &id);
                        }
                        s.features.tabs.drag_started = false;
                    }
                }
            });
        if draft {
            tab_row = tab_row.child(
                text("Draft")
                    .font(l.styles.ui_label)
                    .color(l.theme.accent)
                    .max_lines(1),
            );
        }
        tab_row = tab_row
            .child(
                text(title)
                    .font(l.styles.ui_label)
                    .color(if active { t.text } else { t.text_secondary })
                    .max_lines(1)
                    .max_w(180.0)
                    .truncate(),
            )
            .child(
                el().key(format!("tab-close-{}", tab.id))
                    .role("button")
                    .label("Close tab")
                    .size(18.0, 18.0)
                    .center()
                    .radius(4.0)
                    .hover(t.press)
                    .focusable(true)
                    .child(icon(&ICON_CLOSE, 10.0).color(t.text_secondary))
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        close_tab_by_id(s, &close_id);
                    }),
            );
        strip = strip.child(tab_row);
    }
    strip = strip.child(
        el().key("tab-new")
            .role("button")
            .label("New draft tab")
            .size(26.0, 26.0)
            .center()
            .radius(5.0)
            .hover(t.hover)
            .focusable(true)
            .child(text("+").font(l.styles.ui_body).color(t.text_secondary))
            .on_press(|s: &mut State, _tx: &mut Tx| new_draft_tab(s)),
    );
    if !tabs.recently_closed.is_empty() || !tabs.closed_windows.is_empty() {
        strip = strip.child(
            el().key("tab-reopen")
                .role("button")
                .label("Reopen closed tab")
                .min_h(26.0)
                .px(6.0)
                .center()
                .radius(5.0)
                .hover(t.hover)
                .focusable(true)
                .child(text("Reopen").font(l.styles.ui_label).color(l.theme.accent))
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    reopen_closed_tab(s);
                }),
        );
    }
    Some(strip)
}

fn tab_display_title(s: &State, tab: &Tab) -> String {
    if let Some(panel) = tab.panel {
        return panel.label().to_owned();
    }
    if let Some(session_id) = &tab.session_id {
        if s.session.as_ref().is_some_and(|session| &session.id == session_id)
            && let Some(title) = s.session.as_ref().and_then(|session| session.title.clone())
            && !title.trim().is_empty()
        {
            return title;
        }
        if let Some(title) = s
            .session_meta
            .get(session_id)
            .and_then(|meta| meta.title.clone())
            .filter(|title| !title.trim().is_empty())
        {
            return title;
        }
    }
    if !tab.title.trim().is_empty() && tab.title != "Session" {
        tab.title.clone()
    } else if tab.draft {
        "New session".to_owned()
    } else {
        "Session".to_owned()
    }
}

fn open_tab_menu(tx: &mut Tx, id: String, press: PointerPress) {
    let menu = PopupMenu::new()
        .item(PopupItem::new("move-tab-left", "Move tab left"))
        .item(PopupItem::new("move-tab-right", "Move tab right"))
        .item(PopupItem::new("close-tab", "Close tab"))
        .item(PopupItem::new("tear-tab", "Move to new window"))
        .item(PopupItem::new("reopen-tab", "Reopen closed tab"));
    tx.popup_menu(menu, press, move |s: &mut State, picked, _tx| match picked {
        Some("move-tab-left") => move_tab(s, &id, -1),
        Some("move-tab-right") => move_tab(s, &id, 1),
        Some("close-tab") => close_tab_by_id(s, &id),
        Some("tear-tab") => tear_out_tab(s, &id),
        Some("reopen-tab") => {
            reopen_closed_tab(s);
        }
        _ => {}
    });
}

fn activate_tab_id(s: &mut State, id: &str, from_cycle: bool) -> bool {
    let Some(tab) = s
        .features
        .tabs
        .tabs
        .iter()
        .find(|tab| tab.id == id)
        .cloned()
    else {
        return false;
    };
    if !from_cycle {
        s.features.tabs.tab_cycle = None;
    }
    if let Some(kind) = tab.panel {
        s.features.tabs.active = Some(tab.id.clone());
        open_panel_tab_state(s, kind);
        touch_recent_tab(s, &tab.id);
        persist(s);
        return true;
    }
    if let Some(session_id) = tab.session_id {
        if s.open_session.as_deref() == Some(session_id.as_str()) {
            s.features.tabs.active = Some(tab.id.clone());
            touch_recent_tab(s, &tab.id);
            persist(s);
        } else {
            open_session(s, session_id);
            touch_recent_tab(s, &tab.id);
        }
    } else {
        s.features.tabs.active = Some(tab.id.clone());
        touch_recent_tab(s, &tab.id);
        persist(s);
    }
    true
}

pub(crate) fn activate_tab(s: &mut State, id: &str) {
    let _ = activate_tab_id(s, id, false);
}

pub(crate) fn cycle_tab_strip(s: &mut State, delta: isize) -> bool {
    let tabs = &s.features.tabs;
    if tabs.tabs.is_empty() {
        return false;
    }
    let len = tabs.tabs.len();
    let current = tabs
        .active
        .as_deref()
        .and_then(|active| tabs.tabs.iter().position(|tab| tab.id == active))
        .unwrap_or(0);
    let next = (current as isize + delta).rem_euclid(len as isize) as usize;
    let id = tabs.tabs[next].id.clone();
    activate_tab_id(s, &id, false)
}

pub(crate) fn cycle_recent_tab(s: &mut State, delta: isize) -> bool {
    let Some(active_id) = s.features.tabs.active.clone() else {
        return false;
    };
    let existing: Vec<String> = s
        .features
        .tabs
        .tabs
        .iter()
        .map(|tab| tab.id.clone())
        .collect();
    if existing.len() < 2 || !existing.contains(&active_id) {
        return false;
    }
    let resumed = s.features.tabs.tab_cycle.take().and_then(|cycle| {
        let order: Vec<String> = cycle
            .order
            .into_iter()
            .filter(|id| existing.contains(id))
            .collect();
        if order.get(cycle.index).is_some_and(|id| id == &active_id) {
            Some((order, cycle.index))
        } else {
            None
        }
    });
    let (order, index) = match resumed {
        Some(cycle) => cycle,
        None => {
            let mut order = vec![active_id.clone()];
            for id in &s.features.tabs.recent_tabs {
                if id != &active_id && existing.contains(id) && !order.contains(id) {
                    order.push(id.clone());
                }
            }
            for id in &existing {
                if !order.contains(id) {
                    order.push(id.clone());
                }
            }
            (order, 0)
        }
    };
    let len = order.len();
    if len < 2 {
        s.features.tabs.tab_cycle = None;
        return false;
    }
    let next_index = if delta >= 0 {
        (index + 1) % len
    } else if index == 0 {
        len - 1
    } else {
        index - 1
    };
    let next_id = order[next_index].clone();
    s.features.tabs.tab_cycle = Some(TabCycle {
        order,
        index: next_index,
    });
    activate_tab_id(s, &next_id, true)
}

pub(crate) fn close_active_tab(s: &mut State) -> bool {
    let Some(id) = s.features.tabs.active.clone() else {
        return false;
    };
    close_tab_by_id(s, &id);
    true
}

pub(crate) fn close_tab_by_id(s: &mut State, id: &str) {
    let Some(index) = s.features.tabs.tabs.iter().position(|t| t.id == id) else {
        return;
    };
    let tab = s.features.tabs.tabs.remove(index);
    s.features.tabs.tab_cycle = None;
    s.features.tabs.recent_tabs.retain(|existing| existing != id);
    let closing_window = s.features.tabs.tabs.is_empty();
    let active = s.features.tabs.active.as_deref() == Some(id);
    if let Some(kind) = tab.panel {
        panels::on_panel_tab_closed(s, kind);
    }
    let buffer = if let Some(session_id) = &tab.session_id
        && s.open_session.as_deref() == Some(session_id.as_str())
    {
        if s.open_session.as_deref() == Some(session_id.as_str()) {
            save_composer_buffer(s, session_id);
        }
        s.composer_buffers.remove(session_id)
    } else if let Some(session_id) = &tab.session_id {
        s.composer_buffers.remove(session_id)
    } else {
        None
    };
    if closing_window {
        s.features.tabs.closed_windows.push(vec![tab.clone()]);
    }
    s.features.tabs.recently_closed.push(ClosedTab { tab, buffer });
    if s.features.tabs.recently_closed.len() > 20 {
        s.features.tabs.recently_closed.remove(0);
    }
    if active {
        let next = s
            .features
            .tabs
            .tabs
            .get(index.min(s.features.tabs.tabs.len().saturating_sub(1)))
            .cloned();
        if let Some(next) = next {
            let next_id = next.id.clone();
            s.features.tabs.active = Some(next_id.clone());
            if let Some(kind) = next.panel {
                open_panel_tab_state(s, kind);
            } else if let Some(session_id) = next.session_id {
                open_session(s, session_id);
            }
            touch_recent_tab(s, &next_id);
        } else {
            s.features.tabs.active = None;
            s.open_session = None;
            s.session = None;
            s.messages.clear();
            s.messages_cursor = None;
            close_session_dialogs(s);
        }
    }
    persist(s);
}

pub(crate) fn panel_tab_exists(s: &State, kind: features::SidePanel) -> bool {
    s.features
        .tabs
        .tabs
        .iter()
        .any(|tab| tab.panel == Some(kind))
}

pub(crate) fn active_panel_tab(s: &State) -> Option<features::SidePanel> {
    let active = s.features.tabs.active.as_deref()?;
    s.features
        .tabs
        .tabs
        .iter()
        .find(|tab| tab.id == active)
        .and_then(|tab| tab.panel)
}

pub(crate) fn open_panel_tab(s: &mut State, kind: features::SidePanel) {
    let id = format!("panel:{}", kind.id());
    if !s
        .features
        .tabs
        .tabs
        .iter()
        .any(|tab| tab.id == id)
    {
        s.features.tabs.tabs.push(Tab {
            id: id.clone(),
            session_id: None,
            title: kind.label().to_owned(),
            directory: None,
            draft: false,
            panel: Some(kind),
        });
    }
    open_panel_tab_state(s, kind);
    s.features.tabs.tab_cycle = None;
    s.features.tabs.active = Some(id.clone());
    touch_recent_tab(s, &id);
    persist(s);
}

/// Startup restore opens the session underlying the tab strip without losing an active panel tab.
pub(crate) fn restore_active_session(s: &mut State, session_id: String) {
    let active_panel = active_panel_tab(s);
    open_session(s, session_id);
    if let Some(kind) = active_panel {
        open_panel_tab(s, kind);
    }
}

pub(crate) fn close_panel_tabs(s: &mut State, kind: features::SidePanel) {
    let Some(index) = s
        .features
        .tabs
        .tabs
        .iter()
        .position(|tab| tab.panel == Some(kind))
    else {
        return;
    };
    let active_removed = s
        .features
        .tabs
        .active
        .as_deref()
        .and_then(|active| {
            s.features
                .tabs
                .tabs
                .iter()
                .find(|tab| tab.id == active)
        })
        .is_some_and(|tab| tab.panel == Some(kind));
    s.features.tabs.tabs.retain(|tab| tab.panel != Some(kind));
    let closed_id = format!("panel:{}", kind.id());
    s.features.tabs.tab_cycle = None;
    s.features.tabs.recent_tabs.retain(|existing| existing != &closed_id);
    if active_removed {
        let next = s
            .features
            .tabs
            .tabs
            .get(index.min(s.features.tabs.tabs.len().saturating_sub(1)))
            .cloned();
        if let Some(next) = next {
            let next_id = next.id.clone();
            s.features.tabs.active = Some(next_id.clone());
            if let Some(kind) = next.panel {
                open_panel_tab_state(s, kind);
            } else if let Some(session_id) = next.session_id
                && s.open_session.as_deref() != Some(session_id.as_str())
            {
                open_session(s, session_id);
            }
            touch_recent_tab(s, &next_id);
        } else {
            s.features.tabs.active = None;
            if s.open_session.is_none() {
                s.session = None;
                s.messages.clear();
                s.messages_cursor = None;
            }
        }
    }
    persist(s);
}

pub(crate) fn new_draft_tab(s: &mut State) {
    s.features.pending_draft = true;
    s.features.tabs.next_draft = s.features.tabs.next_draft.saturating_add(1);
    new_session(s, "");
}

pub(crate) fn tear_out_tab(s: &mut State, id: &str) {
    let Some(tab) = s
        .features
        .tabs
        .tabs
        .iter()
        .find(|tab| tab.id == id)
        .cloned()
    else {
        return;
    };
    let Some(session_id) = tab.session_id.clone() else {
        return;
    };
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => {
            s.notice = Some(format!("Could not locate application binary: {error}"));
            return;
        }
    };
    match Command::new(exe)
        .env("ECHOCHAMBER_OPEN_SESSION", &session_id)
        .spawn()
    {
        Ok(_) => {
            s.notice = Some("Moved tab to a new window".to_owned());
            close_tab_by_id(s, id);
        }
        Err(error) => {
            s.notice = Some(format!("Could not open new window: {error}"));
        }
    }
}

pub(crate) fn reopen_closed_tab(s: &mut State) -> bool {
    let Some(closed) = s.features.tabs.recently_closed.pop() else {
        return false;
    };
    let id = closed.tab.id.clone();
    let session_id = closed.tab.session_id.clone();
    if let (Some(session_id), Some(buffer)) = (&session_id, closed.buffer) {
        s.composer_buffers.insert(session_id.clone(), buffer);
    }
    let panel = closed.tab.panel;
    s.features.tabs.tabs.push(closed.tab);
    s.features.tabs.tab_cycle = None;
    s.features.tabs.active = Some(id.clone());
    if let Some(kind) = panel {
        open_panel_tab_state(s, kind);
    } else if let Some(session_id) = session_id {
        open_session(s, session_id);
    }
    touch_recent_tab(s, &id);
    persist(s);
    true
}

pub(crate) fn reopen_closed_window(s: &mut State) -> bool {
    let Some(tabs) = s.features.tabs.closed_windows.pop() else {
        return false;
    };
    if tabs.is_empty() {
        return false;
    }
    let first_session = tabs.iter().find_map(|tab| tab.session_id.clone());
    for tab in &tabs {
        let duplicate = if let Some(session_id) = &tab.session_id {
            s.features
                .tabs
                .tabs
                .iter()
                .any(|existing| existing.session_id.as_ref() == Some(session_id))
        } else if let Some(panel) = tab.panel {
            s.features
                .tabs
                .tabs
                .iter()
                .any(|existing| existing.panel == Some(panel))
        } else {
            true
        };
        if !duplicate {
            s.features.tabs.tabs.push(tab.clone());
        }
        s.features.tabs.active = Some(tab.id.clone());
    }
    s.features.tabs.tab_cycle = None;
    if let Some(kind) = tabs.last().and_then(|tab| tab.panel) {
        open_panel_tab_state(s, kind);
    } else if let Some(session_id) = first_session {
        open_session(s, session_id);
    }
    if let Some(active) = s.features.tabs.active.clone() {
        touch_recent_tab(s, &active);
    }
    persist(s);
    true
}

// ---------------------------------------------------------------------------
// Sidebar sections
// ---------------------------------------------------------------------------

pub(crate) fn pinned_section(s: &State, l: Look) -> Option<El> {
    let pinned: Vec<String> = s
        .features
        .tabs
        .pinned_sessions
        .iter()
        .filter(|id| !is_hidden(s, id))
        .cloned()
        .collect();
    let groups: Vec<&PinGroup> = s
        .features
        .tabs
        .pin_groups
        .iter()
        .filter(|group| group.sessions.iter().any(|id| !is_hidden(s, id)))
        .collect();
    if pinned.is_empty() && groups.is_empty() {
        return None;
    }
    let t = l.theme.t;
    let mut root = col().key("pinned-sessions").pt(12.0);
    root = root.child(
        row()
            .key("pinned-heading-row")
            .w_full()
            .px(10.0)
            .child(
                text("Pinned")
                    .font(l.styles.ui_section.tracking(0.5))
                    .color(t.text_secondary),
            ),
    );
    for group in groups {
        root = root.child(
            row()
                .key(format!("pin-group-heading-{}", group.id))
                .w_full()
                .px(14.0)
                .pt(4.0)
                .child(
                    text(group.name.clone())
                        .font(l.styles.ui_label)
                        .color(l.theme.accent),
                ),
        );
        for id in group.sessions.iter().filter(|id| !is_hidden(s, id)) {
            root = root.child(sidebar_session_row(
                s,
                l,
                id,
                &format!("pin-group-{}-session", group.id),
            ));
        }
    }
    for id in pinned {
        root = root.child(sidebar_session_row(s, l, &id, "pinned-session"));
    }
    Some(root)
}

pub(crate) fn begin_section_rename(s: &mut State, id: &str) {
    let Some(section) = s.features.tabs.sections.iter().find(|section| section.id == id) else {
        return;
    };
    s.features.tabs.section_rename = Some((id.to_owned(), rune::TextEdit::new(section.name.clone())));
}

pub(crate) fn commit_section_rename(s: &mut State) {
    let Some((id, edit)) = s.features.tabs.section_rename.take() else {
        return;
    };
    let name = edit.text.trim().to_owned();
    if name.is_empty() {
        return;
    }
    if let Some(section) = s.features.tabs.sections.iter_mut().find(|section| section.id == id) {
        section.name = name;
        persist(s);
    }
}

pub(crate) fn delete_section(s: &mut State, id: &str) {
    s.features.tabs.sections.retain(|section| section.id != id);
    persist(s);
}

pub(crate) fn sections_section(s: &State, l: Look) -> Option<El> {
    if s.features.tabs.sections.is_empty() {
        return None;
    }
    let t = l.theme.t;
    let mut root = col().key("sidebar-sections").pt(12.0).gap(2.0);
    for section in &s.features.tabs.sections {
        let editing = s
            .features
            .tabs
            .section_rename
            .as_ref()
            .is_some_and(|(id, _)| id == &section.id);
        let section_id = section.id.clone();
        let delete_id = section.id.clone();
        let mut header = row()
            .key(format!("section-heading-{}", section.id))
            .w_full()
            .min_w(0.0)
            .min_h(26.0)
            .px(10.0)
            .gap(4.0)
            .center_y();
        if editing {
            let edit = &s
                .features
                .tabs
                .section_rename
                .as_ref()
                .expect("section rename exists")
                .1;
            header = header
                .child(
                    rune::text_input(edit, l.styles.ui_label)
                        .key(format!("section-rename-input-{}", section.id))
                        .label("Section name")
                        .single_line()
                        .grow(1.0)
                        .min_w(0.0)
                        .min_h(24.0)
                        .px(6.0)
                        .radius(4.0)
                        .fill(t.bg)
                        .border(1.0, l.theme.accent)
                        .color(t.text)
                        .on_edit(|s: &mut State| {
                            &mut s
                                .features
                                .tabs
                                .section_rename
                                .as_mut()
                                .expect("section rename exists")
                                .1
                        }),
                )
                .child(
                    el().key(format!("section-rename-save-{}", section.id))
                        .role("button")
                        .label("Save section name")
                        .min_h(22.0)
                        .px(6.0)
                        .center()
                        .radius(4.0)
                        .fill(l.theme.accent)
                        .focusable(true)
                        .child(text("Save").font(l.styles.ui_label).color(t.bg))
                        .on_press(|s: &mut State, _tx: &mut Tx| commit_section_rename(s)),
                );
        } else {
            header = header
                .child(
                    text(section.name.clone())
                        .key(format!("section-name-{}", section.id))
                        .font(l.styles.ui_section.tracking(0.5))
                        .color(t.text_secondary)
                        .grow(1.0)
                        .min_w(0.0)
                        .max_lines(1)
                        .truncate(),
                )
                .child(
                    el().key(format!("section-rename-{}", section.id))
                        .role("button")
                        .label("Rename section")
                        .min_h(22.0)
                        .px(5.0)
                        .center()
                        .radius(4.0)
                        .hover(t.hover)
                        .focusable(true)
                        .child(text("Rename").font(l.styles.ui_label).color(t.text_secondary))
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            begin_section_rename(s, &section_id);
                        }),
                );
        }
        header = header.child(
            el().key(format!("section-delete-{}", section.id))
                .role("button")
                .label("Delete section")
                .size(22.0, 22.0)
                .center()
                .radius(4.0)
                .hover(t.hover)
                .focusable(true)
                .child(icon(&ICON_CLOSE, 10.0).color(t.text_secondary))
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    delete_section(s, &delete_id);
                }),
        );
        root = root.child(header);
        for id in section.sessions.iter().filter(|id| !is_hidden(s, id)) {
            root = root.child(sidebar_session_row(
                s,
                l,
                id,
                &format!("section-{}-session", section.id),
            ));
        }
    }
    Some(root)
}

pub(crate) fn recent_section(s: &State, l: Look) -> Option<El> {
    let recent: Vec<String> = s
        .features
        .tabs
        .recent_sessions
        .iter()
        .filter(|id| {
            !is_pinned(s, id)
                && !is_hidden(s, id)
                && s.session_meta
                    .get(*id)
                    .is_none_or(|meta| !meta.archived)
        })
        .take(8)
        .cloned()
        .collect();
    if recent.is_empty() {
        return None;
    }
    let t = l.theme.t;
    let mut root = col().key("recent-sessions").pt(12.0);
    root = root.child(
        row()
            .key("recent-heading-row")
            .w_full()
            .px(10.0)
            .child(
                text("Recent")
                    .font(l.styles.ui_section.tracking(0.5))
                    .color(t.text_secondary),
            ),
    );
    for id in recent {
        if s.open_session.as_deref() == Some(id.as_str()) {
            continue;
        }
        root = root.child(sidebar_session_row(s, l, &id, "recent-session"));
    }
    Some(root)
}

pub(crate) fn hidden_section(s: &State, l: Look) -> Option<El> {
    if s.features.tabs.hidden_sessions.is_empty() {
        return None;
    }
    let t = l.theme.t;
    let mut root = col().key("hidden-sessions").pt(12.0);
    let count = s.features.tabs.hidden_sessions.len();
    root = root.child(
        row()
            .key("hidden-heading-row")
            .role("button")
            .label("Toggle hidden sessions")
            .w_full()
            .min_h(26.0)
            .px(10.0)
            .gap(6.0)
            .center_y()
            .radius(5.0)
            .hover(t.hover)
            .focusable(true)
            .child(
                text(if s.features.tabs.hidden_open { "▾" } else { "▸" })
                    .font(l.styles.ui_label)
                    .color(t.text_secondary),
            )
            .child(
                text(format!("Hidden ({count})"))
                    .font(l.styles.ui_section.tracking(0.5))
                    .color(t.text_secondary)
                    .grow(1.0),
            )
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.features.tabs.hidden_open = !s.features.tabs.hidden_open;
            }),
    );
    if !s.features.tabs.hidden_open {
        return Some(root);
    }
    for id in &s.features.tabs.hidden_sessions {
        let id_owned = id.clone();
        let until_reply = is_hidden_until_reply(s, id);
        let title = s
            .session_meta
            .get(id)
            .and_then(|meta| meta.title.clone())
            .unwrap_or_else(|| id.clone());
        let title = if until_reply {
            format!("{title} (until reply)")
        } else {
            title
        };
        let unhide_id = id.clone();
        root = root.child(
            row()
                .key(format!("hidden-session-{id}"))
                .min_h(28.0)
                .px(10.0)
                .gap(6.0)
                .center_y()
                .radius(5.0)
                .child(
                    text(title)
                        .font(l.styles.ui_label)
                        .color(t.text_secondary)
                        .grow(1.0)
                        .min_w(0.0)
                        .max_lines(1)
                        .truncate(),
                )
                .child(
                    el().key(format!("hidden-session-unhide-{id}"))
                        .role("button")
                        .label("Unhide session")
                        .min_h(22.0)
                        .px(6.0)
                        .center()
                        .radius(4.0)
                        .hover(t.hover)
                        .focusable(true)
                        .child(text("Show").font(l.styles.ui_label).color(l.theme.accent))
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            toggle_hidden(s, &unhide_id);
                        }),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    open_session(s, id_owned.clone());
                }),
        );
    }
    Some(root)
}

fn sidebar_session_row(s: &State, l: Look, id: &str, prefix: &str) -> El {
    let t = l.theme.t;
    let title = s
        .session
        .as_ref()
        .filter(|session| session.id == id)
        .and_then(|session| session.title.clone())
        .or_else(|| {
            s.session_meta
                .get(id)
                .and_then(|meta| meta.title.clone())
        })
        .unwrap_or_else(|| id.to_owned());
    let open = s.open_session.as_deref() == Some(id);
    let pinned = is_pinned(s, id);
    let hidden = is_hidden(s, id);
    let menu_id = id.to_owned();
    let menu_title = title.clone();
    let archived = s
        .session_meta
        .get(id)
        .is_some_and(|meta| meta.archived);
    row()
        .key(format!("{prefix}-{id}"))
        .role("button")
        .label(format!("Open session {title}"))
        .min_h(30.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .fill(if open { t.hover } else { Color::TRANSPARENT })
        .hover(t.hover)
        .focusable(true)
        .child(
            text(title)
                .font(l.styles.ui_body)
                .color(if open { t.text } else { t.text_secondary })
                .grow(1.0)
                .min_w(0.0)
                .max_lines(1)
                .truncate(),
        )
        .on_press({
            let open_id = menu_id.clone();
            move |s: &mut State, _tx: &mut Tx| open_session(s, open_id.clone())
        })
        .on_secondary_press(move |_s: &mut State, press: PointerPress, tx: &mut Tx| {
            open_session_context_menu(
                tx,
                menu_id.clone(),
                menu_title.clone(),
                archived,
                pinned,
                hidden,
                press,
            );
        })
}
