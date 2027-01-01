#[cfg(test)]
use std::fs;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Mutex;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use rune::{
    AppSpec, Cx, Drag, El, Key, KeyEvent, Phase, PopupMenuRequest, SwipeEdge, TextEdit, Transition,
    Tx, Waker, col, el, icon, row, text, text_input,
};

use crate::*;

const MOBILE_DEFAULT_HOST: &str = "10.0.2.2";
const MOBILE_DEFAULT_PORT: &str = "4096";
const RESOLVE_CONNECT_TIMEOUT: Duration = Duration::from_millis(900);

static MOBILE_RESOLVE_WAKER: Mutex<Option<Waker>> = Mutex::new(None);
static MOBILE_RESOLVE_OUTCOME: Mutex<Option<Result<ServerOrigin, String>>> = Mutex::new(None);

fn set_mobile_resolve_waker(waker: Waker) {
    if let Ok(mut slot) = MOBILE_RESOLVE_WAKER.lock() {
        *slot = Some(waker);
    }
}

fn deliver_mobile_resolve_outcome(outcome: Result<ServerOrigin, String>) {
    if let Ok(mut slot) = MOBILE_RESOLVE_OUTCOME.lock() {
        *slot = Some(outcome);
    }
    let waker = MOBILE_RESOLVE_WAKER
        .lock()
        .ok()
        .and_then(|slot| slot.clone());
    if let Some(waker) = waker {
        waker();
    }
}

fn take_mobile_resolve_outcome() -> Option<Result<ServerOrigin, String>> {
    MOBILE_RESOLVE_OUTCOME
        .lock()
        .ok()
        .and_then(|mut slot| slot.take())
}

fn probe_origin(origin: &ServerOrigin) -> bool {
    let host = if origin.host.contains(':') && !origin.host.starts_with('[') {
        format!("[{}]", origin.host)
    } else {
        origin.host.clone()
    };
    let address = format!("{host}:{}", origin.port);
    let Ok(addresses) = address.to_socket_addrs() else {
        return false;
    };
    for address in addresses {
        if TcpStream::connect_timeout(&address, RESOLVE_CONNECT_TIMEOUT).is_ok() {
            return true;
        }
    }
    false
}

fn start_mobile_resolve(origins: Vec<ServerOrigin>) {
    thread::spawn(move || {
        let (tx, rx) = mpsc::channel();
        let total = origins.len();
        for origin in origins {
            let tx = tx.clone();
            thread::spawn(move || {
                let reachable = probe_origin(&origin);
                let _ = tx.send(reachable.then_some(origin));
            });
        }
        drop(tx);
        for _ in 0..total {
            match rx.recv() {
                Ok(Some(origin)) => {
                    deliver_mobile_resolve_outcome(Ok(origin));
                    return;
                }
                Ok(None) => {}
                Err(_) => break,
            }
        }
        deliver_mobile_resolve_outcome(Err(
            "Could not reach any advertised server address; check this device's network or tailnet connection"
                .to_owned(),
        ));
    });
}

fn build_client(host: &str, port: u16, password: &str) -> OpencodeClient {
    if password.is_empty() {
        OpencodeClient::new(host, port)
    } else {
        OpencodeClient::new_with_password(host, port, password)
    }
}

fn new_mobile() -> State {
    let mut store = servers::load_store();
    if store.profiles.is_empty() {
        if let Some(profile) = servers::load_legacy_mobile() {
            store.active = Some(profile.id.clone());
            store.profiles.push(profile);
            let _ = servers::save_store(&store.profiles, store.active.as_deref());
        }
    }
    if store.profiles.is_empty() {
        let client = build_client(MOBILE_DEFAULT_HOST, 4096, "");
    let mut state = State::new(EchochamberClient::new(client));
        state.mobile_host = TextEdit::new(MOBILE_DEFAULT_HOST);
        state.mobile_port = TextEdit::new(MOBILE_DEFAULT_PORT);
        state.mobile_password = TextEdit::default();
        state.mobile_settings_open = true;
        state.mobile_server_form = true;
        state.server_draft = true;
        state.mobile_prev_show_settings = state.show_settings;
        state.mobile_prev_open_session = state.open_session.clone();
        return state;
    }
    let active = store
        .active
        .as_deref()
        .and_then(|id| store.profiles.iter().position(|profile| profile.id == id))
        .unwrap_or(0);
    let mut state = State::from_profiles(store.profiles, active, None);
    let profile = state.active_profile().clone();
    let origin = profile.primary_origin();
    state.mobile_host = TextEdit::new(origin.host.clone());
    state.mobile_port = TextEdit::new(origin.port.to_string());
    state.mobile_password = TextEdit::new(profile.password);
    state.mobile_settings_open = false;
    state.mobile_server_form = false;
    state
}

fn connect_mobile(s: &mut State) {
    if s.mobile_resolve_in_flight {
        return;
    }
    s.connect_server_form();
}

fn setup_mobile(s: &mut State, waker: Waker) {
    s.mobile_waker = Some(waker.clone());
    s.runtime_waker = Some(waker.clone());
    set_pair_scan_waker(waker.clone());
    set_mobile_resolve_waker(waker.clone());
    share::set_share_waker(waker.clone());
    if !s.mobile_settings_open && !s.mobile_started {
        setup(s, waker);
        s.mobile_started = true;
    }
}

fn apply_pair_scan_outcome(s: &mut State, outcome: PairScanOutcome) -> bool {
    match outcome {
        PairScanOutcome::Payload(payload) => match ServerCredentials::parse_pairing_uri(&payload) {
            Ok(credentials) => {
                let ServerCredentials { origins, password } = credentials;
                let first = &origins[0];
                s.mobile_host = TextEdit::new(first.host.clone());
                s.mobile_port = TextEdit::new(first.port.to_string());
                s.mobile_password = TextEdit::new(password);
                s.mobile_connect_error = None;
                let _ = take_mobile_resolve_outcome();
                let resolve = origins.len() > 1;
                s.mobile_resolve_in_flight = resolve;
                if resolve {
                    start_mobile_resolve(origins);
                }
            }
            Err(error) => {
                s.mobile_resolve_in_flight = false;
                s.mobile_connect_error = Some(error);
            }
        },
        PairScanOutcome::Error(error) => {
            s.mobile_connect_error = Some(error);
        }
        PairScanOutcome::Cancelled => {}
    }
    true
}

fn mobile_poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let mut changed = poll(s, now, tx);
    if s.mobile_scan_in_flight
        && let Some(outcome) = take_pair_scan_outcome()
    {
        s.mobile_scan_in_flight = false;
        if apply_pair_scan_outcome(s, outcome) {
            changed = true;
        }
    }
    if s.mobile_resolve_in_flight
        && let Some(outcome) = take_mobile_resolve_outcome()
    {
        s.mobile_resolve_in_flight = false;
        match outcome {
            Ok(origin) => {
                s.mobile_host = TextEdit::new(origin.host);
                s.mobile_port = TextEdit::new(origin.port.to_string());
                s.mobile_connect_error = None;
            }
            Err(error) => {
                s.mobile_connect_error = Some(error);
            }
        }
        changed = true;
    }
    let open_changed = s.open_session != s.mobile_prev_open_session;
    let settings_changed = s.show_settings != s.mobile_prev_show_settings;
    if s.mobile_drawer_open && (open_changed || settings_changed || s.mobile_server_settings) {
        s.mobile_drawer_open = false;
        changed = true;
    }
    s.mobile_prev_open_session = s.open_session.clone();
    s.mobile_prev_show_settings = s.show_settings;
    changed
}

fn mobile_key_capture(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    if event.key == Key::Escape && event.mods.is_empty() {
        if s.mobile_drawer_open {
            s.mobile_drawer_open = false;
            return true;
        }
        if s.mobile_server_settings {
            s.mobile_connect_error = None;
            if s.mobile_server_form && !s.mobile_settings_open {
                s.mobile_server_form = false;
            } else {
                s.mobile_server_settings = false;
            }
            return true;
        }
        if s.show_settings {
            commit_all_shortcut_edits(s);
            s.show_settings = false;
            return true;
        }
        if let Some(kind) = panels::mobile_overlay_panel(s) {
            panels::close_panel(s, kind);
            return true;
        }
        if let Some(kind) = tabs::active_panel_tab(s) {
            panels::close_panel(s, kind);
            return true;
        }
    }
    on_key_capture(s, event, tx)
}

fn mobile_popup_menu(s: &mut State, request: PopupMenuRequest, tx: &mut Tx) {
    on_popup_menu(s, request, tx);
}

fn mobile_header_button(
    key: &str,
    label: &str,
    glyph: &'static Icon,
    l: Look,
    on_press: impl Fn(&mut State) + 'static,
) -> El {
    let t = l.theme.t;
    el().key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .size(40.0, 40.0)
        .center()
        .radius(8.0)
        .fill(t.card)
        .press(t.press)
        .focusable(true)
        .child(icon(glyph, 18.0).color(t.text))
        .on_press(move |s: &mut State, _tx: &mut Tx| on_press(s))
}

fn mobile_top_bar(title: &str, l: Look, back: impl Fn(&mut State) + 'static) -> El {
    let t = l.theme.t;
    row()
        .key("mobile-topbar")
        .w_full()
        .min_h(52.0)
        .px(12.0)
        .py(8.0)
        .gap(10.0)
        .center_y()
        .fill(t.card)
        .child(mobile_header_button(
            "mobile-back-button",
            "Back",
            &ICON_CHEVRON_LEFT,
            l,
            back,
        ))
        .child(
            text(title.to_owned())
                .font(l.styles.ui_title)
                .color(t.text)
                .grow(1.0)
                .min_w(0.0)
                .max_lines(1),
        )
}

fn mobile_connect_view(s: &State, l: Look, can_cancel: bool) -> El {
    let t = l.theme.t;
    let mut root = col()
        .key("mobile-connect")
        .w_full()
        .h_full()
        .padding(24.0)
        .gap(14.0)
        .fill(t.bg);
    if can_cancel {
        root = root.child(mobile_top_bar("Server connection", l, |inner| {
            inner.mobile_connect_error = None;
            if inner.mobile_server_form && !inner.mobile_settings_open {
                inner.mobile_server_form = false;
            } else {
            inner.mobile_server_settings = false;
            }
        }));
    }
    let field = |key: &str, label: &str, placeholder: &str, edit: &TextEdit| {
        text_input(edit, l.styles.ui_body)
            .key(key.to_owned())
            .label(label.to_owned())
            .placeholder(placeholder.to_owned(), t.text_secondary)
            .color(t.text)
            .single_line()
            .w_full()
            .min_w(0.0)
            .min_h(44.0)
            .padding(10.0)
            .radius(8.0)
            .fill(t.card)
            .border(1.0, t.card_border)
    };
    let host = field(
        "mobile-server-host",
        "Server host",
        "Host or IP",
        &s.mobile_host,
    )
    .on_edit(|s: &mut State| &mut s.mobile_host);
    let port = field("mobile-server-port", "Port", "4096", &s.mobile_port)
        .on_edit(|s: &mut State| &mut s.mobile_port);
    let password = field(
        "mobile-server-password",
        "Password",
        "Server password",
        &s.mobile_password,
    )
    .secure()
    .on_edit(|s: &mut State| &mut s.mobile_password)
    .on_submit(|s: &mut State, _tx: &mut Tx| connect_mobile(s));
    root = root
        .child(text("EchoChamber").font(l.styles.ui_title).color(t.text))
        .child(
            text("Connect to an OpenCode server")
                .font(l.styles.ui_body)
                .color(t.text_secondary),
        )
        .child(
            el().key("mobile-scan-button")
                .role("button")
                .label("Scan credentials")
                .w_full()
                .min_w(0.0)
                .min_h(44.0)
                .center()
                .radius(8.0)
                .fill(t.card)
                .border(1.0, t.card_border)
                .hover(t.hover)
                .press(t.press)
                .focusable(true)
                .disabled(s.mobile_resolve_in_flight)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(icon(&ICON_QR, 16.0).color(t.text))
                        .child(
                            text("Scan credentials")
                                .font(l.styles.ui_label)
                                .color(t.text),
                        ),
                )
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    if s.mobile_scan_in_flight || s.mobile_resolve_in_flight {
                        return;
                    }
                    let _ = take_pair_scan_outcome();
                    match request_pair_scan() {
                        Ok(()) => {
                            s.mobile_scan_in_flight = true;
                            s.mobile_connect_error = None;
                        }
                        Err(error) => {
                            s.mobile_connect_error = Some(error);
                        }
                    }
                }),
        )
        .child(host)
        .child(port)
        .child(password);
    if s.mobile_resolve_in_flight {
        root = root.child(
            text("Finding a reachable server address…")
                .key("mobile-resolve-status")
                .font(l.styles.ui_label)
                .color(t.text_secondary)
                .wrap_anywhere()
                .w_full()
                .min_w(0.0),
        );
    }
    if let Some(error) = &s.mobile_connect_error {
        root = root.child(
            text(error.clone())
                .font(l.styles.ui_label)
                .color(error_color(l.theme.dark))
                .wrap_anywhere()
                .w_full()
                .min_w(0.0),
        );
    }
    let mut buttons = row().w_full().min_w(0.0).gap(8.0).justify_end();
    if can_cancel {
        buttons = buttons.child(
            el().key("mobile-connect-cancel")
                .role("button")
                .label("Cancel")
                .min_h(42.0)
                .px(16.0)
                .center()
                .radius(8.0)
                .fill(t.card)
                .border(1.0, t.card_border)
                .child(text("Cancel").font(l.styles.ui_label).color(t.text))
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.mobile_connect_error = None;
                    if s.mobile_server_form && !s.mobile_settings_open {
                        s.mobile_server_form = false;
                    } else {
                    s.mobile_server_settings = false;
                    }
                }),
        );
    }
    buttons = buttons.child(
        el().key("mobile-connect-button")
            .role("button")
            .label("Connect")
            .min_h(42.0)
            .px(20.0)
            .center()
            .radius(8.0)
            .fill(l.theme.accent)
            .focusable(true)
            .disabled(s.mobile_resolve_in_flight)
            .child(text("Connect").font(l.styles.ui_label).color(t.bg))
            .on_press(|s: &mut State, _tx: &mut Tx| connect_mobile(s)),
    );
    root.child(buttons)
}

fn mobile_servers_view(s: &State, l: Look) -> El {
    let t = l.theme.t;
    let can_delete = s.server_entries.len() > 1;
    let mut list = col()
        .key("mobile-servers-list")
        .w_full()
        .min_w(0.0)
        .padding(16.0)
        .gap(8.0);
    for (index, entry) in s.server_entries.iter().enumerate() {
        let profile = &entry.profile;
        let active = index == s.active_server;
        let id = profile.id.clone();
        let edit_id = profile.id.clone();
        let delete_id = profile.id.clone();
        let mut row_el = row()
            .key(format!("server-item-{}", profile.id))
            .role("button")
            .label(profile.display_name())
            .w_full()
            .min_w(0.0)
            .min_h(56.0)
            .padding(12.0)
            .gap(8.0)
            .center_y()
            .radius(8.0)
            .fill(if active { t.hover } else { t.card })
            .border(
                1.0,
                if active {
                    l.theme.accent
                } else {
                    t.card_border
                },
            )
            .hover(t.hover)
            .press(t.press)
            .focusable(true);
        let mut info = col().grow(1.0).min_w(0.0).gap(2.0).child(
            text(profile.display_name())
                .font(l.styles.ui_body)
                .color(t.text)
                .max_lines(1),
        );
        let detail = if active {
            format!("{} · Active", profile.endpoint_label())
        } else {
            profile.endpoint_label()
        };
        info = info.child(
            text(detail)
                .font(l.styles.ui_label)
                .color(t.text_secondary)
                .max_lines(1),
        );
        row_el = row_el.child(info).child(
            el().key(format!("server-edit-{}", profile.id))
                .role("button")
                .label(format!("Edit {}", profile.display_name()))
                .min_h(32.0)
                .px(10.0)
                .center()
                .radius(6.0)
                .fill(t.card)
                .border(1.0, t.card_border)
                .child(text("Edit").font(l.styles.ui_label).color(t.text))
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.open_edit_server_form(&edit_id);
                }),
        );
        if can_delete {
            row_el = row_el.child(
                el().key(format!("server-delete-{}", profile.id))
                    .role("button")
                    .label(format!("Delete {}", profile.display_name()))
                    .min_h(32.0)
                    .px(10.0)
                    .center()
                    .radius(6.0)
                    .fill(t.card)
                    .border(1.0, t.card_border)
                    .child(text("Delete").font(l.styles.ui_label).color(t.text))
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.remove_server_profile(&delete_id);
                    }),
            );
        }
        list = list.child(row_el.on_press(move |s: &mut State, _tx: &mut Tx| {
            if let Some(index) = s
                .server_entries
                .iter()
                .position(|entry| entry.profile.id == id)
            {
                if index != s.active_server {
                    s.switch_server(index);
                }
                if s.runtime_waker.is_some() && !s.workers_started {
                    s.workers_started = true;
                    s.mobile_started = true;
                }
                if s.workers_started {
                    s.start_active_workers();
                }
            }
            s.mobile_server_settings = false;
            s.mobile_server_form = false;
            s.mobile_drawer_open = false;
        }));
    }
    list = list.child(
        el().key("server-add")
            .role("button")
            .label("Add server")
            .w_full()
            .min_w(0.0)
            .min_h(44.0)
            .center()
            .radius(8.0)
            .fill(t.card)
            .border(1.0, t.card_border)
            .hover(t.hover)
            .press(t.press)
            .focusable(true)
            .child(
                row()
                    .gap(8.0)
                    .center_y()
                    .child(icon(&ICON_PLUS, 16.0).color(t.text))
                    .child(text("Add server").font(l.styles.ui_label).color(t.text)),
            )
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.open_add_server_form();
            }),
    );
    if let Some(error) = &s.server_save_error {
        list = list.child(
            text(error.clone())
                .key("server-error")
                .font(l.styles.ui_label)
                .color(error_color(l.theme.dark))
                .wrap_anywhere()
                .w_full()
                .min_w(0.0),
        );
    }
    col()
        .key("mobile-servers")
        .w_full()
        .h_full()
        .fill(t.bg)
        .child(mobile_top_bar("Servers", l, |inner| {
            inner.mobile_server_settings = false;
            inner.mobile_server_form = false;
            inner.mobile_drawer_open = true;
        }))
        .child(
            col()
                .w_full()
                .min_w(0.0)
                .shrink()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(list),
        )
}

const MOBILE_SWIPE_THRESHOLD: f32 = 32.0;
const MOBILE_EDGE_SWIPE_WIDTH: f32 = 24.0;

fn mobile_swipe_opens_drawer(s: &mut State, d: &mut Drag, _tx: &mut Tx) {
    if d.phase == Phase::Up
        && !d.cancelled()
        && d.dx >= MOBILE_SWIPE_THRESHOLD
        && d.dx >= d.dy.abs()
    {
        s.mobile_drawer_open = true;
    }
}

fn mobile_swipe_closes_drawer(s: &mut State, d: &mut Drag, _tx: &mut Tx) {
    if d.phase == Phase::Up
        && !d.cancelled()
        && d.dx <= -MOBILE_SWIPE_THRESHOLD
        && -d.dx >= d.dy.abs()
    {
        s.mobile_drawer_open = false;
    }
}

fn mobile_swipe_gestures(base: El, drawer_open: bool, can_open: bool) -> El {
    if drawer_open {
        base.claims_drag_axis(true)
            .on_drag(mobile_swipe_closes_drawer)
            .on_edge_drag(
                SwipeEdge::Right,
                MOBILE_EDGE_SWIPE_WIDTH,
                mobile_swipe_closes_drawer,
            )
    } else if can_open {
        base.claims_drag_axis(true)
            .on_drag(mobile_swipe_opens_drawer)
            .on_edge_drag(
                SwipeEdge::Left,
                MOBILE_EDGE_SWIPE_WIDTH,
                mobile_swipe_opens_drawer,
            )
    } else {
        base
    }
}

fn mobile_home(s: &State, l: Look) -> El {
    let t = l.theme.t;
    let body = if s.share.has_content() {
        col()
            .key("mobile-share-draft")
            .w_full()
            .min_w(0.0)
            .gap(10.0)
            .center()
            .child(
                text("Shared content is ready")
                    .font(l.styles.ui_body)
                    .color(t.text),
            )
            .child(
                text("Choose a project or session to send it in.")
                    .font(l.styles.ui_label)
                    .color(t.text_secondary),
            )
            .child(
                el().key("mobile-share-target")
                    .role("button")
                    .label("Choose target")
                    .min_h(42.0)
                    .px(18.0)
                    .center()
                    .radius(8.0)
                    .fill(l.theme.accent)
                    .hover(t.hover)
                    .press(t.press)
                    .focusable(true)
                    .child(
                        text("Choose target")
                            .font(l.styles.ui_label)
                            .color(t.bg),
                    )
                    .on_press(|s: &mut State, _tx: &mut Tx| share::open_share_target(s)),
            )
    } else {
        col().center().child(
            text("Choose a session from the sidebar")
                .font(l.styles.ui_body)
                .color(t.text_secondary),
        )
    };
    col()
        .key("mobile-home")
        .w_full()
        .h_full()
        .fill(t.bg)
        .child(
            row()
                .w_full()
                .min_h(52.0)
                .px(12.0)
                .py(8.0)
                .gap(10.0)
                .center_y()
                .fill(t.card)
                .child(mobile_header_button(
                    "mobile-sessions-button",
                    "Sessions",
                    &ICON_CHEVRON_LEFT,
                    l,
                    |s| s.mobile_drawer_open = true,
                ))
                .child(
                    text("EchoChamber")
                        .font(l.styles.ui_title)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0),
                ),
        )
        .child(
            col()
                .key("mobile-home-empty")
                .w_full()
                .min_w(0.0)
                .grow(1.0)
                .min_h(0.0)
                .center()
                .padding(24.0)
                .child(body),
        )
}

fn mobile_view(s: &State, cx: &mut Cx<State>) -> El {
    s.sync_system_dark(cx.system_dark());
    let l = s.look();
    let t = l.theme.t;
    let [top, right, bottom, left] = cx.safe_area();
    let bottom = bottom.max(cx.keyboard_inset());
    let (window_width, window_height) = cx.window_size();
    let width = (window_width - left - right).max(0.0);
    let height = (window_height - top - bottom).max(0.0);
    let mut overlays = Vec::new();

    let content = if s.mobile_settings_open {
        mobile_connect_view(s, l, false)
    } else if s.mobile_server_settings {
        if s.mobile_server_form {
            mobile_connect_view(s, l, true)
        } else {
            mobile_servers_view(s, l)
        }
    } else if s.mobile_drawer_open {
        sidebar_panel(s, l, width, true)
    } else if s.show_settings {
        let mut screen = col()
            .key("mobile-settings")
            .w_full()
            .min_w(0.0)
            .h_full()
            .fill(t.bg)
            .child(mobile_top_bar("Settings", l, |inner| {
                commit_all_shortcut_edits(inner);
                inner.show_settings = false;
            }));
        screen = screen.child(settings_view(s, l, width, true, &mut overlays));
        screen
    } else if s.brainstorm.open {
        crate::brainstorm::brainstorm_view(s, l, true)
    } else {
        match &s.open_session {
            Some(session_id) => {
                if let Some(kind) = tabs::active_panel_tab(s) {
                    panels::tab_view(s, l, kind, width)
                } else {
                    session_view(s, session_id, l, width, true)
                }
            }
            None => mobile_home(s, l),
        }
    };

    if !s.mobile_settings_open
        && !s.mobile_server_settings
        && !s.show_settings
        && !s.mobile_drawer_open
        && !s.brainstorm.open
        && !session_modal_open(s)
        && !project_dialog_open(s)
        && s.open_session.is_some()
        && let Some(popup) = autocomplete_popup(s, l, (width - 120.0).max(260.0))
    {
        overlays.push(popup);
    }
    if !s.mobile_settings_open
        && !s.mobile_server_settings
        && !s.show_settings
        && !s.mobile_drawer_open
        && !s.brainstorm.open
        && !session_modal_open(s)
        && !project_dialog_open(s)
        && s.open_session.is_some()
        && let Some(popup) = composer_options_popup(s, l, (width - 48.0).max(240.0))
    {
        overlays.push(popup);
    }
    if !s.mobile_settings_open
        && !s.mobile_server_settings
        && !s.show_settings
        && !s.mobile_drawer_open
        && !s.brainstorm.open
        && !session_modal_open(s)
        && !project_dialog_open(s)
        && s.open_session.is_some()
        && let Some(popup) = composer_attachment_popup(s, l, (width - 48.0).max(260.0))
    {
        overlays.push(popup);
    }
    if !s.mobile_settings_open
        && !s.mobile_server_settings
        && !s.mobile_drawer_open
        && !s.show_settings
    {
        if let Some(overlay) = image_overlay_view(s, l, width, height) {
            overlays.push(overlay);
        }
        if let Some(overlay) = panels::mobile_overlay_view(s, l, width, height) {
            overlays.push(overlay);
        }
    }
    if !s.mobile_settings_open && !s.mobile_server_settings && !s.show_settings {
        if let Some(overlay) = share::share_target_overlay(s, l, width, height) {
            overlays.push(overlay);
        }
        if let Some(overlay) = session_dialog_overlay(s, l, width, height) {
            overlays.push(overlay);
        }
        if let Some(overlay) = project_create_overlay(s, l, width, height) {
            overlays.push(overlay);
        }
        if let Some(overlay) = worktree_dialog_overlay(s, l, width, height) {
            overlays.push(overlay);
        }
        if let Some(request) = &s.popup_menu
            && request.is_open()
        {
            let kit = settings_kit(l);
            let _ = rune_kit::Menu::from_popup_menu(
                "context-menu",
                request,
                |s: &mut State, picked, tx: &mut Tx| {
                    s.popup_menu = None;
                    tx.resolve_popup_menu(picked);
                },
            )
            .build(&kit, &mut overlays);
        }
    }

    let can_open_drawer = !s.mobile_settings_open
        && !s.mobile_server_settings
        && !s.show_settings
        && !s.brainstorm.open
        && !session_modal_open(s)
        && !project_dialog_open(s);
    let base = col()
        .key("mobile-root")
        .transition(Transition::opacity())
        .instant_changes()
        .w_full()
        .h_full()
        .fill(t.bg)
        .pt(top)
        .pr(right)
        .pb(bottom)
        .pl(left)
        .child(content);
    let base = mobile_swipe_gestures(base, s.mobile_drawer_open, can_open_drawer);
    rune_kit::root(base, overlays)
}

/// Launches the touch-first client used by the Android app.
pub fn run_mobile() {
    AppSpec {
        setup: Some(setup_mobile),
        poll: Some(mobile_poll),
        ..AppSpec::without_init("EchoChamber", (393.0, 852.0), mobile_view)
    }
    .with_init(new_mobile)
    .on_key_capture(mobile_key_capture)
    .on_popup_menu(mobile_popup_menu)
    .on_share(share::receive_shared_content)
    .run();
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use rune::{Env, Runtime, TouchPhase};

    use super::*;

    struct ConfigRoot(PathBuf);

    impl ConfigRoot {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "echochamber-mobile-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).expect("create temp config root");
            crate::TEST_CONFIG_HOME.with(|slot| *slot.borrow_mut() = Some(root.clone()));
            Self(root)
        }
    }

    impl Drop for ConfigRoot {
        fn drop(&mut self) {
            crate::TEST_CONFIG_HOME.with(|slot| *slot.borrow_mut() = None);
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn mobile_state(settings_open: bool) -> State {
        let client = build_client(MOBILE_DEFAULT_HOST, 4096, "");
        let mut state = State::new(EchochamberClient::new(client));
        state.mobile_settings_open = settings_open;
        state.mobile_host = TextEdit::new(MOBILE_DEFAULT_HOST);
        state.mobile_port = TextEdit::new("4096");
        state.mobile_prev_show_settings = state.show_settings;
        state.mobile_prev_open_session = state.open_session.clone();
        state
    }

    fn mobile_runtime(state: State, size: (f32, f32)) -> Runtime<State> {
        let app = AppSpec {
            setup: None,
            poll: Some(mobile_poll),
            ..AppSpec::without_init("EchoChamber", size, mobile_view)
        }
        .with_init(move || state)
        .on_key_capture(mobile_key_capture)
        .on_popup_menu(mobile_popup_menu)
        .on_share(share::receive_shared_content);
        let mut rt = app.headless_runtime(size, Env::new(true, 3.0));
        rt.set_safe_area([32.0, 0.0, 24.0, 0.0]);
        rt.frame(0.0);
        rt
    }

    #[test]
    fn mobile_connect_form_validates_and_pads_safe_area() {
        let _config = ConfigRoot::new();
        let mut rt = mobile_runtime(mobile_state(true), (393.0, 852.0));
        assert!(rt.find("mobile-connect").is_some());
        assert!(rt.find("mobile-scan-button").is_some());
        assert!(rt.find("mobile-server-host").is_some());
        assert!(rt.find("mobile-server-port").is_some());
        assert!(rt.find("mobile-server-password").is_some());

        rt.state.mobile_port = TextEdit::new("not-a-port");
        connect_mobile(&mut rt.state);
        assert!(rt.state.mobile_settings_open);
        assert!(rt.state.mobile_connect_error.is_some());
    }

    #[test]
    fn mobile_scan_button_starts_scanning() {
        fn handler() -> Result<(), String> {
            Ok(())
        }
        let _config = ConfigRoot::new();
        crate::set_pair_scan_handler(handler);
        let mut rt = mobile_runtime(mobile_state(true), (393.0, 852.0));
        rt.click("mobile-scan-button");
        assert!(rt.state.mobile_scan_in_flight);
        assert!(rt.state.mobile_connect_error.is_none());
    }

    #[test]
    fn mobile_scan_outcomes_fill_credentials_and_surface_errors() {
        let _config = ConfigRoot::new();
        let credentials =
            ServerCredentials::single("192.168.50.7", 4097, "p@ss word/x").expect("credentials");
        let mut rt = mobile_runtime(mobile_state(true), (393.0, 852.0));

        rt.update(|s, _| s.mobile_scan_in_flight = true);
        deliver_pair_scan_outcome(PairScanOutcome::Payload(credentials.pairing_uri()));
        rt.frame(0.0);
        assert!(!rt.state.mobile_scan_in_flight);
        assert!(!rt.state.mobile_resolve_in_flight);
        assert_eq!(rt.state.mobile_host.text, credentials.primary_origin().host);
        assert_eq!(rt.state.mobile_port.text, "4097");
        assert_eq!(rt.state.mobile_password.text, credentials.password);
        assert!(rt.state.mobile_connect_error.is_none());
        assert!(
            rt.state.mobile_settings_open,
            "scanning fills the form without connecting"
        );

        rt.update(|s, _| s.mobile_scan_in_flight = true);
        deliver_pair_scan_outcome(PairScanOutcome::Payload(
            "https://example.com/not-pairing".to_owned(),
        ));
        rt.frame(0.0);
        assert!(!rt.state.mobile_scan_in_flight);
        assert!(rt.state.mobile_connect_error.is_some());

        rt.update(|s, _| {
            s.mobile_connect_error = None;
            s.mobile_scan_in_flight = true;
        });
        deliver_pair_scan_outcome(PairScanOutcome::Error(
            "Camera permission denied".to_owned(),
        ));
        rt.frame(0.0);
        assert!(!rt.state.mobile_scan_in_flight);
        assert_eq!(
            rt.state.mobile_connect_error.as_deref(),
            Some("Camera permission denied")
        );

        rt.update(|s, _| {
            s.mobile_connect_error = None;
            s.mobile_scan_in_flight = true;
        });
        deliver_pair_scan_outcome(PairScanOutcome::Cancelled);
        rt.frame(0.0);
        assert!(!rt.state.mobile_scan_in_flight);
        assert!(rt.state.mobile_connect_error.is_none());
    }

    #[test]
    fn mobile_scan_resolves_reachable_origin_from_candidates() {
        let _config = ConfigRoot::new();
        let reachable_listener =
            std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind reachable listener");
        let reachable_port = reachable_listener.local_addr().unwrap().port();
        let closed_listener =
            std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind closed listener");
        let closed_port = closed_listener.local_addr().unwrap().port();
        drop(closed_listener);

        let credentials = ServerCredentials::new(
            [
                ServerOrigin::new("127.0.0.1", closed_port).unwrap(),
                ServerOrigin::new("127.0.0.1", reachable_port).unwrap(),
            ],
            "secret",
        )
        .expect("credentials");
        let mut rt = mobile_runtime(mobile_state(true), (393.0, 852.0));
        rt.update(|s, _| s.mobile_scan_in_flight = true);
        deliver_pair_scan_outcome(PairScanOutcome::Payload(credentials.pairing_uri()));
        rt.frame(0.0);
        assert!(!rt.state.mobile_scan_in_flight);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while rt.state.mobile_resolve_in_flight && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
            rt.frame(0.0);
        }
        assert!(
            !rt.state.mobile_resolve_in_flight,
            "resolution should finish"
        );
        assert!(rt.state.mobile_connect_error.is_none());
        assert_eq!(rt.state.mobile_host.text, "127.0.0.1");
        assert_eq!(rt.state.mobile_port.text, reachable_port.to_string());
        assert_eq!(rt.state.mobile_password.text, "secret");
        drop(reachable_listener);

        // When no candidate is reachable, keep the form filled and surface the error.
        let closed_a = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let closed_a_port = closed_a.local_addr().unwrap().port();
        drop(closed_a);
        let closed_b = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let closed_b_port = closed_b.local_addr().unwrap().port();
        drop(closed_b);
        let unreachable = ServerCredentials::new(
            [
                ServerOrigin::new("127.0.0.1", closed_a_port).unwrap(),
                ServerOrigin::new("127.0.0.1", closed_b_port).unwrap(),
            ],
            "secret",
        )
        .unwrap();
        rt.update(|s, _| s.mobile_scan_in_flight = true);
        deliver_pair_scan_outcome(PairScanOutcome::Payload(unreachable.pairing_uri()));
        rt.frame(0.0);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while rt.state.mobile_resolve_in_flight && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
            rt.frame(0.0);
        }
        assert!(
            !rt.state.mobile_resolve_in_flight,
            "resolution should finish"
        );
        assert!(
            rt.state.mobile_connect_error.as_deref().is_some_and(
                |error| error.contains("Could not reach any advertised server address")
            )
        );
    }

    fn test_session(id: &str, title: &str) -> Session {
        Session {
            id: id.to_owned(),
            project_id: "p1".to_owned(),
            parent_id: None,
            fork: None,
            title: Some(title.to_owned()),
            agent: None,
            model: None,
            outcome: None,
            cost: 0.0,
            tokens: opencode_sdk::TokenUsage {
                input: 0.0,
                output: 0.0,
                reasoning: 0.0,
                cache: opencode_sdk::TokenCache {
                    read: 0.0,
                    write: 0.0,
                },
            },
            time: opencode_sdk::SessionTime {
                created: 0.0,
                updated: 0.0,
                busy: None,
                idle: Some(1.0),
                viewed: None,
                archived: None,
            },
            location: opencode_sdk::SessionLocation {
                directory: "/tmp/p1".to_owned(),
                workspace_id: None,
            },
            subpath: None,
            extra: serde_json::Map::new(),
        }
    }

    #[test]
    fn mobile_settings_stack_controls_and_hide_shortcuts() {
        let _config = ConfigRoot::new();
        let mut state = mobile_state(false);
        state.show_settings = true;
        state.mobile_prev_show_settings = true;
        let rt = mobile_runtime(state, (393.0, 852.0));

        assert!(rt.find("mobile-settings").is_some());
        assert!(rt.find("settings-view").is_some());
        assert!(rt.find("settings-section-shortcuts").is_none());
        assert!(rt.find("shortcut-send_message").is_none());
        let settings_titles = rt
            .elements()
            .into_iter()
            .filter(|element| element.text.as_deref() == Some("Settings"))
            .count();
        assert_eq!(
            settings_titles, 1,
            "mobile top bar owns the only Settings title"
        );

        let (theme, _) = rt.presented("theme-picker-trigger").expect("theme picker");
        assert!(
            theme[0] >= 0.0 && theme[0] + theme[2] <= 393.0 + 0.5,
            "theme picker fits the phone width: {theme:?}"
        );
        let (font, _) = rt.presented("ui-font-trigger").expect("ui font picker");
        assert!(
            font[0] >= 0.0 && font[0] + font[2] <= 393.0 + 0.5,
            "font picker fits the phone width: {font:?}"
        );
        let (theme_row, _) = rt
            .presented("settings-row-theme-file-row")
            .expect("theme file row");
        assert!(
            theme[1] > theme_row[1] + 12.0,
            "stacked control sits below its label: row {theme_row:?}, control {theme:?}"
        );
    }

    #[test]
    fn mobile_composer_bar_scrolls_and_truncates_header_title() {
        let _config = ConfigRoot::new();
        let mut state = mobile_state(false);
        state.open_session = Some("session-1".to_owned());
        state.mobile_prev_open_session = Some("session-1".to_owned());
        state.session = Some(test_session(
            "session-1",
            "A very long mobile session title that should not overlap the header controls",
        ));
        let rt = mobile_runtime(state, (393.0, 852.0));

        assert!(rt.find("composer-options-scroll").is_some());
        let (options, _) = rt
            .presented("composer-options")
            .expect("composer options bar");
        assert!(
            options[0] >= 0.0 && options[0] + options[2] <= 393.0 + 0.5,
            "composer options stay inside the screen: {options:?}"
        );
        for key in ["composer-agent", "composer-model", "composer-thinking"] {
            assert!(rt.find(key).is_some(), "missing {key}");
        }
        let (title, _) = rt
            .presented("session-title-text")
            .expect("session title text");
        let (usage, _) = rt.presented("context-usage").expect("context usage");
        assert!(
            title[0] + title[2] <= usage[0] + 0.5,
            "truncated title must not overlap context usage: title {title:?}, usage {usage:?}"
        );
    }

    #[test]
    fn mobile_composer_attachment_popup_send_icon_and_sync_conveyor() {
        let _config = ConfigRoot::new();
        let mut state = mobile_state(false);
        state.open_session = Some("session-1".to_owned());
        state.mobile_prev_open_session = Some("session-1".to_owned());
        state.session = Some(test_session("session-1", "Mobile chat"));
        let mut rt = mobile_runtime(state, (393.0, 852.0));

        assert!(rt.find("composer-attachment").is_some());
        assert!(rt.find("send-icon").is_some());
        rt.click("composer-attachment");
        rt.frame(0.0);
        assert!(rt.find("composer-attachment-popup").is_some());
        assert!(rt.find("composer-attachment-files").is_some());
        assert!(rt.find("composer-attachment-images").is_some());
        let (popup, _) = rt
            .presented("composer-attachment-popup")
            .expect("mobile attachment popup");
        assert!(
            popup[0] >= 0.0 && popup[0] + popup[2] <= 393.0 + 0.5,
            "attachment popup fits the phone width: {popup:?}"
        );
        rt.click("composer-attachment");
        rt.frame(0.0);
        assert!(rt.find("composer-attachment-popup").is_none());

        rt.update(|s, _| {
            s.pending.clear();
            s.event_status = EventStatus::Connected;
            s.event_connected_once = true;
        });
        rt.frame(0.0);
        assert!(rt.find("sync-conveyor").is_none());
        rt.update(|s, _| {
            s.pending.insert(9999, Request::Running);
        });
        rt.frame(0.0);
        assert!(rt.find("sync-conveyor").is_some());
        let (conveyor, _) = rt.presented("sync-conveyor").expect("mobile sync conveyor");
        let (shell, _) = rt
            .presented("composer-shell")
            .expect("mobile composer shell");
        assert!(conveyor[1] + conveyor[3] <= shell[1] + 0.5);
        rt.update(|s, _| s.pending.clear());
        rt.frame(0.0);
        assert!(rt.find("sync-conveyor").is_none());

        // The open conversation also shows a blinking working marker while the agent runs.
        assert!(rt.find("agent-working").is_none());
        rt.update(|s, _| s.running.push(test_session("session-1", "Mobile chat")));
        rt.frame(0.0);
        assert!(rt.find("agent-working").is_some());
        let dot = rt
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("agent-working-dot"))
            .expect("mobile agent working dot");
        assert!(dot.loop_phase.is_some());
        let (working, _) = rt
            .presented("agent-working")
            .expect("mobile agent working indicator");
        let (shell, _) = rt
            .presented("composer-shell")
            .expect("mobile composer shell");
        assert!(working[1] + working[3] <= shell[1] + 0.5);
    }

    #[test]
    fn mobile_brainstorm_graph_opens_sessions_and_returns() {
        let _config = ConfigRoot::new();
        let mut state = mobile_state(false);
        state.open_session = Some("session-1".to_owned());
        state.session = Some(test_session("session-1", "Root chat"));
        state.mobile_prev_open_session = Some("session-1".to_owned());
        let mut branch = test_session("session-2", "Forked chat");
        branch.fork = Some(opencode_sdk::SessionFork {
            session_id: "session-1".to_owned(),
            boundary: None,
        });
        let mut other_child = test_session("session-4", "Other fork");
        other_child.fork = Some(opencode_sdk::SessionFork {
            session_id: "session-3".to_owned(),
            boundary: None,
        });
        state.brainstorm.sessions = vec![
            test_session("session-1", "Root chat"),
            branch,
            test_session("session-3", "Other root"),
            other_child,
        ];
        state.brainstorm.loaded = true;
        let mut rt = mobile_runtime(state, (393.0, 852.0));

        assert!(rt.find("session-brainstorm-button").is_some());
        rt.click("session-brainstorm-button");
        rt.frame(0.0);
        assert!(rt.state.brainstorm.open);
        assert!(rt.find("brainstorm-header").is_some());
        assert!(rt.find("brainstorm-node-session-1").is_some());
        assert!(rt.find("brainstorm-node-session-2").is_some());
        assert!(rt.find("brainstorm-node-session-3").is_none());
        assert!(rt.find("brainstorm-node-session-4").is_none());
        let (header, _) = rt
            .presented("brainstorm-header")
            .expect("mobile brainstorm header");
        assert!(
            header[0] >= 0.0 && header[0] + header[2] <= 393.0 + 0.5,
            "brainstorm header fits the phone width: {header:?}"
        );

        // Right-clicking (or long-pressing) a child opens the delete action.
        let (rect, _) = rt
            .presented("brainstorm-node-session-2")
            .expect("child node");
        let x = (rect[0] + 12.0).min(393.0 - 12.0);
        let y = rect[1] + rect[3] * 0.5;
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        rt.frame(0.0);
        assert!(rt.find("context-menu-item-delete-session").is_some());
        rt.click("context-menu-item-delete-session");
        rt.frame(0.0);
        assert!(rt.state.pending.values().any(|request| {
            matches!(request, Request::DeleteSession { session } if session == "session-2")
        }));
        rt.update(|s, _| s.pending.clear());

        rt.click("brainstorm-node-session-2");
        rt.frame(0.0);
        assert!(!rt.state.brainstorm.open);
        assert_eq!(rt.state.open_session.as_deref(), Some("session-2"));
        assert!(rt.find("conversation-header").is_some());

        rt.click("session-brainstorm-button");
        rt.frame(0.0);
        assert!(rt.state.brainstorm.open);
        rt.click("brainstorm-back-button");
        rt.frame(0.0);
        assert!(!rt.state.brainstorm.open);
        assert_eq!(rt.state.open_session.as_deref(), Some("session-2"));
        assert!(rt.find("conversation-header").is_some());
    }

    fn swipe(rt: &mut Runtime<State>, from: (f32, f32), to: (f32, f32)) {
        rt.touch(1, TouchPhase::Started, from.0, from.1, 0.0);
        for i in 1..=4 {
            let k = i as f32 / 4.0;
            rt.touch(
                1,
                TouchPhase::Moved,
                from.0 + (to.0 - from.0) * k,
                from.1 + (to.1 - from.1) * k,
                i as f64 * 0.01,
            );
        }
        rt.touch(1, TouchPhase::Ended, to.0, to.1, 0.05);
        rt.frame(1.0 / 60.0);
    }

    #[test]
    fn mobile_edge_swipes_open_and_close_drawer() {
        let _config = ConfigRoot::new();
        let mut state = mobile_state(false);
        state.open_session = Some("session-1".to_owned());
        state.mobile_prev_open_session = Some("session-1".to_owned());
        state.session = Some(test_session("session-1", "Mobile chat"));
        let mut rt = mobile_runtime(state, (393.0, 852.0));

        assert!(rt.find("sidebar").is_none());
        swipe(&mut rt, (10.0, 400.0), (160.0, 400.0));
        assert!(rt.state.mobile_drawer_open);
        assert!(rt.find("sidebar").is_some());

        swipe(&mut rt, (380.0, 400.0), (240.0, 400.0));
        assert!(!rt.state.mobile_drawer_open);
        assert!(rt.find("sidebar").is_none());
        assert!(rt.find("conversation-header").is_some());
    }

    #[test]
    fn mobile_conversation_and_composer_swipes_open_drawer() {
        let _config = ConfigRoot::new();
        let mut state = mobile_state(false);
        state.open_session = Some("session-1".to_owned());
        state.mobile_prev_open_session = Some("session-1".to_owned());
        state.session = Some(test_session("session-1", "Mobile chat"));
        let mut rt = mobile_runtime(state, (393.0, 852.0));

        let (composer, _) = rt.presented("composer").expect("composer");
        let y = composer[1] + composer[3] * 0.5;
        swipe(&mut rt, (100.0, y), (260.0, y));
        assert!(rt.state.mobile_drawer_open);
        assert!(rt.find("sidebar").is_some());

        // Swiping back inside the drawer closes it without using the edge.
        let (sidebar, _) = rt.presented("sidebar").expect("sidebar");
        let drawer_y = sidebar[1] + sidebar[3] * 0.5;
        swipe(&mut rt, (300.0, drawer_y), (120.0, drawer_y));
        assert!(!rt.state.mobile_drawer_open);
        assert!(rt.find("conversation-header").is_some());
    }

    #[test]
    fn mobile_session_opens_drawer_and_closes_it_from_touch() {
        let _config = ConfigRoot::new();
        let mut state = mobile_state(false);
        state.open_session = Some("session-1".to_owned());
        state.show_settings = false;
        state.mobile_prev_open_session = Some("session-1".to_owned());
        let mut rt = mobile_runtime(state, (393.0, 852.0));

        assert!(rt.find("conversation-header").is_some());
        assert!(rt.find("composer").is_some());
        assert!(rt.find("mobile-sessions-button").is_some());

        rt.click("mobile-sessions-button");
        rt.frame(0.0);
        assert!(rt.find("sidebar").is_some());
        assert!(rt.find("mobile-drawer-close").is_some());

        rt.click("mobile-drawer-close");
        rt.frame(0.0);
        assert!(rt.find("sidebar").is_none());
        assert!(rt.find("conversation-header").is_some());
    }

    fn test_project(id: &str, name: &str) -> Project {
        Project {
            id: id.to_owned(),
            canonical: format!("/tmp/{id}"),
            vcs: Some("git".to_owned()),
            name: Some(name.to_owned()),
            icon: None,
            commands: None,
            time: opencode_sdk::ProjectTime {
                created: 0,
                updated: 0,
                active: 0,
                archived: None,
            },
            sandboxes: Vec::new(),
        }
    }

    #[test]
    fn mobile_worktree_icon_opens_dialog_and_closes_drawer() {
        let _config = ConfigRoot::new();
        let mut state = mobile_state(false);
        state.mobile_drawer_open = true;
        state.projects = vec![test_project("p1", "Alpha")];
        let mut rt = mobile_runtime(state, (393.0, 852.0));

        assert!(rt.find("sidebar").is_some());
        rt.click("project-worktree-new-p1");
        rt.frame(0.0);
        assert!(!rt.state.mobile_drawer_open);
        assert!(rt.state.worktree_create_open);
        assert!(rt.find("worktree-create-overlay").is_some());
        assert!(rt.find("worktree-create-name").is_some());
    }

    #[test]
    fn mobile_project_add_opens_directory_browser_and_closes_drawer() {
        let _config = ConfigRoot::new();
        let mut state = mobile_state(false);
        state.mobile_drawer_open = true;
        state.projects = vec![test_project("p1", "Alpha")];
        let mut rt = mobile_runtime(state, (393.0, 852.0));

        assert!(rt.find("sidebar").is_some());
        rt.click("project-add");
        rt.frame(0.0);
        assert!(!rt.state.mobile_drawer_open);
        assert!(rt.state.project_create_open);
        assert!(rt.find("project-create-overlay").is_some());
        assert!(rt.find("project-create-path").is_some());
        assert!(rt.find("project-create-confirm").is_some());
    }

    #[test]
    fn mobile_sidebar_status_uses_running_dot_and_underlines_unread_names() {
        let _config = ConfigRoot::new();
        let mut state = mobile_state(false);
        state.mobile_drawer_open = true;
        state.projects = vec![test_project("p1", "Alpha")];
        state.expanded_projects.insert("p1".to_owned());

        let mut running = test_session("running", "Working chat");
        running.project_id = "p1".to_owned();
        running.time.idle = None;
        state.running = vec![running.clone()];

        let mut unread = test_session("unread", "Unread chat");
        unread.project_id = "p1".to_owned();
        unread.time.idle = Some(2.0);
        unread.time.viewed = Some(1.0);

        let mut read = test_session("read", "Read chat");
        read.project_id = "p1".to_owned();
        read.time.idle = Some(1.0);
        read.time.viewed = Some(1.0);

        state.project_sessions.insert(
            "p1".to_owned(),
            vec![
                ProjectSession {
                    session: running.clone(),
                    latest_user: None,
                },
                ProjectSession {
                    session: unread,
                    latest_user: None,
                },
                ProjectSession {
                    session: read,
                    latest_user: None,
                },
            ],
        );
        let mut rt = mobile_runtime(state, (393.0, 852.0));
        let frame = rt.frame_snapshot(0.0);
        let underlined = |key: &str| {
            frame.snapshot.commands.iter().any(|command| {
                matches!(
                    command,
                    rune::PaintCommand::Text(run)
                        if run.key.as_deref() == Some(key) && run.underline.is_some()
                )
            })
        };

        let project_dot = rt
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("project-status-p1"))
            .expect("project status dot");
        assert!(
            project_dot.loop_phase.is_some(),
            "project with a working session gets a blinking dot"
        );
        assert!(rt.find("project-name-p1").is_some());
        assert!(
            underlined("project-name-p1"),
            "unread project name is underlined"
        );
        assert!(
            underlined("project-session-p1-unread-label"),
            "unread session name is underlined"
        );
        assert!(
            !underlined("project-session-p1-read-label"),
            "read session name is not underlined"
        );
        assert!(
            !underlined("project-session-p1-running-label"),
            "running session name is not underlined"
        );

        let running_dot = rt
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("project-session-p1-running-dot"))
            .expect("running session dot");
        assert!(running_dot.loop_phase.is_some());

        for key in [
            "project-session-p1-unread-dot",
            "project-session-p1-read-dot",
        ] {
            let dot = rt
                .elements()
                .into_iter()
                .find(|element| element.key.as_deref() == Some(key))
                .expect("mobile non-running dot slot");
            assert!(dot.loop_phase.is_none(), "{key} is not blinking");
            assert!(dot.border_color.is_none(), "{key} has no outline circle");
            assert!(
                dot.effective_fill.is_none_or(|fill| fill.a == 0.0),
                "{key} has no filled circle"
            );
        }
    }

    #[test]
    fn mobile_drawer_session_context_menu_opens_and_renames() {
        let _config = ConfigRoot::new();
        let mut state = mobile_state(false);
        state.mobile_drawer_open = true;
        state.projects = vec![test_project("p1", "Alpha")];
        state.expanded_projects.insert("p1".to_owned());
        let mut chat = test_session("s1", "Drawer chat");
        chat.project_id = "p1".to_owned();
        state.project_sessions.insert(
            "p1".to_owned(),
            vec![ProjectSession {
                session: chat,
                latest_user: None,
            }],
        );
        let mut rt = mobile_runtime(state, (393.0, 852.0));
        let (rect, _) = rt
            .presented("project-session-p1-s1")
            .expect("drawer session row");
        let x = (rect[0] + rect[2] * 0.5).min(393.0 - 12.0);
        let y = rect[1] + rect[3] * 0.5;
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        rt.frame(0.0);
        assert!(rt.find("context-menu-item-rename-session").is_some());
        assert!(rt.find("context-menu-item-move-to-worktree").is_some());
        assert!(rt.find("context-menu-item-interrupt-session").is_some());
        assert!(rt.find("context-menu-item-fork-session").is_some());
        assert!(rt.find("context-menu-item-delete-session").is_some());

        rt.click("context-menu-item-rename-session");
        rt.frame(0.0);
        assert!(!rt.state.mobile_drawer_open);
        assert!(rt.state.rename_open);
        assert_eq!(rt.state.rename_target.as_deref(), Some("s1"));
        assert!(rt.find("session-rename-overlay").is_some());
    }

    #[test]
    fn mobile_saved_servers_switch_keep_separate_views_and_add_connections() {
        let _config = ConfigRoot::new();
        let alpha = ServerProfile::new(
            "one",
            "Alpha",
            [ServerOrigin::new("10.0.0.1", 4096).unwrap()],
            "",
        )
        .unwrap();
        let beta = ServerProfile::new(
            "two",
            "Beta",
            [ServerOrigin::new("10.0.0.2", 4096).unwrap()],
            "",
        )
        .unwrap();
        crate::servers::save_store(&[alpha, beta], Some("one")).unwrap();

        let mut rt = mobile_runtime(new_mobile(), (393.0, 852.0));
        assert_eq!(rt.state.server_entries.len(), 2);
        assert_eq!(rt.state.active_profile().id, "one");
        assert!(!rt.state.mobile_settings_open);

        rt.update(|s, _| {
            s.open_session = Some("s-one".to_owned());
            s.mobile_prev_open_session = s.open_session.clone();
            s.composer = TextEdit::new("draft one");
            s.mobile_drawer_open = true;
        });
        rt.frame(0.0);
        rt.click("mobile-server-nav");
        assert!(rt.state.mobile_server_settings);
        assert!(rt.find("mobile-servers").is_some());
        assert!(rt.find("server-item-one").is_some());
        assert!(rt.find("server-item-two").is_some());
        assert!(rt.find("mobile-server-nav").is_none());

        rt.click("server-edit-one");
        assert!(rt.state.mobile_server_settings);
        assert!(rt.state.mobile_server_form);
        assert_eq!(rt.state.mobile_host.text, "10.0.0.1");
        assert!(rt.find("mobile-server-host").is_some());
        rt.click("mobile-connect-cancel");
        assert!(rt.state.mobile_server_settings);
        assert!(!rt.state.mobile_server_form);
        assert!(rt.find("mobile-servers").is_some());

        rt.click("server-item-two");
        assert!(!rt.state.mobile_server_settings);
        assert_eq!(rt.state.active_profile().id, "two");
        assert!(rt.state.open_session.is_none());
        assert!(rt.state.composer.text.is_empty());

        rt.update(|s, _| {
            s.open_session = Some("s-two".to_owned());
            s.mobile_prev_open_session = s.open_session.clone();
            s.composer = TextEdit::new("draft two");
            s.mobile_drawer_open = true;
        });
        rt.frame(0.0);
        rt.click("mobile-server-nav");
        rt.click("server-add");
        assert!(rt.state.mobile_server_form);
        assert!(rt.find("mobile-server-host").is_some());
        rt.update(|s, _| {
            s.mobile_host = TextEdit::new("10.0.0.3");
            s.mobile_port = TextEdit::new("4096");
            s.mobile_password = TextEdit::new("");
        });
        rt.click("mobile-connect-button");
        assert_eq!(rt.state.server_entries.len(), 3);
        assert_eq!(rt.state.active_profile().primary_origin().host, "10.0.0.3");
        assert!(!rt.state.mobile_settings_open);
        assert!(!rt.state.mobile_server_settings);

        rt.update(|s, _| {
            s.mobile_drawer_open = true;
            s.mobile_prev_open_session = s.open_session.clone();
        });
        rt.frame(0.0);
        rt.click("mobile-server-nav");
        rt.click("server-item-one");
        assert_eq!(rt.state.active_profile().id, "one");
        assert_eq!(rt.state.open_session.as_deref(), Some("s-one"));
        assert_eq!(rt.state.composer.text, "draft one");

        rt.update(|s, _| {
            s.mobile_drawer_open = true;
            s.mobile_prev_open_session = s.open_session.clone();
        });
        rt.frame(0.0);
        rt.click("mobile-server-nav");
        rt.click("server-item-two");
        assert_eq!(rt.state.open_session.as_deref(), Some("s-two"));
        assert_eq!(rt.state.composer.text, "draft two");

        let reloaded = new_mobile();
        assert_eq!(reloaded.server_entries.len(), 3);
        assert_eq!(reloaded.active_profile().id, "two");
        let store = crate::servers::load_store();
        assert_eq!(store.profiles.len(), 3);
        assert_eq!(store.active.as_deref(), Some("two"));
    }

    #[test]
    fn mobile_first_connect_saves_draft_server_as_active_profile() {
        let _config = ConfigRoot::new();
        let state = new_mobile();
        assert!(state.mobile_settings_open);
        assert!(state.server_draft);
        assert_eq!(state.server_entries.len(), 1);
        let mut rt = mobile_runtime(state, (393.0, 852.0));
        rt.update(|s, _| {
            s.mobile_host = TextEdit::new("192.168.1.30");
            s.mobile_port = TextEdit::new("4096");
            s.mobile_password = TextEdit::new("");
        });
        rt.click("mobile-connect-button");
        assert!(!rt.state.mobile_settings_open);
        assert!(!rt.state.server_draft);
        assert_eq!(rt.state.server_entries.len(), 1);
        assert_eq!(
            rt.state.active_profile().endpoint_label(),
            "192.168.1.30:4096"
        );
        let store = crate::servers::load_store();
        assert_eq!(store.profiles.len(), 1);
        assert_eq!(store.profiles[0].primary_origin().host, "192.168.1.30");
        assert_eq!(store.active.as_deref(), Some("default"));
    }

    #[test]
    fn mobile_legacy_single_server_migrates_to_saved_profile() {
        let _config = ConfigRoot::new();
        let dir = crate::app_config_dir();
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("mobile-server.json"),
            r#"{"host":"192.168.50.7","port":4097}"#,
        )
        .unwrap();
        let state = new_mobile();
        assert_eq!(state.server_entries.len(), 1);
        assert_eq!(state.active_profile().primary_origin().host, "192.168.50.7");
        assert_eq!(state.active_profile().primary_origin().port, 4097);
        assert!(!state.mobile_settings_open);
        let store = crate::servers::load_store();
        assert_eq!(store.profiles.len(), 1);
        assert_eq!(store.profiles[0].primary_origin().host, "192.168.50.7");
    }

    #[test]
    fn mobile_share_text_opens_target_picker_and_chooses_project_session() {
        let _config = ConfigRoot::new();
        let mut state = mobile_state(false);
        state.projects = vec![
            test_project("p1", "Alpha"),
            test_project("p2", "Beta"),
        ];
        let s1 = test_session("s1", "One");
        state.open_session = Some("s1".to_owned());
        state.session = Some(s1.clone());
        state.mobile_prev_open_session = state.open_session.clone();
        state.project_sessions.insert(
            "p1".to_owned(),
            vec![ProjectSession {
                session: s1,
                latest_user: None,
            }],
        );
        let mut s2 = test_session("s2", "Two");
        s2.project_id = "p2".to_owned();
        s2.location.directory = "/tmp/p2".to_owned();
        state.project_sessions.insert(
            "p2".to_owned(),
            vec![ProjectSession {
                session: s2,
                latest_user: None,
            }],
        );
        let mut rt = mobile_runtime(state, (393.0, 852.0));
        let content = rune::SharedContent::new()
            .with_text("https://example.com/article")
            .with_subject("Article");
        rt.update(|s, tx| crate::share::receive_shared_content(s, content, tx));
        rt.frame(0.0);

        assert_eq!(rt.state.composer.text, "https://example.com/article");
        assert!(rt.state.share.target_open);
        assert_eq!(rt.state.share.selected_project.as_deref(), Some("p1"));
        assert!(rt.find("share-target-overlay").is_some());
        assert!(rt.find("share-project-p2").is_some());
        assert!(rt.find("share-session-s1").is_some());

        rt.click("share-project-p2");
        rt.frame(0.0);
        assert_eq!(rt.state.share.selected_project.as_deref(), Some("p2"));
        assert!(rt.find("share-session-s2").is_some());

        rt.click("share-session-s2");
        rt.frame(0.0);
        assert!(!rt.state.share.target_open);
        assert_eq!(rt.state.open_session.as_deref(), Some("s2"));
        assert_eq!(rt.state.composer.text, "https://example.com/article");
        assert_eq!(rt.state.share.texts, vec!["https://example.com/article"]);
    }

    #[test]
    fn mobile_share_image_and_resource_attach_and_new_session_keeps_draft() {
        let _config = ConfigRoot::new();
        let mut state = mobile_state(false);
        state.projects = vec![test_project("p1", "Alpha")];
        let mut rt = mobile_runtime(state, (393.0, 852.0));
        let image = vec![137, 80, 78, 71, 1, 2, 3, 4];
        let notes = b"hello shared file".to_vec();
        let content = rune::SharedContent::new()
            .with_text("look at these")
            .with_mime("image/png")
            .with_file(
                rune::FileHandle::from_bytes("photo.png", image.clone())
                    .with_mime("image/png"),
            )
            .with_file(
                rune::FileHandle::from_bytes("notes.txt", notes.clone())
                    .with_mime("text/plain"),
            );
        rt.update(|s, tx| crate::share::receive_shared_content(s, content, tx));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while rt.state.share.loading > 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
            rt.frame(0.0);
        }
        assert_eq!(rt.state.share.loading, 0);
        assert_eq!(rt.state.composer_files.len(), 2);
        assert!(rt.state.share.target_open);
        let image_attachment = rt
            .state
            .composer_files
            .iter()
            .find(|item| item.file.name.as_deref() == Some("photo.png"))
            .expect("shared image attached");
        assert!(image_attachment.is_image);
        assert!(
            image_attachment
                .file
                .uri
                .starts_with("data:image/png;base64,")
        );
        use base64::Engine as _;
        let encoded = image_attachment
            .file
            .uri
            .strip_prefix("data:image/png;base64,")
            .unwrap();
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap(),
            image
        );
        let notes_attachment = rt
            .state
            .composer_files
            .iter()
            .find(|item| item.file.name.as_deref() == Some("notes.txt"))
            .expect("shared resource attached");
        assert!(!notes_attachment.is_image);
        assert!(
            notes_attachment
                .file
                .uri
                .starts_with("data:text/plain;base64,")
        );

        rt.click("share-new-session-p1");
        rt.frame(0.0);
        assert!(!rt.state.share.target_open);
        assert!(rt.state.mobile_drawer_open == false);
        assert!(rt.state.pending.values().any(|request| matches!(
            request,
            Request::CreateSession { directory: Some(directory) } if directory == "/tmp/p1"
        )));

        let created = test_session("new-s1", "New chat");
        let res_tx = rt
            .state
            .services
            .as_ref()
            .expect("services")
            .res_tx
            .clone();
        let request = Request::CreateSession {
            directory: Some("/tmp/p1".to_owned()),
        };
        let id = rt.state.next_id;
        rt.state.next_id += 1;
        res_tx
            .send(Res {
                cmd: Cmd {
                    id,
                    request: request.clone(),
                },
                result: Ok(Payload::SessionCreated(Box::new(created))),
            })
            .unwrap();
        rt.frame(0.0);
        assert_eq!(rt.state.open_session.as_deref(), Some("new-s1"));
        assert_eq!(rt.state.composer.text, "look at these");
        assert_eq!(rt.state.composer_files.len(), 2);

        rt.update(|s, _| {
            s.composer = TextEdit::new("look at these\nwhat is in them?");
        });
        rt.frame(0.0);
        rt.click("send");
        rt.frame(0.0);
        let prompt = rt
            .state
            .pending
            .values()
            .find_map(|request| match request {
                Request::Prompt { session, input } if session == "new-s1" => Some(input),
                _ => None,
            })
            .expect("prompt queued");
        assert_eq!(prompt.text, "look at these\nwhat is in them?");
        assert_eq!(prompt.files.len(), 2);
        assert!(prompt.files.iter().any(|file| {
            file.name.as_deref() == Some("photo.png")
                && file.uri.starts_with("data:image/png;base64,")
        }));
        assert!(prompt.files.iter().any(|file| {
            file.name.as_deref() == Some("notes.txt")
                && file.uri.starts_with("data:text/plain;base64,")
        }));
        assert!(!rt.state.share.has_content());
        assert!(rt.state.composer.text.is_empty());
        assert!(rt.state.composer_files.is_empty());
    }

    #[test]
    fn mobile_share_during_first_connect_survives_profile_creation() {
        let _config = ConfigRoot::new();
        let state = new_mobile();
        assert!(state.mobile_settings_open);
        let mut rt = mobile_runtime(state, (393.0, 852.0));
        let content = rune::SharedContent::new().with_text("https://example.com/shared");
        rt.update(|s, tx| crate::share::receive_shared_content(s, content, tx));
        rt.frame(0.0);
        assert_eq!(rt.state.composer.text, "https://example.com/shared");
        assert!(rt.state.share.target_open);

        rt.update(|s, _| {
            s.mobile_host = TextEdit::new("192.168.1.30");
            s.mobile_port = TextEdit::new("4096");
            s.mobile_password = TextEdit::new("");
        });
        rt.click("mobile-connect-button");
        rt.frame(0.0);
        assert!(!rt.state.mobile_settings_open);
        assert_eq!(rt.state.composer.text, "https://example.com/shared");
        assert!(rt.state.share.target_open);
        assert!(rt.find("share-target-overlay").is_some());
    }

    #[test]
    fn mobile_media_panel_default_sidebar_renders_as_overlay_and_back_closes() {
        let _config = ConfigRoot::new();
        let mut state = mobile_state(false);
        state.open_session = Some("s1".to_owned());
        panels::open_panel(
            &mut state,
            features::SidePanel::Media,
            panels::PanelPlacement::Sidebar,
        );
        let mut rt = mobile_runtime(state, (393.0, 852.0));
        assert!(rt.find("media-grid-overlay").is_some());
        assert!(rt.find("media-grid-close").is_some());
        rt.key(rune::KeyEvent {
            key: Key::Escape,
            mods: rune::Mods::default(),
        });
        rt.frame(0.0);
        assert!(!rt.state.media_grid_open);
        assert!(rt.find("media-grid-overlay").is_none());
    }
}