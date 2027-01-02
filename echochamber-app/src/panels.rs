//! Session tool panels: files, review, media, timeline and find.
//!
//! Every panel can live in a resizable sidebar (default), a workspace tab, an in-app
//! floating card, or the legacy centered overlay.

use rune::{
    Color, Drag, Icon, Phase, ScrollSpec, Tx, col, el, icon, row, text, text_input,
};

use crate::features::SidePanel;
use crate::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum PanelPlacement {
    #[default]
    Sidebar,
    Tab,
    Floating,
    Overlay,
}

impl PanelPlacement {
    pub(crate) const ALL: [Self; 4] = [
        Self::Sidebar,
        Self::Tab,
        Self::Floating,
        Self::Overlay,
    ];

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Sidebar => "sidebar",
            Self::Tab => "tab",
            Self::Floating => "floating",
            Self::Overlay => "overlay",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Sidebar => "Sidebar",
            Self::Tab => "Tab",
            Self::Floating => "Floating",
            Self::Overlay => "Overlay",
        }
    }

    pub(crate) fn from_value(value: Option<&serde_json::Value>) -> Self {
        match value.and_then(serde_json::Value::as_str) {
            Some("tab") => Self::Tab,
            Some("floating") => Self::Floating,
            Some("overlay") => Self::Overlay,
            Some("sidebar") => Self::Sidebar,
            _ => Self::Sidebar,
        }
    }
}

impl SidePanel {
    pub(crate) const ALL: [Self; 5] = [
        Self::Files,
        Self::Review,
        Self::Media,
        Self::Timeline,
        Self::Find,
    ];

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Files => "files",
            Self::Review => "review",
            Self::Media => "media",
            Self::Timeline => "timeline",
            Self::Find => "find",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Files => "Files",
            Self::Review => "Review",
            Self::Media => "Media",
            Self::Timeline => "Timeline",
            Self::Find => "Find in session",
        }
    }

    pub(crate) fn from_id(id: &str) -> Self {
        match id {
            "files" => Self::Files,
            "review" => Self::Review,
            "media" => Self::Media,
            "timeline" => Self::Timeline,
            "find" => Self::Find,
            _ => Self::None,
        }
    }

    fn icon(self) -> &'static Icon {
        match self {
            Self::Files => &ICON_FOLDER,
            Self::Review => &ICON_WRITE,
            Self::Media => &ICON_PICTURE,
            Self::Timeline => &ICON_CLOCK,
            Self::Find => &ICON_SEARCH,
            Self::None => &ICON_FOLDER,
        }
    }

    fn close_key(self) -> &'static str {
        match self {
            Self::Files => "files-close",
            Self::Review => "review-close",
            Self::Media => "media-grid-close",
            Self::Timeline => "session-timeline-close",
            Self::Find => "session-find-close",
            Self::None => "panel-close",
        }
    }
}

static ICON_PANEL_SIDEBAR: Icon = Icon {
    name: "echochamber-panel-sidebar",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="2"/><path d="M15 4v16"/></g>"#,
};

static ICON_PANEL_TAB: Icon = Icon {
    name: "echochamber-panel-tab",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 8V6a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2v2"/><rect x="3" y="8" width="18" height="12" rx="2"/></g>"#,
};

static ICON_PANEL_FLOATING: Icon = Icon {
    name: "echochamber-panel-floating",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="13" height="13" rx="2"/><path d="M8 21h11a2 2 0 0 0 2-2V8"/></g>"#,
};

static ICON_PANEL_OVERLAY: Icon = Icon {
    name: "echochamber-panel-overlay",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="7" y="7" width="14" height="14" rx="2"/><path d="M3 17V5a2 2 0 0 1 2-2h12"/></g>"#,
};

fn placement_icon(placement: PanelPlacement) -> &'static Icon {
    match placement {
        PanelPlacement::Sidebar => &ICON_PANEL_SIDEBAR,
        PanelPlacement::Tab => &ICON_PANEL_TAB,
        PanelPlacement::Floating => &ICON_PANEL_FLOATING,
        PanelPlacement::Overlay => &ICON_PANEL_OVERLAY,
    }
}

pub(crate) fn is_open(s: &State, kind: SidePanel) -> bool {
    match kind {
        SidePanel::Files => s.features.files.open,
        SidePanel::Review => s.features.review.open,
        SidePanel::Media => s.media_grid_open,
        SidePanel::Timeline => s.timeline_open,
        SidePanel::Find => s.find_open,
        SidePanel::None => false,
    }
}

pub(crate) fn set_open(s: &mut State, kind: SidePanel, open: bool) {
    match kind {
        SidePanel::Files => s.features.files.open = open,
        SidePanel::Review => s.features.review.open = open,
        SidePanel::Media => s.media_grid_open = open,
        SidePanel::Timeline => s.timeline_open = open,
        SidePanel::Find => s.find_open = open,
        SidePanel::None => {}
    }
}

pub(crate) fn placement(s: &State, kind: SidePanel) -> PanelPlacement {
    if kind == SidePanel::None {
        return PanelPlacement::Sidebar;
    }
    if s.features.side_panel == kind {
        PanelPlacement::Sidebar
    } else if s.features.floating_panel == Some(kind) {
        PanelPlacement::Floating
    } else if s.features.overlay_panel == Some(kind) {
        PanelPlacement::Overlay
    } else if tabs::panel_tab_exists(s, kind) {
        PanelPlacement::Tab
    } else {
        s.features
            .panel_modes
            .get(&kind)
            .copied()
            .unwrap_or(s.settings.panel_placement)
    }
}

fn clear_placement_markers(s: &mut State, kind: SidePanel, close_tab: bool) {
    if s.features.side_panel == kind {
        s.features.side_panel = SidePanel::None;
    }
    if s.features.floating_panel == Some(kind) {
        s.features.floating_panel = None;
    }
    if s.features.overlay_panel == Some(kind) {
        s.features.overlay_panel = None;
    }
    if close_tab {
        tabs::close_panel_tabs(s, kind);
    }
}

fn apply_placement(s: &mut State, kind: SidePanel, mode: PanelPlacement) {
    match mode {
        PanelPlacement::Sidebar => {
            let previous = s.features.side_panel;
            if previous != kind && previous != SidePanel::None {
                set_open(s, previous, false);
                s.features.panel_modes.remove(&previous);
            }
            s.features.side_panel = kind;
        }
        PanelPlacement::Tab => {
            tabs::open_panel_tab(s, kind);
        }
        PanelPlacement::Floating => {
            if let Some(previous) = s.features.floating_panel
                && previous != kind
            {
                set_open(s, previous, false);
                s.features.panel_modes.remove(&previous);
            }
            s.features.floating_panel = Some(kind);
        }
        PanelPlacement::Overlay => {
            if let Some(previous) = s.features.overlay_panel
                && previous != kind
            {
                set_open(s, previous, false);
                s.features.panel_modes.remove(&previous);
            }
            s.features.overlay_panel = Some(kind);
        }
    }
    s.features.panel_modes.insert(kind, mode);
}

/// Opens (or moves) a panel to a specific placement.
pub(crate) fn open_panel(s: &mut State, kind: SidePanel, mode: PanelPlacement) {
    if kind == SidePanel::None {
        return;
    }
    let previous = placement(s, kind);
    if previous != mode {
        clear_placement_markers(s, kind, previous == PanelPlacement::Tab);
    }
    set_open(s, kind, true);
    apply_placement(s, kind, mode);
}

/// Opens a panel using the user's configured default placement.
/// An already-open panel keeps its current placement (and a tab panel is brought forward).
pub(crate) fn open_panel_default(s: &mut State, kind: SidePanel) {
    if is_open(s, kind) {
        match placement(s, kind) {
            PanelPlacement::Tab => {
                tabs::open_panel_tab(s, kind);
                s.features.panel_modes.insert(kind, PanelPlacement::Tab);
            }
            PanelPlacement::Sidebar => {
                s.features.side_panel = kind;
            }
            PanelPlacement::Floating => {
                s.features.floating_panel = Some(kind);
            }
            PanelPlacement::Overlay => {
                s.features.overlay_panel = Some(kind);
            }
        }
        return;
    }
    let mode = s.settings.panel_placement;
    open_panel(s, kind, mode);
}

pub(crate) fn set_panel_placement(s: &mut State, kind: SidePanel, mode: PanelPlacement) {
    open_panel(s, kind, mode);
}

pub(crate) fn close_panel(s: &mut State, kind: SidePanel) {
    if kind == SidePanel::None {
        return;
    }
    set_open(s, kind, false);
    clear_placement_markers(s, kind, true);
    s.features.panel_modes.remove(&kind);
}

/// Called when a panel tab's own close button removes it from the tab strip.
pub(crate) fn on_panel_tab_closed(s: &mut State, kind: SidePanel) {
    set_open(s, kind, false);
    if s.features.side_panel == kind {
        s.features.side_panel = SidePanel::None;
    }
    if s.features.floating_panel == Some(kind) {
        s.features.floating_panel = None;
    }
    if s.features.overlay_panel == Some(kind) {
        s.features.overlay_panel = None;
    }
    s.features.panel_modes.remove(&kind);
}

pub(crate) fn sidebar_max_width(window_width: f32) -> f32 {
    (window_width - 220.0 - 320.0).max(260.0).min(900.0)
}

pub(crate) fn sidebar_width(s: &State, window_width: f32) -> f32 {
    s.settings
        .panel_width
        .clamp(240.0, sidebar_max_width(window_width))
}

pub(crate) fn resize_handle(l: Look, max_width: f32) -> El {
    let t = l.theme.t;
    let max_width = max_width.max(240.0);
    el().key("panel-resize-handle")
        .role("separator")
        .label("Resize side panel")
        .w(6.0)
        .h_full()
        .fill(t.separator)
        .hover(l.theme.accent.alpha(0.5))
        .on_drag(move |s: &mut State, drag: &mut Drag, _tx: &mut Tx| match drag.phase {
            Phase::Down => {
                drag.data = s.settings.panel_width.clamp(240.0, max_width);
            }
            Phase::Move => {
                let next = (drag.data - drag.dx).clamp(240.0, max_width);
                s.settings.panel_width = next;
            }
            Phase::Up => {
                if let Err(error) = save_settings(&s.settings) {
                    s.notice = Some(error);
                }
            }
        })
}

fn mode_buttons(s: &State, l: Look, kind: SidePanel) -> El {
    let t = l.theme.t;
    let active = placement(s, kind);
    let mut buttons = row()
        .key(format!("panel-mode-buttons-{}", kind.id()))
        .gap(2.0)
        .center_y();
    for mode in PanelPlacement::ALL {
        let on = active == mode && is_open(s, kind);
        buttons = buttons.child(
            el().key(format!("panel-mode-{}-{}", mode.id(), kind.id()))
                .role("button")
                .label(format!("Open {} in {}", kind.label(), mode.label()))
                .size(24.0, 24.0)
                .center()
                .radius(4.0)
                .fill(if on {
                    l.theme.accent.alpha(0.20)
                } else {
                    Color::TRANSPARENT
                })
                .hover(t.hover)
                .press(t.press)
                .focusable(true)
                .child(
                    icon(placement_icon(mode), 12.0).color(if on {
                        l.theme.accent
                    } else {
                        t.text_secondary
                    }),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    set_panel_placement(s, kind, mode);
                }),
        );
    }
    buttons
}

fn panel_header(
    s: &State,
    l: Look,
    kind: SidePanel,
    header_key: &str,
    badge: Option<String>,
    extra: Option<El>,
) -> El {
    let t = l.theme.t;
    let mut header = row()
        .key(header_key.to_owned())
        .w_full()
        .min_h(48.0)
        .px(12.0)
        .gap(6.0)
        .center_y()
        .child(icon(kind.icon(), 15.0).color(t.text_secondary))
        .child(
            text(kind.label())
                .font(l.styles.ui_body)
                .color(t.text)
                .grow(1.0)
                .min_w(0.0)
                .max_lines(1)
                .truncate(),
        );
    if let Some(badge) = badge {
        header = header.child(
            text(badge)
                .font(l.styles.ui_label)
                .color(t.text_secondary),
        );
    }
    if let Some(extra) = extra {
        header = header.child(extra);
    }
    let close_key = kind.close_key();
    header
        .child(mode_buttons(s, l, kind))
        .child(
            el().key(close_key)
                .role("button")
                .label(format!("Close {}", kind.label()))
                .size(28.0, 28.0)
                .center()
                .radius(5.0)
                .hover(t.hover)
                .focusable(true)
                .child(icon(&ICON_CLOSE, 13.0).color(t.text_secondary))
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    close_panel(s, kind);
                }),
        )
}

pub(crate) fn mode_buttons_for(s: &State, l: Look, kind: SidePanel) -> El {
    mode_buttons(s, l, kind)
}

fn media_body(s: &State, l: Look, width: f32) -> El {
    let t = l.theme.t;
    let mut keys: Vec<String> = session_media_keys(&s.messages)
        .into_iter()
        .filter(|key| s.read_images.contains_key(key))
        .collect();
    for key in session_markdown_image_keys(s) {
        if s.read_images.contains_key(&key) && !keys.contains(&key) {
            keys.push(key);
        }
    }
    let mut scroll = col()
        .key("media-grid-scroll")
        .w_full()
        .min_w(0.0)
        .shrink()
        .grow(1.0)
        .min_h(0.0)
        .padding(12.0)
        .scroll(ScrollSpec::default());
    if keys.is_empty() {
        scroll = scroll.child(crate::note("No media in this session", l));
    } else {
        let overlay_keys = Rc::new(keys.clone());
        let mut grid = row()
            .key("media-grid-items")
            .w_full()
            .min_w(0.0)
            .gap(10.0)
            .flex_wrap();
        for (index, key) in keys.into_iter().enumerate() {
            let Some(asset) = s.read_images.get(&key) else {
                continue;
            };
            let open_keys = Rc::clone(&overlay_keys);
            let label = format!("View image {}", asset.name);
            grid = grid.child(
                el().key(format!("media-grid-item-{index}"))
                    .size(MEDIA_TILE_W.min((width - 40.0).max(80.0)), MEDIA_TILE_H)
                    .radius(8.0)
                    .fill(t.bg)
                    .pixels_fit(asset.thumb.pixels(), SurfaceFit::Fit)
                    .label(label)
                    .on_press(move |s: &mut State| {
                        close_media_grid(s);
                        open_image_overlay(s, open_keys.as_ref().clone(), index);
                    }),
            );
        }
        scroll = scroll.child(grid);
    }
    scroll
}

fn timeline_body(s: &State, l: Look) -> El {
    let entries = user_message_entries(&s.messages);
    if entries.is_empty() {
        return col()
            .key("session-timeline-scroll")
            .w_full()
            .min_w(0.0)
            .grow(1.0)
            .min_h(0.0)
            .padding(12.0)
            .child(crate::note("No user messages yet", l));
    }
    let mut list = col()
        .key("session-timeline-list")
        .w_full()
        .min_w(0.0)
        .gap(2.0);
    for (index, (message_id, snippet)) in entries.into_iter().enumerate() {
        let target = format!("user-{message_id}");
        list = list.child(
            dialog_list_row(
                format!("session-timeline-item-{index}"),
                format!("{}", index + 1),
                snippet,
                l,
            )
            .on_press(move |s: &mut State, tx: &mut Tx| jump_to_target(s, tx, target.clone())),
        );
    }
    col()
        .key("session-timeline-scroll")
        .w_full()
        .min_w(0.0)
        .shrink()
        .grow(1.0)
        .min_h(0.0)
        .padding(12.0)
        .scroll(ScrollSpec::default())
        .child(list)
}

fn find_body(s: &State, l: Look) -> El {
    let t = l.theme.t;
    let input = text_input(&s.find_edit, l.styles.ui_body)
        .key("session-find-input")
        .label("Search messages")
        .placeholder("Search messages…", t.text_secondary)
        .color(t.text)
        .single_line()
        .w_full()
        .min_w(0.0)
        .h(34.0)
        .padding(8.0)
        .radius(6.0)
        .fill(t.bg)
        .border(1.0, t.card_border)
        .on_edit(|s: &mut State| &mut s.find_edit)
        .on_submit(|s: &mut State, tx: &mut Tx| jump_first_find_result(s, tx));
    let results = find_results(&s.messages, &s.find_edit.text);
    let mut body = col()
        .key("session-find-body")
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0)
        .padding(12.0)
        .gap(8.0)
        .child(input);
    if s.find_edit.text.trim().is_empty() {
        body = body.child(crate::note("Type to search messages", l));
    } else if results.is_empty() {
        body = body.child(crate::note("No matches", l));
    } else {
        let mut list = col()
            .key("session-find-results")
            .w_full()
            .min_w(0.0)
            .gap(2.0);
        for (index, result) in results.iter().enumerate() {
            let target = result.target.clone();
            list = list.child(
                dialog_list_row(
                    format!("session-find-result-{index}"),
                    result.title.clone(),
                    result.snippet.clone(),
                    l,
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    jump_to_find_result(s, tx, target.clone())
                }),
            );
        }
        body = body.child(
            col()
                .key("session-find-scroll")
                .w_full()
                .min_w(0.0)
                .shrink()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(list),
        );
    }
    body
}

fn panel_widget(s: &State, l: Look, kind: SidePanel, width: f32) -> El {
    match kind {
        SidePanel::Files => files::files_panel(s, l, width),
        SidePanel::Review => review::review_panel(s, l, width),
        SidePanel::Media => {
            let count = {
                let mut keys: Vec<String> = session_media_keys(&s.messages)
                    .into_iter()
                    .filter(|key| s.read_images.contains_key(key))
                    .collect();
                for key in session_markdown_image_keys(s) {
                    if s.read_images.contains_key(&key) && !keys.contains(&key) {
                        keys.push(key);
                    }
                }
                keys.len()
            };
            let t = l.theme.t;
            col()
                .key("panel-media")
                .w(width)
                .h_full()
                .min_w(0.0)
                .fill(t.card)
                .border(1.0, t.separator)
                .child(panel_header(
                    s,
                    l,
                    kind,
                    "media-grid-header",
                    Some(count.to_string()),
                    None,
                ))
                .child(media_body(s, l, width))
        }
        SidePanel::Timeline => {
            let t = l.theme.t;
            col()
                .key("panel-timeline")
                .w(width)
                .h_full()
                .min_w(0.0)
                .fill(t.card)
                .border(1.0, t.separator)
                .child(panel_header(
                    s,
                    l,
                    kind,
                    "session-timeline-header",
                    None,
                    None,
                ))
                .child(timeline_body(s, l))
        }
        SidePanel::Find => {
            let t = l.theme.t;
            col()
                .key("panel-find")
                .w(width)
                .h_full()
                .min_w(0.0)
                .fill(t.card)
                .border(1.0, t.separator)
                .child(panel_header(
                    s,
                    l,
                    kind,
                    "session-find-header",
                    None,
                    None,
                ))
                .child(find_body(s, l))
        }
        SidePanel::None => el(),
    }
}

pub(crate) fn sidebar_panel(s: &State, l: Look, kind: SidePanel, width: f32) -> El {
    col()
        .key(format!("panel-sidebar-{}", kind.id()))
        .child(panel_widget(s, l, kind, width))
}

pub(crate) fn tab_view(s: &State, l: Look, kind: SidePanel, width: f32) -> El {
    let t = l.theme.t;
    let mut root = col()
        .key(format!("panel-tab-view-{}", kind.id()))
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(t.bg);
    if let Some(bar) = tabs::tabs_bar(s, l, width) {
        root = root.child(bar);
    }
    root.child(
        col()
            .key(format!("panel-tab-{}", kind.id()))
            .w_full()
            .min_w(0.0)
            .grow(1.0)
            .min_h(0.0)
            .child(panel_widget(s, l, kind, width)),
    )
}

pub(crate) fn floating_view(
    s: &State,
    l: Look,
    window_width: f32,
    window_height: f32,
    kind: SidePanel,
) -> Option<El> {
    if !is_open(s, kind) || placement(s, kind) != PanelPlacement::Floating {
        return None;
    }
    let t = l.theme.t;
    let width = (window_width - 140.0).max(320.0).min(760.0);
    let height = (window_height - 100.0).max(260.0).min(720.0);
    let x = ((window_width - width) * 0.5).max(16.0);
    let y = ((window_height - height) * 0.5).max(16.0);
    Some(
        col()
            .key(format!("panel-floating-{}", kind.id()))
            .role("dialog")
            .label(kind.label())
            .absolute(x, y)
            .w(width)
            .h(height)
            .min_w(0.0)
            .min_h(0.0)
            .radius(12.0)
            .fill(t.card)
            .border(1.0, t.card_border)
            .shadow(8.0, 24.0, t.shadow)
            .shadow(0.0, 1.0, t.edge)
            .child(panel_widget(s, l, kind, width)),
    )
}

fn overlay_view_inner(
    s: &State,
    l: Look,
    ww: f32,
    wh: f32,
    kind: SidePanel,
) -> El {
    let root_key = match kind {
        SidePanel::Media => "media-grid-overlay",
        SidePanel::Timeline => "session-timeline-overlay",
        SidePanel::Find => "session-find-overlay",
        SidePanel::Files => "files-panel-overlay",
        SidePanel::Review => "review-panel-overlay",
        SidePanel::None => "panel-overlay",
    };
    let dialog_key = match kind {
        SidePanel::Media => "media-grid",
        SidePanel::Timeline => "session-timeline-dialog",
        SidePanel::Find => "session-find-dialog",
        SidePanel::Files => "files-panel-dialog",
        SidePanel::Review => "review-panel-dialog",
        SidePanel::None => "panel-dialog",
    };
    let width = match kind {
        SidePanel::Media => (ww - 64.0).max(240.0).min(920.0),
        SidePanel::Timeline | SidePanel::Find => (ww - 160.0).max(320.0).min(560.0),
        _ => (ww - 120.0).max(320.0).min(760.0),
    };
    let height = match kind {
        SidePanel::Media => (wh - 64.0).max(200.0).min(680.0),
        SidePanel::Timeline | SidePanel::Find => (wh - 100.0).max(240.0).min(600.0),
        _ => (wh - 100.0).max(240.0).min(700.0),
    };
    let t = l.theme.t;
    let panel_x = ((ww - width) * 0.5).max(0.0);
    let panel_y = ((wh - height) * 0.5).max(0.0);
    let mut root = el()
        .key(root_key)
        .role("dialog")
        .label(kind.label())
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .focusable(true)
        .no_focus_ring()
        .instant_changes()
        .transition(Transition::none())
        .modal_tx(true, move |s: &mut State, _| close_panel(s, kind));
    root = root.child(
        el().key(format!("{root_key}-backdrop"))
            .absolute(0.0, 0.0)
            .w(ww)
            .h(wh)
            .fill(Color::BLACK.alpha(if kind == SidePanel::Media { 0.72 } else { 0.60 }))
            .on_background_press(move |s: &mut State| close_panel(s, kind))
            .transition(Transition::none()),
    );
    let panel = col()
        .key(dialog_key)
        .absolute(panel_x, panel_y)
        .w(width)
        .h(height)
        .min_w(0.0)
        .min_h(0.0)
        .radius(12.0)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(8.0, 24.0, t.shadow)
        .shadow(0.0, 1.0, t.edge)
        .on_background_press(|_: &mut State, _: &mut Tx| {})
        .child(panel_widget(s, l, kind, width));
    root = root.child(panel);
    root
}

pub(crate) fn overlay_view(
    s: &State,
    l: Look,
    ww: f32,
    wh: f32,
    kind: SidePanel,
) -> Option<El> {
    if !is_open(s, kind) || placement(s, kind) != PanelPlacement::Overlay {
        return None;
    }
    Some(overlay_view_inner(s, l, ww, wh, kind))
}

/// The panel a narrow mobile layout should present as a modal card, because it has no room
/// for a docked sidebar. Tab panels stay inside the tab strip.
pub(crate) fn mobile_overlay_panel(s: &State) -> Option<SidePanel> {
    if let Some(kind) = s.features.floating_panel
        && is_open(s, kind)
    {
        return Some(kind);
    }
    if let Some(kind) = s.features.overlay_panel
        && is_open(s, kind)
    {
        return Some(kind);
    }
    let kind = s.features.side_panel;
    if kind != SidePanel::None && is_open(s, kind) && tabs::active_panel_tab(s) != Some(kind) {
        return Some(kind);
    }
    None
}

pub(crate) fn mobile_overlay_view(
    s: &State,
    l: Look,
    ww: f32,
    wh: f32,
) -> Option<El> {
    let kind = mobile_overlay_panel(s)?;
    Some(overlay_view_inner(s, l, ww, wh, kind))
}

/// The panel the user is currently working with: an active panel tab first, then modal/floating
/// panels, the docked sidebar panel, and finally any open panel.
pub(crate) fn active_panel(s: &State) -> Option<SidePanel> {
    if let Some(kind) = tabs::active_panel_tab(s) {
        return Some(kind);
    }
    if let Some(kind) = s.features.overlay_panel
        && is_open(s, kind)
    {
        return Some(kind);
    }
    if let Some(kind) = s.features.floating_panel
        && is_open(s, kind)
    {
        return Some(kind);
    }
    let side = s.features.side_panel;
    if side != SidePanel::None && is_open(s, side) {
        return Some(side);
    }
    SidePanel::ALL.into_iter().find(|kind| is_open(s, *kind))
}

pub(crate) fn close_active(s: &mut State) -> bool {
    let Some(kind) = active_panel(s) else {
        return false;
    };
    close_panel(s, kind);
    true
}

pub(crate) fn cycle_active_panel_placement(s: &mut State) -> bool {
    let Some(kind) = active_panel(s) else {
        return false;
    };
    let current = placement(s, kind);
    let index = PanelPlacement::ALL
        .iter()
        .position(|mode| *mode == current)
        .unwrap_or(0);
    let next = PanelPlacement::ALL[(index + 1) % PanelPlacement::ALL.len()];
    open_panel(s, kind, next);
    true
}
