//! Android share-target intake and target selection.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use rune::Waker;
use rune::{FileHandle, ScrollSpec, SharedContent, Tx, col, el, icon, row, text};

use crate::*;

static NEXT_SHARE_OWNER: AtomicU64 = AtomicU64::new(1);

pub(crate) struct ShareState {
    owner: u64,
    pub target_open: bool,
    pub selected_project: Option<String>,
    pub texts: Vec<String>,
    pub attachments: Vec<ComposerAttachment>,
    pub loading: usize,
    pub errors: Vec<String>,
    pub generation: u64,
}

impl Default for ShareState {
    fn default() -> Self {
        Self {
            owner: NEXT_SHARE_OWNER.fetch_add(1, Ordering::Relaxed),
            target_open: false,
            selected_project: None,
            texts: Vec::new(),
            attachments: Vec::new(),
            loading: 0,
            errors: Vec::new(),
            generation: 0,
        }
    }
}

impl ShareState {
    pub(crate) fn has_content(&self) -> bool {
        !self.texts.is_empty()
            || !self.attachments.is_empty()
            || self.loading > 0
            || !self.errors.is_empty()
    }
}

struct ShareFileResult {
    owner: u64,
    generation: u64,
    result: Result<ComposerAttachment, String>,
}

static SHARE_FILE_RESULTS: Mutex<Vec<ShareFileResult>> = Mutex::new(Vec::new());
static SHARE_WAKER: Mutex<Option<Waker>> = Mutex::new(None);

pub(crate) fn set_share_waker(waker: Waker) {
    if let Ok(mut slot) = SHARE_WAKER.lock() {
        *slot = Some(waker);
    }
}

fn push_share_file_result(result: ShareFileResult) {
    if let Ok(mut queue) = SHARE_FILE_RESULTS.lock() {
        queue.push(result);
    }
}

fn take_share_file_results(owner: u64) -> Vec<ShareFileResult> {
    let Ok(mut queue) = SHARE_FILE_RESULTS.lock() else {
        return Vec::new();
    };
    let mut mine = Vec::new();
    let mut rest = Vec::new();
    for result in queue.drain(..) {
        if result.owner == owner {
            mine.push(result);
        } else {
            rest.push(result);
        }
    }
    queue.extend(rest);
    mine
}

fn shared_attachment(file: &FileHandle) -> Result<ComposerAttachment, String> {
    match prepare_attachment(file)? {
        Payload::AttachmentReady {
            name,
            uri,
            is_image,
        } => Ok(ComposerAttachment {
            file: PromptFileAttachment {
                uri,
                name: Some(name),
                mention: None,
            },
            is_image,
        }),
        _ => Err("Could not read shared attachment".to_owned()),
    }
}

fn spawn_shared_attachment(owner: u64, file: FileHandle, generation: u64) {
    thread::spawn(move || {
        let result = shared_attachment(&file);
        push_share_file_result(ShareFileResult {
            owner,
            generation,
            result,
        });
        let waker = SHARE_WAKER.lock().ok().and_then(|slot| slot.clone());
        if let Some(waker) = waker {
            waker();
        }
    });
}

fn strip_html(input: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn shared_text(content: &SharedContent) -> Option<String> {
    if let Some(text) = content
        .text
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        return Some(text.to_owned());
    }
    if content.files.is_empty() {
        if let Some(subject) = content
            .subject
            .as_deref()
            .map(str::trim)
            .filter(|subject| !subject.is_empty())
        {
            return Some(subject.to_owned());
        }
        if let Some(html) = content.html.as_deref() {
            let stripped = strip_html(html);
            if !stripped.is_empty() {
                return Some(stripped);
            }
        }
    }
    None
}

fn append_composer_text(s: &mut State, value: &str) {
    let chunk = value.trim();
    if chunk.is_empty() {
        return;
    }
    let existing = s.composer.text.trim_end();
    let combined = if existing.is_empty() {
        chunk.to_owned()
    } else {
        format!("{existing}\n{chunk}")
    };
    let focused = s.composer.focused;
    s.composer = TextEdit::new(combined);
    s.composer.focused = focused;
    s.autocomplete.last_text = s.composer.text.clone();
    s.autocomplete.last_focus = s.composer.focus;
    s.autocomplete.close_popup();
    s.autocomplete.dismissed = None;
}

fn add_composer_attachment(s: &mut State, attachment: ComposerAttachment) -> bool {
    if s.composer_files
        .iter()
        .any(|item| item.file.uri == attachment.file.uri)
    {
        return false;
    }
    s.composer_files.push(attachment);
    true
}

fn current_share_project(s: &State) -> Option<String> {
    let project_id = s
        .session
        .as_ref()
        .map(|session| session.project_id.clone())
        .or_else(|| {
            s.open_session
                .as_ref()
                .and_then(|id| s.session_meta.get(id))
                .map(|meta| meta.project_id.clone())
        })?;
    s.projects
        .iter()
        .any(|project| project.id == project_id)
        .then_some(project_id)
}

fn effective_share_project(s: &State) -> Option<String> {
    if let Some(selected) = &s.share.selected_project
        && s.projects.iter().any(|project| &project.id == selected)
    {
        return Some(selected.clone());
    }
    current_share_project(s).or_else(|| ordered_projects(s).first().map(|project| project.id.clone()))
}

pub(crate) fn prepare_share_target(s: &mut State) -> bool {
    if !s.share.target_open {
        return false;
    }
    let selected = effective_share_project(s);
    let changed = s.share.selected_project != selected;
    s.share.selected_project = selected.clone();
    if let Some(project_id) = selected {
        if changed || !s.project_sessions.contains_key(&project_id) {
            s.request_project_sessions(&project_id);
        }
        if changed || !s.project_worktrees.contains_key(&project_id) {
            s.request_project_worktrees(&project_id);
        }
    }
    changed
}

pub(crate) fn open_share_target(s: &mut State) {
    if !s.share.has_content() {
        return;
    }
    close_session_dialogs(s);
    s.mobile_server_settings = false;
    s.share.target_open = true;
    s.mobile_drawer_open = false;
    s.show_settings = false;
    s.autocomplete.close_popup();
    s.session_options.close_popup();
    s.attachment_menu_open = false;
    prepare_share_target(s);
}

pub(crate) fn apply_share_snapshot(s: &mut State) {
    if s.share.texts.is_empty() && s.share.attachments.is_empty() {
        return;
    }
    for value in s.share.texts.clone() {
        append_composer_text(s, &value);
    }
    for attachment in s.share.attachments.clone() {
        add_composer_attachment(s, attachment);
    }
    s.attachment_loading = s.attachment_loading.max(s.share.loading);
}

pub(crate) fn clear_after_send(s: &mut State) {
    s.share.generation = s.share.generation.wrapping_add(1);
    s.share.texts.clear();
    s.share.attachments.clear();
    s.share.errors.clear();
    s.share.loading = 0;
    s.share.target_open = false;
    s.share.selected_project = None;
}

pub(crate) fn forget_attachment(s: &mut State, uri: &str) {
    s.share
        .attachments
        .retain(|attachment| attachment.file.uri != uri);
}

pub(crate) fn receive_shared_content(s: &mut State, content: SharedContent, _tx: &mut Tx) {
    let mut added = false;
    if let Some(value) = shared_text(&content) {
        append_composer_text(s, &value);
        s.share.texts.push(value);
        added = true;
    }
    for file in content.files {
        added = true;
        s.share.loading += 1;
        s.attachment_loading += 1;
        spawn_shared_attachment(s.share.owner, file, s.share.generation);
    }
    if !added {
        return;
    }
    close_session_dialogs(s);
    s.mobile_server_settings = false;
    s.share.target_open = true;
    s.share.errors.clear();
    s.mobile_drawer_open = false;
    s.show_settings = false;
    s.autocomplete.close_popup();
    s.session_options.close_popup();
    s.attachment_menu_open = false;
    s.share.selected_project = current_share_project(s);
    prepare_share_target(s);
}

pub(crate) fn poll_share_results(s: &mut State) -> bool {
    let results = take_share_file_results(s.share.owner);
    if results.is_empty() {
        return false;
    }
    let mut changed = false;
    for result in results {
        let was_loading = s.attachment_loading;
        s.attachment_loading = s.attachment_loading.saturating_sub(1);
        if s.attachment_loading != was_loading {
            changed = true;
        }
        if result.generation != s.share.generation {
            continue;
        }
        s.share.loading = s.share.loading.saturating_sub(1);
        changed = true;
        match result.result {
            Ok(attachment) => {
                if !s
                    .share
                    .attachments
                    .iter()
                    .any(|item| item.file.uri == attachment.file.uri)
                {
                    s.share.attachments.push(attachment.clone());
                }
                add_composer_attachment(s, attachment);
            }
            Err(error) => {
                if !s.share.errors.contains(&error) {
                    s.share.errors.push(error.clone());
                }
                s.notice = Some(error);
            }
        }
    }
    changed
}

fn share_session_title(session: &Session) -> String {
    session
        .title
        .clone()
        .map(|title| title.trim().to_owned())
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| session.id.clone())
}

fn project_session_entries(
    s: &State,
    project_id: &str,
) -> (bool, Vec<(String, String, String)>) {
    let loaded = s.project_sessions.contains_key(project_id)
        || s.project_worktrees.contains_key(project_id);
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    let detail_for = |id: &str, worktree: Option<&Worktree>| {
        if s.open_session.as_deref() == Some(id) {
            "Current session".to_owned()
        } else if let Some(worktree) = worktree {
            format!("Worktree · {}", worktree_label(worktree))
        } else {
            String::new()
        }
    };
    if let Some(session) = s
        .session
        .as_ref()
        .filter(|session| session.project_id == project_id)
        && seen.insert(session.id.clone())
    {
        entries.push((
            session.id.clone(),
            share_session_title(session),
            detail_for(&session.id, None),
        ));
    }
    if let Some(items) = s.project_sessions.get(project_id) {
        for item in items {
            if !seen.insert(item.session.id.clone()) {
                continue;
            }
            let id = item.session.id.clone();
            entries.push((
                id.clone(),
                share_session_title(&item.session),
                detail_for(&id, None),
            ));
        }
    }
    if let Some(worktrees) = s.project_worktrees.get(project_id) {
        for item in worktrees {
            for session_item in &item.sessions {
                if !seen.insert(session_item.session.id.clone()) {
                    continue;
                }
                let id = session_item.session.id.clone();
                entries.push((
                    id.clone(),
                    share_session_title(&session_item.session),
                    detail_for(&id, Some(&item.worktree)),
                ));
            }
        }
    }
    (loaded, entries)
}

pub(crate) fn share_target_overlay(s: &State, l: Look, ww: f32, wh: f32) -> Option<El> {
    if !s.share.target_open {
        return None;
    }
    let t = l.theme.t;
    let mut root = modal_root("share-target-overlay", "Share to session", l, ww, wh);
    let panel = modal_panel(
        "share-target-dialog",
        l,
        ww,
        wh,
        (ww - 40.0).max(320.0).min(460.0),
        (wh - 96.0).max(360.0).min(620.0),
    );
    let header = modal_header(
        "share-target",
        "Share to session",
        l,
        "share-target-close",
        close_session_dialogs,
    );
    let mut panel = panel.child(header);

    let combined_text = s.share.texts.join("\n");
    let mut preview = col()
        .key("share-target-preview")
        .w_full()
        .min_w(0.0)
        .padding(10.0)
        .gap(6.0)
        .radius(8.0)
        .fill(t.bg)
        .border(1.0, t.card_border);
    if !combined_text.trim().is_empty() {
        preview = preview.child(
            text(truncate_chars(&collapse_text(&combined_text), 180))
                .key("share-target-text")
                .font(l.styles.ui_label)
                .color(t.text)
                .max_lines(3)
                .wrap_anywhere()
                .w_full()
                .min_w(0.0),
        );
    }
    for (index, attachment) in s.share.attachments.iter().enumerate() {
        let name = attachment
            .file
            .name
            .clone()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Attachment".to_owned());
        preview = preview.child(
            row()
                .key(format!("share-target-file-{index}"))
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .center_y()
                .child(
                    icon(
                        if attachment.is_image {
                            &ICON_PICTURE
                        } else {
                            &ICON_FOLDER
                        },
                        14.0,
                    )
                    .color(t.text_secondary),
                )
                .child(
                    text(name)
                        .font(l.styles.ui_label)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .max_lines(1)
                        .truncate(),
                ),
        );
    }
    if s.share.loading > 0 {
        preview = preview.child(
            text(format!(
                "Preparing {} attachment{}…",
                s.share.loading,
                if s.share.loading == 1 { "" } else { "s" }
            ))
            .key("share-target-loading")
            .font(l.styles.ui_label)
            .color(t.text_secondary),
        );
    }
    for (index, error) in s.share.errors.iter().enumerate() {
        preview = preview.child(
            text(error.clone())
                .key(format!("share-target-error-{index}"))
                .font(l.styles.ui_label)
                .color(error_color(l.theme.dark))
                .wrap_anywhere()
                .w_full()
                .min_w(0.0),
        );
    }
    panel = panel.child(preview);

    let projects = ordered_projects(s);
    if projects.is_empty() {
        let loading = s
            .pending
            .values()
            .any(|request| matches!(request, Request::Projects));
        panel = panel.child(
            note(
                if loading {
                    "Loading projects…"
                } else {
                    "No projects available"
                },
                l,
            )
            .key(if loading {
                "share-target-projects-loading"
            } else {
                "share-target-no-projects"
            }),
        );
    } else {
        let selected = effective_share_project(s);
        let mut chips = row()
            .key("share-target-projects-content")
            .gap(6.0)
            .center_y();
        for project in &projects {
            let id = project.id.clone();
            let label = project_label(project);
            let is_selected = selected.as_deref() == Some(id.as_str());
            chips = chips.child(
                el().key(format!("share-project-{id}"))
                    .role("button")
                    .label(format!("Project {label}"))
                    .min_h(30.0)
                    .px(10.0)
                    .center()
                    .radius(6.0)
                    .fill(if is_selected {
                        l.theme.accent.alpha(0.18)
                    } else {
                        t.bg
                    })
                    .border(
                        1.0,
                        if is_selected {
                            l.theme.accent
                        } else {
                            t.card_border
                        },
                    )
                    .hover(t.hover)
                    .press(t.press)
                    .focusable(true)
                    .child(
                        text(label)
                            .font(l.styles.ui_label)
                            .color(t.text)
                            .max_lines(1),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.share.selected_project = Some(id.clone());
                        prepare_share_target(s);
                    }),
            );
        }
        panel = panel.child(
            col()
                .key("share-target-projects")
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .child(
                    text("Project")
                        .font(l.styles.ui_label)
                        .color(t.text_secondary),
                )
                .child(
                    row()
                        .key("share-target-projects-scroll")
                        .w_full()
                        .min_w(0.0)
                        .h(34.0)
                        .scroll_x()
                        .child(chips),
                ),
        );

        if let Some(selected_id) = selected {
            if let Some(project) = projects.iter().find(|project| project.id == selected_id) {
                let directory = project.canonical.clone();
                let label = project_label(project);
                panel = panel.child(
                    el().key(format!("share-new-session-{selected_id}"))
                        .role("button")
                        .label(format!("New session in {label}"))
                        .w_full()
                        .min_w(0.0)
                        .min_h(34.0)
                        .px(10.0)
                        .center()
                        .radius(6.0)
                        .fill(l.theme.accent.alpha(0.18))
                        .border(1.0, l.theme.accent)
                        .hover(t.hover)
                        .press(t.press)
                        .focusable(true)
                        .child(
                            row()
                                .gap(8.0)
                                .center_y()
                                .child(
                                    text("+")
                                        .font(l.styles.ui_label)
                                        .color(l.theme.accent),
                                )
                                .child(
                                    text(format!("New session in {label}"))
                                        .font(l.styles.ui_label)
                                        .color(t.text)
                                        .max_lines(1),
                                ),
                        )
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            create_session_in_directory(s, directory.clone());
                        }),
                );
            }
            let (loaded, entries) = project_session_entries(s, &selected_id);
            let mut list = col()
                .key("share-target-sessions-list")
                .w_full()
                .min_w(0.0)
                .gap(2.0);
            if entries.is_empty() {
                if loaded {
                    list = list.child(
                        note("No sessions in this project yet", l)
                            .key("share-target-no-sessions"),
                    );
                } else {
                    list = list.child(
                        note("Loading sessions…", l).key("share-target-sessions-loading"),
                    );
                }
            } else {
                for (session_id, title, detail) in entries {
                    let id = session_id.clone();
                    list = list.child(
                        dialog_list_row(format!("share-session-{session_id}"), title, detail, l)
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                open_session(s, id.clone());
                                tx.focus_when_shown("composer", false);
                            }),
                    );
                }
            }
            panel = panel.child(
                col()
                    .key("share-target-sessions")
                    .w_full()
                    .min_w(0.0)
                    .shrink()
                    .grow(1.0)
                    .min_h(0.0)
                    .gap(4.0)
                    .child(
                        text("Session")
                            .font(l.styles.ui_label)
                            .color(t.text_secondary),
                    )
                    .child(
                        col()
                            .key("share-target-sessions-scroll")
                            .w_full()
                            .min_w(0.0)
                            .shrink()
                            .grow(1.0)
                            .min_h(0.0)
                            .scroll(ScrollSpec::default())
                            .child(list),
                    ),
            );
        }
    }

    root = root.child(panel);
    Some(root)
}
