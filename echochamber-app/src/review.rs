//! Review panel: per-file diffs, line comments, session diff and VCS diff.

use rune::{ScrollSpec, TextEdit, col, el, icon, row, text, Tx};

use crate::*;
use crate::files::absolute_path;

#[derive(Default)]
pub(crate) struct ReviewState {
    pub open: bool,
    pub mode: ReviewMode,
    pub directory: Option<String>,
    pub files: Vec<FileDiffInfo>,
    pub loading: bool,
    pub error: Option<String>,
    pub selected: Option<String>,
    pub comments: Vec<ReviewComment>,
    pub active_line: Option<(String, usize)>,
    pub comment_edit: TextEdit,
    pub split: bool,
}

#[derive(Clone)]
pub(crate) struct ReviewComment {
    pub file: String,
    pub line: usize,
    pub side: String,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum ReviewMode {
    #[default]
    Turn,
    Git,
    Branch,
}

impl ReviewMode {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Turn => "Turn",
            Self::Git => "Git",
            Self::Branch => "Branch",
        }
    }

    pub(crate) fn vcs_mode(self) -> Option<VcsMode> {
        match self {
            Self::Turn => None,
            Self::Git => Some(VcsMode::Working),
            Self::Branch => Some(VcsMode::Branch),
        }
    }
}

pub(crate) fn open_review_panel(s: &mut State) {
    s.features.review.directory = current_session_directory(s)
        .or_else(|| ordered_projects(s).first().map(|p| p.canonical.clone()));
    refresh(s);
    panels::open_panel_default(s, features::SidePanel::Review);
}

pub(crate) fn close_review_panel(s: &mut State) {
    panels::close_panel(s, features::SidePanel::Review);
}

pub(crate) fn refresh(s: &mut State) {
    let mode = s.features.review.mode;
    let directory = current_session_directory(s)
        .or_else(|| s.features.review.directory.clone())
        .or_else(|| ordered_projects(s).first().map(|p| p.canonical.clone()));
    s.features.review.directory = directory.clone();
    s.features.review.loading = true;
    s.features.review.error = None;
    if let Some(vcs_mode) = mode.vcs_mode() {
        let Some(directory) = directory else {
            s.features.review.loading = false;
            s.features.review.error = Some("No project directory for review".to_owned());
            return;
        };
        s.enqueue(Request::VcsDiff {
            directory,
            mode: vcs_mode,
        });
    } else if let Some(session) = s.open_session.clone() {
        s.enqueue(Request::SessionDiff { session });
    } else {
        s.features.review.loading = false;
        s.features.review.error = Some("No open session for session diff".to_owned());
    }
}

pub(crate) fn set_mode(s: &mut State, mode: ReviewMode) {
    if s.features.review.mode != mode {
        s.features.review.mode = mode;
        s.features.review.files.clear();
        s.features.review.selected = None;
        s.features.review.active_line = None;
    }
    refresh(s);
}

pub(crate) fn handle_session_diff(
    s: &mut State,
    session_id: String,
    files: Vec<FileDiffInfo>,
) -> bool {
    if s.open_session.as_deref() != Some(session_id.as_str()) {
        return false;
    }
    apply_files(s, files);
    true
}

pub(crate) fn handle_vcs_diff(
    s: &mut State,
    directory: String,
    files: Vec<FileDiffInfo>,
) -> bool {
    if s.features.review.directory.as_deref() != Some(directory.as_str()) {
        return false;
    }
    apply_files(s, files);
    true
}

fn apply_files(s: &mut State, files: Vec<FileDiffInfo>) {
    let r = &mut s.features.review;
    r.files = files;
    r.loading = false;
    r.error = None;
    if r
        .selected
        .as_deref()
        .is_none_or(|selected| !r.files.iter().any(|file| file.file == selected))
    {
        r.selected = r.files.first().map(|file| file.file.clone());
    }
}

pub(crate) fn handle_error(s: &mut State, error: String) -> bool {
    let r = &mut s.features.review;
    r.loading = false;
    r.error = Some(error);
    true
}

#[derive(Clone, Debug)]
pub(crate) struct DiffLine {
    pub kind: char,
    pub old_no: Option<u32>,
    pub new_no: Option<u32>,
    pub text: String,
}

pub(crate) fn parse_patch(patch: &str) -> Vec<DiffLine> {
    let mut out = Vec::new();
    let mut old_no = 0u32;
    let mut new_no = 0u32;
    for raw in patch.lines() {
        if raw.starts_with("@@") {
            if let Some((old, new)) = parse_hunk_header(raw) {
                old_no = old;
                new_no = new;
                out.push(DiffLine {
                    kind: '@',
                    old_no: None,
                    new_no: None,
                    text: raw.to_owned(),
                });
            }
            continue;
        }
        if raw.starts_with("diff --git")
            || raw.starts_with("index ")
            || raw.starts_with("--- ")
            || raw.starts_with("+++ ")
            || raw.starts_with("new file mode")
            || raw.starts_with("deleted file mode")
            || raw.starts_with("similarity index")
            || raw.starts_with("rename ")
        {
            continue;
        }
        if raw.starts_with('+') {
            out.push(DiffLine {
                kind: '+',
                old_no: None,
                new_no: Some(new_no),
                text: raw[1..].to_owned(),
            });
            new_no = new_no.saturating_add(1);
        } else if raw.starts_with('-') {
            out.push(DiffLine {
                kind: '-',
                old_no: Some(old_no),
                new_no: None,
                text: raw[1..].to_owned(),
            });
            old_no = old_no.saturating_add(1);
        } else if raw.starts_with(' ') {
            out.push(DiffLine {
                kind: ' ',
                old_no: Some(old_no),
                new_no: Some(new_no),
                text: raw[1..].to_owned(),
            });
            old_no = old_no.saturating_add(1);
            new_no = new_no.saturating_add(1);
        } else if raw.starts_with('\\') {
            continue;
        } else if !raw.is_empty() {
            out.push(DiffLine {
                kind: ' ',
                old_no: Some(old_no),
                new_no: Some(new_no),
                text: raw.to_owned(),
            });
        }
    }
    out
}

fn parse_hunk_header(header: &str) -> Option<(u32, u32)> {
    let mut parts = header.split_whitespace();
    let _at = parts.next()?;
    let old = parts.next()?.trim_start_matches('-');
    let new = parts.next()?.trim_start_matches('+');
    let old_start = old.split(',').next()?.parse::<u32>().ok()?;
    let new_start = new.split(',').next()?.parse::<u32>().ok()?;
    Some((old_start, new_start))
}

pub(crate) fn add_comment(s: &mut State, file: String, line: usize, side: String) {
    let text = s.features.review.comment_edit.text.trim().to_owned();
    if text.is_empty() {
        return;
    }
    s.features.review.comments.push(ReviewComment {
        file,
        line,
        side,
        text,
    });
    s.features.review.comment_edit = TextEdit::default();
    s.features.review.active_line = None;
}

pub(crate) fn review_panel(s: &State, l: Look, width: f32) -> El {
    let t = l.theme.t;
    let r = &s.features.review;
    let mut header = row()
        .key("review-header")
        .w_full()
        .min_h(48.0)
        .px(12.0)
        .gap(6.0)
        .center_y()
        .child(icon(&ICON_WRITE, 15.0).color(t.text_secondary))
        .child(
            text("Review")
                .font(l.styles.ui_body)
                .color(t.text)
                .grow(1.0)
                .min_w(0.0),
        );
    header = header
        .child(panels::mode_buttons_for(s, l, features::SidePanel::Review))
        .child(
        el().key("review-refresh")
            .role("button")
            .label("Refresh review diff")
            .size(28.0, 28.0)
            .center()
            .radius(5.0)
            .hover(t.hover)
            .focusable(true)
            .child(icon(&ICON_REFRESH, 13.0).color(t.text_secondary))
            .on_press(|s: &mut State, _tx: &mut Tx| refresh(s)),
    );
    header = header.child(
        el().key("review-close")
            .role("button")
            .label("Close review")
            .size(28.0, 28.0)
            .center()
            .radius(5.0)
            .hover(t.hover)
            .focusable(true)
            .child(icon(&ICON_CLOSE, 13.0).color(t.text_secondary))
            .on_press(|s: &mut State, _tx: &mut Tx| close_review_panel(s)),
    );
    let mut modes = row().key("review-modes").w_full().gap(4.0).px(12.0).pb(6.0);
    for mode in [ReviewMode::Turn, ReviewMode::Git, ReviewMode::Branch] {
        let active = r.mode == mode;
        modes = modes.child(
            el().key(format!("review-mode-{}", mode.label().to_lowercase()))
                .role("button")
                .label(format!("Show {} diff", mode.label()))
                .min_h(24.0)
                .px(8.0)
                .center()
                .radius(5.0)
                .fill(if active { l.theme.accent.alpha(0.18) } else { t.hover })
                .border(1.0, if active { l.theme.accent } else { t.card_border })
                .focusable(true)
                .child(
                    text(mode.label())
                        .font(l.styles.ui_label)
                        .color(if active { t.text } else { t.text_secondary }),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| set_mode(s, mode)),
        );
    }
    let mut layout = row()
        .key("review-layout")
        .w_full()
        .gap(4.0)
        .px(12.0)
        .pb(6.0);
    for (split, label, key) in [
        (false, "Unified", "review-layout-unified"),
        (true, "Split", "review-layout-split"),
    ] {
        let active = r.split == split;
        layout = layout.child(
            el().key(key)
                .role("button")
                .label(format!("{label} diff layout"))
                .min_h(24.0)
                .px(8.0)
                .center()
                .radius(5.0)
                .fill(if active { l.theme.accent.alpha(0.18) } else { t.hover })
                .border(1.0, if active { l.theme.accent } else { t.card_border })
                .focusable(true)
                .child(
                    text(label)
                        .font(l.styles.ui_label)
                        .color(if active { t.text } else { t.text_secondary }),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.features.review.split = split;
                }),
        );
    }
    let mut body = col()
        .key("review-body")
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0)
        .padding(12.0)
        .gap(8.0)
        .scroll(ScrollSpec::default());
    if r.loading {
        body = body.child(note("Loading diff…", l));
    } else if let Some(error) = &r.error {
        body = body.child(
            text(error.clone())
                .font(l.styles.ui_label)
                .color(error_color(l.theme.dark))
                .wrap_anywhere(),
        );
    } else if r.files.is_empty() {
        body = body.child(note("No changes", l));
    } else {
        let total_add: u64 = r.files.iter().map(|file| file.additions).sum();
        let total_del: u64 = r.files.iter().map(|file| file.deletions).sum();
        body = body.child(
            text(format!(
                "{} changed files · +{} −{}",
                r.files.len(),
                total_add,
                total_del
            ))
            .font(l.styles.ui_label)
            .color(t.text_secondary),
        );
        let mut last_folder: Option<String> = None;
        for file in &r.files {
            let folder = file
                .file
                .rsplit_once('/')
                .map(|(dir, _)| dir.to_owned())
                .unwrap_or_else(|| "(root)".to_owned());
            if last_folder.as_deref() != Some(folder.as_str()) {
                body = body.child(
                    row()
                        .key(format!("review-folder-{folder}"))
                        .w_full()
                        .min_w(0.0)
                        .pt(4.0)
                        .gap(6.0)
                        .center_y()
                        .child(icon(&ICON_FOLDER, 12.0).color(t.text_secondary))
                        .child(
                            text(folder.clone())
                                .font(l.styles.ui_section)
                                .color(t.text_secondary),
                        ),
                );
                last_folder = Some(folder);
            }
            let selected = r.selected.as_deref() == Some(file.file.as_str());
            let reveal_path = absolute_path(
                r.directory.as_deref().unwrap_or_default(),
                &file.file,
            );
            let mut file_header = row()
                .key(format!("review-file-{}", file.file))
                .role("button")
                .label(format!("Toggle diff for {}", file.file))
                .w_full()
                .min_w(0.0)
                .min_h(30.0)
                .px(8.0)
                .gap(6.0)
                .center_y()
                .radius(5.0)
                .fill(if selected { t.hover } else { t.bg })
                .focusable(true)
                .child(
                    text(if selected { "▾" } else { "▸" })
                        .font(l.styles.ui_label)
                        .color(t.text_secondary),
                )
                .child(
                    text(file.file.clone())
                        .font(l.styles.ui_label)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .max_lines(1)
                        .truncate(),
                )
                .child(
                    text(format!("+{} −{}", file.additions, file.deletions))
                        .font(l.styles.ui_label)
                        .color(t.text_secondary),
                );
            let open_file_name = file.file.clone();
            file_header = file_header.on_press(move |s: &mut State, _tx: &mut Tx| {
                if s.features.review.selected.as_deref() == Some(open_file_name.as_str()) {
                    s.features.review.selected = None;
                    s.features.review.active_line = None;
                } else {
                    s.features.review.selected = Some(open_file_name.clone());
                    s.features.review.active_line = None;
                }
            });
            body = body.child(file_header);
            let reveal2 = reveal_path.clone();
            let mut actions = row().w_full().gap(6.0).px(8.0);
            let file_for_open = file.file.clone();
            actions = actions.child(
                el().key(format!("review-open-{}", file.file))
                    .role("button")
                    .label(format!("Open {}", file.file))
                    .min_h(24.0)
                    .px(6.0)
                    .center()
                    .radius(4.0)
                    .hover(t.hover)
                    .focusable(true)
                    .child(text("Open").font(l.styles.ui_label).color(t.text))
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        let directory = s
                            .features
                            .review
                            .directory
                            .clone()
                            .unwrap_or_default();
                        let full = absolute_path(&directory, &file_for_open);
                        open_local_file(s, tx, &full, "");
                    }),
            );
            actions = actions.child(
                el().key(format!("review-reveal-{}", file.file))
                    .role("button")
                    .label(format!("Reveal {} in file manager", file.file))
                    .min_h(24.0)
                    .px(6.0)
                    .center()
                    .radius(4.0)
                    .hover(t.hover)
                    .focusable(true)
                    .child(text("Reveal").font(l.styles.ui_label).color(t.text))
                    .on_press(move |_s: &mut State, _tx: &mut Tx| {
                        files::spawn_reveal(&reveal2);
                    }),
            );
            body = body.child(actions);
            if !selected {
                continue;
            }
            let lines = parse_patch(&file.patch);
            if lines.is_empty() {
                body = body.child(note("No textual diff available", l));
            }
            if r.split {
                body = body.child(split_diff_view(r, &file.file, &lines, l, width));
                continue;
            }
            for (index, line) in lines.iter().enumerate() {
                let line_bg = match line.kind {
                    '+' => Some(ok_color(l.theme.dark).alpha(0.14)),
                    '-' => Some(error_color(l.theme.dark).alpha(0.12)),
                    '@' => Some(l.theme.accent.alpha(0.10)),
                    _ => None,
                };
                let number = line
                    .new_no
                    .or(line.old_no)
                    .map(|n| n.to_string())
                    .unwrap_or_default();
                let prefix = match line.kind {
                    '+' | '-' => line.kind.to_string(),
                    '@' => String::new(),
                    _ => " ".to_owned(),
                };
                let active = r
                    .active_line
                    .as_ref()
                    .is_some_and(|(f, i)| f == &file.file && *i == index);
                let mut line_row = row()
                    .key(format!("review-line-{}-{index}", file.file))
                    .role("button")
                    .label(format!("Add line comment at line {number}"))
                    .w_full()
                    .min_w(0.0)
                    .px(6.0)
                    .gap(6.0)
                    .radius(3.0)
                    .fill(if active {
                        l.theme.accent.alpha(0.14)
                    } else {
                        line_bg.unwrap_or(Color::TRANSPARENT)
                    })
                    .focusable(true)
                    .child(
                        text(number.clone())
                            .font(l.styles.conversation_mono)
                            .color(t.text_secondary)
                            .w(34.0)
                            .max_lines(1),
                    )
                    .child(
                        text(format!("{prefix}{}", line.text))
                            .font(l.styles.conversation_mono)
                            .color(t.text)
                            .grow(1.0)
                            .min_w(0.0)
                            .selectable(true)
                            .selection_color(selection_highlight(l)),
                    );
                if line.kind != '@' {
                    let file_name = file.file.clone();
                    let number_label = number.clone();
                    let side = if line.kind == '-' { "old" } else { "new" };
                    line_row = line_row.on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.features.review.active_line = Some((file_name.clone(), index));
                        s.features.review.comment_edit = TextEdit::default();
                        let _ = &number_label;
                        let _ = side;
                    });
                }
                body = body.child(line_row);
                if active {
                    let line_no = number.parse::<usize>().unwrap_or(0);
                    let side = if line.kind == '-' { "old" } else { "new" };
                    let file_name = file.file.clone();
                    let input = text_input(&r.comment_edit, l.styles.ui_label)
                        .key(format!("review-comment-input-{}-{index}", file.file))
                        .label("Line comment")
                        .placeholder("Comment on this line…", t.text_secondary)
                        .color(t.text)
                        .single_line()
                        .w_full()
                        .min_w(0.0)
                        .min_h(30.0)
                        .padding(6.0)
                        .radius(5.0)
                        .fill(t.bg)
                        .border(1.0, t.card_border)
                        .on_edit(|s: &mut State| &mut s.features.review.comment_edit)
                        .on_submit(move |s: &mut State, _tx: &mut Tx| {
                            add_comment(s, file_name.clone(), line_no, side.to_owned());
                        });
                    let add_file = file.file.clone();
                    let add = el().key(format!("review-comment-add-{}-{index}", file.file))
                        .role("button")
                        .label("Add comment")
                        .min_h(28.0)
                        .px(8.0)
                        .center()
                        .radius(5.0)
                        .fill(l.theme.accent)
                        .focusable(true)
                        .child(text("Comment").font(l.styles.ui_label).color(t.bg))
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            add_comment(s, add_file.clone(), line_no, side.to_owned());
                        });
                    body = body.child(
                        row()
                            .w_full()
                            .gap(6.0)
                            .px(8.0)
                            .pb(4.0)
                            .child(input.grow(1.0).min_w(0.0))
                            .child(add),
                    );
                }
            }
        }
    }
    if !r.comments.is_empty() {
        let mut comments_col = col()
            .key("review-comments")
            .w_full()
            .min_w(0.0)
            .gap(4.0)
            .pt(8.0);
        comments_col = comments_col.child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    text(format!("Line comments ({})", r.comments.len()))
                        .font(l.styles.ui_section)
                        .color(t.text_secondary)
                        .grow(1.0),
                )
                .child(
                    el().key("review-comments-quote-all")
                        .role("button")
                        .label("Quote all line comments in composer")
                        .min_h(24.0)
                        .px(8.0)
                        .center()
                        .radius(4.0)
                        .fill(l.theme.accent)
                        .focusable(true)
                        .child(text("Quote all").font(l.styles.ui_label).color(t.bg))
                        .on_press(|s: &mut State, _tx: &mut Tx| {
                            let comments = std::mem::take(&mut s.features.review.comments);
                            for comment in comments {
                                quote_file_comment(
                                    s,
                                    &comment.file,
                                    comment.line,
                                    &comment.side,
                                    &comment.text,
                                );
                            }
                        }),
                ),
        );
        for (index, comment) in r.comments.iter().enumerate() {
            let remove_index = index;
            let quote_file = comment.file.clone();
            let quote_line = comment.line;
            let quote_side = comment.side.clone();
            let quote_body = comment.text.clone();
            comments_col = comments_col.child(
                row()
                    .key(format!("review-comment-{index}"))
                    .w_full()
                    .min_w(0.0)
                    .px(8.0)
                    .py(4.0)
                    .gap(6.0)
                    .radius(5.0)
                    .fill(t.bg)
                    .child(
                        text(format!(
                            "{}:{} · {}",
                            comment.file, comment.line, comment.text
                        ))
                        .font(l.styles.ui_label)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap_anywhere(),
                    )
                    .child(
                        el().key(format!("review-comment-quote-{index}"))
                            .role("button")
                            .label("Quote comment in composer")
                            .min_h(22.0)
                            .px(6.0)
                            .center()
                            .radius(4.0)
                            .hover(t.hover)
                            .focusable(true)
                            .child(text("Quote").font(l.styles.ui_label).color(t.text))
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                quote_file_comment(
                                    s,
                                    &quote_file,
                                    quote_line,
                                    &quote_side,
                                    &quote_body,
                                );
                            }),
                    )
                    .child(
                        el().key(format!("review-comment-remove-{index}"))
                            .role("button")
                            .label("Remove comment")
                            .size(22.0, 22.0)
                            .center()
                            .radius(4.0)
                            .hover(t.hover)
                            .focusable(true)
                            .child(icon(&ICON_CLOSE, 10.0).color(t.text_secondary))
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                if remove_index < s.features.review.comments.len() {
                                    s.features.review.comments.remove(remove_index);
                                }
                            }),
                    ),
            );
        }
        body = body.child(comments_col);
    }
    col()
        .key("review-panel")
        .w(width)
        .h_full()
        .fill(t.card)
        .border(1.0, t.separator)
        .child(header)
        .child(modes)
        .child(layout)
        .child(body)
}

#[derive(Clone)]
struct SplitLine {
    source: usize,
    no: u32,
    kind: Option<char>,
    text: String,
}

struct SplitRow {
    old: Option<SplitLine>,
    new: Option<SplitLine>,
}

fn split_diff_rows(lines: &[DiffLine]) -> Vec<SplitRow> {
    let mut rows = Vec::new();
    let mut index = 0usize;
    while index < lines.len() {
        let line = &lines[index];
        match line.kind {
            '@' => {
                rows.push(SplitRow {
                    old: None,
                    new: Some(SplitLine {
                        source: index,
                        no: 0,
                        kind: Some('@'),
                        text: line.text.clone(),
                    }),
                });
                index += 1;
            }
            ' ' => {
                let source = index;
                rows.push(SplitRow {
                    old: line.old_no.map(|no| SplitLine {
                        source,
                        no,
                        kind: None,
                        text: line.text.clone(),
                    }),
                    new: line.new_no.map(|no| SplitLine {
                        source,
                        no,
                        kind: None,
                        text: line.text.clone(),
                    }),
                });
                index += 1;
            }
            '-' | '+' => {
                let mut deletes: Vec<SplitLine> = Vec::new();
                let mut adds: Vec<SplitLine> = Vec::new();
                while index < lines.len() && lines[index].kind == '-' {
                    let l = &lines[index];
                    deletes.push(SplitLine {
                        source: index,
                        no: l.old_no.unwrap_or(0),
                        kind: Some('-'),
                        text: l.text.clone(),
                    });
                    index += 1;
                }
                while index < lines.len() && lines[index].kind == '+' {
                    let l = &lines[index];
                    adds.push(SplitLine {
                        source: index,
                        no: l.new_no.unwrap_or(0),
                        kind: Some('+'),
                        text: l.text.clone(),
                    });
                    index += 1;
                }
                if deletes.is_empty() && adds.is_empty() {
                    index += 1;
                    continue;
                }
                let count = deletes.len().max(adds.len());
                for i in 0..count {
                    rows.push(SplitRow {
                        old: deletes.get(i).cloned(),
                        new: adds.get(i).cloned(),
                    });
                }
            }
            _ => index += 1,
        }
    }
    rows
}

fn split_comment_editor(
    r: &ReviewState,
    file: &str,
    source: usize,
    line_no: usize,
    side: &str,
    l: Look,
) -> El {
    let t = l.theme.t;
    let file_name = file.to_owned();
    let side_owned = side.to_owned();
    let input = text_input(&r.comment_edit, l.styles.ui_label)
        .key(format!("review-comment-input-{file}-{source}"))
        .label("Line comment")
        .placeholder("Comment on this line…", t.text_secondary)
        .color(t.text)
        .single_line()
        .w_full()
        .min_w(0.0)
        .min_h(30.0)
        .padding(6.0)
        .radius(5.0)
        .fill(t.bg)
        .border(1.0, t.card_border)
        .on_edit(|s: &mut State| &mut s.features.review.comment_edit)
        .on_submit(move |s: &mut State, _tx: &mut Tx| {
            add_comment(s, file_name.clone(), line_no, side_owned.clone());
        });
    let add_file = file.to_owned();
    let add_side = side.to_owned();
    let add = el()
        .key(format!("review-comment-add-{file}-{source}"))
        .role("button")
        .label("Add comment")
        .min_h(28.0)
        .px(8.0)
        .center()
        .radius(5.0)
        .fill(l.theme.accent)
        .focusable(true)
        .child(text("Comment").font(l.styles.ui_label).color(t.bg))
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            add_comment(s, add_file.clone(), line_no, add_side.clone());
        });
    row()
        .key(format!("review-split-comment-{file}-{source}"))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .px(8.0)
        .pb(4.0)
        .child(input.grow(1.0).min_w(0.0))
        .child(add)
}

fn split_diff_view(
    r: &ReviewState,
    file: &str,
    lines: &[DiffLine],
    l: Look,
    width: f32,
) -> El {
    let t = l.theme.t;
    let mut view = col()
        .key(format!("review-split-{file}"))
        .w_full()
        .min_w(0.0)
        .gap(1.0);
    let cell_width = (width - 28.0).max(80.0) / 2.0;
    let rows = split_diff_rows(lines);
    for (index, split) in rows.iter().enumerate() {
        if split
            .new
            .as_ref()
            .is_some_and(|line| line.kind == Some('@'))
        {
            let header = split
                .new
                .as_ref()
                .map(|line| line.text.clone())
                .unwrap_or_default();
            view = view.child(
                text(header)
                    .key(format!("review-split-hunk-{file}-{index}"))
                    .font(l.styles.conversation_mono)
                    .color(l.theme.accent)
                    .px(6.0)
                    .max_lines(1)
                    .truncate(),
            );
            continue;
        }
        let old_active = split.old.as_ref().is_some_and(|line| {
            r.active_line
                .as_ref()
                .is_some_and(|(f, i)| f == file && *i == line.source)
        });
        let new_active = split.new.as_ref().is_some_and(|line| {
            r.active_line
                .as_ref()
                .is_some_and(|(f, i)| f == file && *i == line.source)
        });
        let cell = |side: &str,
                    cell: &Option<SplitLine>,
                    active: bool|
         -> El {
            let mut row_el = row()
                .w(cell_width)
                .min_w(0.0)
                .px(6.0)
                .gap(6.0);
            if let Some(line) = cell {
                let bg = match line.kind {
                    Some('-') => Some(error_color(l.theme.dark).alpha(0.12)),
                    Some('+') => Some(ok_color(l.theme.dark).alpha(0.14)),
                    _ => None,
                };
                let prefix = match line.kind {
                    Some(ch) => format!("{ch} "),
                    None => String::new(),
                };
                let fill = if active {
                    l.theme.accent.alpha(0.16)
                } else {
                    bg.unwrap_or(Color::TRANSPARENT)
                };
                let line_file = file.to_owned();
                let source = line.source;
                row_el = row_el
                    .role("button")
                    .label(format!("Add line comment at line {}", line.no))
                    .focusable(true)
                    .fill(fill)
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.features.review.active_line = Some((line_file.clone(), source));
                        s.features.review.comment_edit = TextEdit::default();
                    })
                    .child(
                        text(line.no.to_string())
                            .font(l.styles.conversation_mono)
                            .color(t.text_secondary)
                            .w(30.0)
                            .max_lines(1),
                    )
                    .child(
                        text(format!("{prefix}{}", line.text))
                            .font(l.styles.conversation_mono)
                            .color(t.text)
                            .grow(1.0)
                            .min_w(0.0)
                            .selectable(true)
                            .selection_color(selection_highlight(l)),
                    );
            } else {
                row_el = row_el.fill(t.bg.alpha(0.4));
            }
            row_el.key(format!("review-split-line-{file}-{side}-{index}"))
        };
        view = view.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(1.0)
                .child(cell("old", &split.old, old_active))
                .child(cell("new", &split.new, new_active)),
        );
        if old_active
            && let Some(line) = &split.old
        {
            view = view.child(split_comment_editor(
                r,
                file,
                line.source,
                line.no as usize,
                "old",
                l,
            ));
        } else if new_active
            && let Some(line) = &split.new
        {
            view = view.child(split_comment_editor(
                r,
                file,
                line.source,
                line.no as usize,
                "new",
                l,
            ));
        }
    }
    view
}
fn ok_color(dark: bool) -> Color {
    if dark {
        rune::oklch(0.72, 0.16, 150.0)
    } else {
        rune::oklch(0.52, 0.15, 150.0)
    }
}

fn note(label: &str, l: Look) -> El {
    text(label.to_owned())
        .font(l.styles.ui_label)
        .color(l.theme.t.text_secondary)
        .wrap_anywhere()
}
