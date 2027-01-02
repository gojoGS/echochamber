//! Client feature state shared across panels: queued prompts, permission prompts, forms,
//! folded long prompts, side panel selection and the feature module states.

use std::collections::{HashMap, HashSet};

use opencode_sdk::{
    FormField, FormInfo, InboxDelivery, InboxItem, PermissionRequest,
};
use rune::{TextEdit, col, el, icon, row, text, Tx};
use serde_json::Value;

use crate::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub(crate) enum SidePanel {
    #[default]
    None,
    Files,
    Review,
    Media,
    Timeline,
    Find,
}

pub(crate) struct FeatureState {
    pub expanded_prompts: HashSet<String>,
    pub sent_quote_more: HashSet<String>,
    pub dismissed_revert_banner: Option<String>,
    pub comments: Vec<quote::PendingComment>,
    pub inbox: Vec<InboxItem>,
    pub inbox_edit: Option<InboxEditStash>,
    pub outbox: Vec<OutboxItem>,
    pub inbox_session: Option<String>,
    pub inbox_loading: bool,
    pub composer_delivery: InboxDelivery,
    pub permissions: Vec<PermissionRequest>,
    pub forms: Vec<FormInfo>,
    pub form_drafts: HashMap<String, FormDraft>,
    pub expanded_permissions: HashSet<String>,
    pub files: files::FilesState,
    pub review: review::ReviewState,
    pub side_panel: SidePanel,
    pub panel_modes: HashMap<SidePanel, panels::PanelPlacement>,
    pub floating_panel: Option<SidePanel>,
    pub overlay_panel: Option<SidePanel>,
    pub tabs: tabs::TabsState,
    pub search: search::SearchState,
    pub pending_draft: bool,
}

impl Default for FeatureState {
    fn default() -> Self {
        Self {
            expanded_prompts: HashSet::new(),
            sent_quote_more: HashSet::new(),
            dismissed_revert_banner: None,
            comments: Vec::new(),
            inbox: Vec::new(),
            inbox_edit: None,
            outbox: Vec::new(),
            inbox_session: None,
            inbox_loading: false,
            composer_delivery: InboxDelivery::Steer,
            permissions: Vec::new(),
            forms: Vec::new(),
            form_drafts: HashMap::new(),
            expanded_permissions: HashSet::new(),
            files: files::FilesState::default(),
            review: review::ReviewState::default(),
            side_panel: SidePanel::None,
            panel_modes: HashMap::new(),
            floating_panel: None,
            overlay_panel: None,
            tabs: tabs::TabsState::default(),
            search: search::SearchState::default(),
            pending_draft: false,
        }
    }
}

pub(crate) struct InboxEditStash {
    pub session: String,
    pub item: InboxItem,
    pub buffer: ComposerBuffer,
    pub delivery: InboxDelivery,
}

pub(crate) struct OutboxItem {
    pub session: String,
    pub prompt: Option<SessionPromptInput>,
    pub command: Option<SessionCommandInput>,
    pub error: String,
}

#[derive(Default, Clone)]
pub(crate) struct FormDraft {
    pub texts: HashMap<String, TextEdit>,
    pub bools: HashMap<String, Option<bool>>,
    pub selections: HashMap<String, Vec<String>>,
    pub custom: HashMap<String, TextEdit>,
    pub index: usize,
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// Folding long user prompts
// ---------------------------------------------------------------------------

/// Wrap a prompt at the conversation width using a conservative glyph-width estimate.
pub(crate) fn wrapped_lines(body: &str, content_width: f32, font_size: f32) -> usize {
    let columns = ((content_width / (font_size * 0.56)).floor() as usize).clamp(16, 240);
    let mut lines = 0usize;
    for line in body.lines() {
        let chars = line.chars().count();
        lines += if chars == 0 {
            1
        } else {
            chars.div_ceil(columns)
        };
    }
    lines.max(1)
}

pub(crate) fn prompt_is_long_at(body: &str, content_width: f32, font_size: f32) -> bool {
    wrapped_lines(body, content_width, font_size) > 12
}

pub(crate) fn toggle_prompt_fold(s: &mut State, target: &str) -> bool {
    let Some(message_id) = conversation_descriptors(&s.messages).into_iter().find_map(|d| {
        if d.key == target {
            match d.kind {
                ConversationRowKind::User { message } => {
                    s.messages.get(message).map(|m| m.id.clone())
                }
                _ => None,
            }
        } else {
            None
        }
    }) else {
        return false;
    };
    let Some(body) = s
        .messages
        .iter()
        .find(|m| m.id == message_id)
        .and_then(|m| m.text.as_deref())
    else {
        return false;
    };
    let _ = body;
    if !s.features.expanded_prompts.remove(&message_id) {
        s.features.expanded_prompts.insert(message_id);
    }
    true
}

// ---------------------------------------------------------------------------
// Queued prompts (inbox)
// ---------------------------------------------------------------------------

pub(crate) fn request_session_inbox(s: &mut State, session_id: &str) {
    s.request(Request::SessionInbox { session: session_id.to_owned() });
}

pub(crate) fn handle_inbox_payload(s: &mut State, session_id: String, items: Vec<InboxItem>) {
    if s.open_session.as_deref() == Some(session_id.as_str()) {
        s.features.inbox = items;
        s.features.inbox_session = Some(session_id);
        s.features.inbox_loading = false;
    }
}

pub(crate) fn inbox_strip(s: &State, l: Look, session_id: &str) -> Option<El> {
    let items: Vec<&InboxItem> = s
        .features
        .inbox
        .iter()
        .filter(|item| item.session_id == session_id)
        .collect();
    if items.is_empty() {
        return None;
    }
    let t = l.theme.t;
    let mut list = col().key("inbox-strip").w_full().min_w(0.0).gap(4.0).padding(8.0);
    list = list.child(
        text(format!("Queued ({})", items.len()))
            .font(l.styles.ui_label)
            .color(t.text_secondary),
    );
    for item in items {
        list = list.child(inbox_row(s, item, l));
    }
    Some(list)
}

fn inbox_row(s: &State, item: &InboxItem, l: Look) -> El {
    let t = l.theme.t;
    let id = item.id.clone();
    let session = item.session_id.clone();
    let editable = item.kind == "user";
    let text_preview = match item.kind.as_str() {
        "user" => item
            .payload
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(80)
            .collect::<String>(),
        "synthetic" => item
            .payload
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("Synthetic input")
            .chars()
            .take(80)
            .collect(),
        "compaction" => "Compaction".to_owned(),
        "move" => "Move session".to_owned(),
        other => other.to_owned(),
    };
    let mut row_el = row()
        .key(format!("inbox-item-{}", item.id))
        .w_full()
        .min_w(0.0)
        .min_h(30.0)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .fill(t.bg)
        .child(
            text(format!("{} · {}", item.kind, text_preview))
                .font(l.styles.ui_label)
                .color(t.text)
                .grow(1.0)
                .min_w(0.0)
                .max_lines(1)
                .truncate(),
        );
    if let Some(delivery) = item.delivery
        && editable
    {
        let next = if delivery == InboxDelivery::Queue {
            InboxDelivery::Steer
        } else {
            InboxDelivery::Queue
        };
        let label = if delivery == InboxDelivery::Queue { "Queue" } else { "Steer" };
        let session2 = session.clone();
        let id2 = id.clone();
        row_el = row_el.child(
            el().key(format!("inbox-delivery-{}", item.id))
                .role("button")
                .label(format!("Delivery: {label}"))
                .min_h(22.0)
                .px(6.0)
                .center()
                .radius(4.0)
                .fill(t.hover)
                .focusable(true)
                .child(text(label).font(l.styles.ui_label).color(l.theme.accent))
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.enqueue(Request::UpdateInboxDelivery {
                        session: session2.clone(),
                        item: id2.clone(),
                        delivery: next,
                    });
                }),
        );
    }
    if editable {
        let session2 = session.clone();
        let id2 = id.clone();
        row_el = row_el.child(
            el().key(format!("inbox-edit-{}", item.id))
                .role("button")
                .label("Edit queued prompt")
                .min_h(22.0)
                .px(6.0)
                .center()
                .radius(4.0)
                .hover(t.hover)
                .focusable(true)
                .child(text("Edit").font(l.styles.ui_label).color(t.text))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    undo_inbox_item(s, &session2, &id2, tx);
                }),
        );
    }
    let session3 = session.clone();
    let id3 = id.clone();
    row_el = row_el.child(
        el().key(format!("inbox-cancel-{}", item.id))
            .role("button")
            .label("Cancel queued prompt")
            .size(22.0, 22.0)
            .center()
            .radius(4.0)
            .hover(t.hover)
            .focusable(true)
            .child(icon(&ICON_CLOSE, 10.0).color(t.text_secondary))
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.enqueue(Request::CancelInboxItem {
                    session: session3.clone(),
                    item: id3.clone(),
                });
            }),
    );
    let _ = s;
    row_el
}

fn undo_inbox_item(s: &mut State, session_id: &str, item_id: &str, tx: &mut Tx) {
    let item = s
        .features
        .inbox
        .iter()
        .find(|item| item.session_id == session_id && item.id == item_id)
        .cloned();
    let Some(item) = item else { return; };
    let buffer = ComposerBuffer {
        edit: std::mem::take(&mut s.composer),
        mentions: std::mem::take(&mut s.composer_mentions),
        files: std::mem::take(&mut s.composer_files),
        comments: std::mem::take(&mut s.features.comments),
        loading: std::mem::take(&mut s.attachment_loading),
    };
    let old_delivery = s.features.composer_delivery;
    if let Some(delivery) = item.delivery {
        s.features.composer_delivery = delivery;
    }
    restore_prompt_payload(s, &item.payload);
    s.features.inbox_edit = Some(InboxEditStash {
        session: session_id.to_owned(),
        item,
        buffer,
        delivery: old_delivery,
    });
    s.enqueue(Request::CancelInboxItem {
        session: session_id.to_owned(),
        item: item_id.to_owned(),
    });
    tx.focus("composer", true);
}

/// Escape restores the draft that was in the composer before editing a queued prompt and puts the
/// queued item back on the server queue.
pub(crate) fn cancel_inbox_edit(s: &mut State, tx: &mut Tx) {
    let Some(edit) = s.features.inbox_edit.take() else {
        return;
    };
    s.composer = edit.buffer.edit;
    s.composer_mentions = edit.buffer.mentions;
    s.composer_files = edit.buffer.files;
    s.features.comments = edit.buffer.comments;
    s.attachment_loading = edit.buffer.loading;
    s.features.composer_delivery = edit.delivery;
    if edit.item.kind == "user"
        && let Some(input) = inbox_payload_input(&edit.item)
    {
        s.enqueue(Request::Prompt {
            session: edit.session,
            input,
        });
    }
    s.autocomplete.last_text = s.composer.text.clone();
    s.autocomplete.last_focus = s.composer.focus;
    tx.focus("composer", true);
}

fn inbox_payload_input(item: &InboxItem) -> Option<SessionPromptInput> {
    let payload = &item.payload;
    let metadata = payload.get("metadata").cloned();
    let text = metadata
        .as_ref()
        .and_then(quote::display_text)
        .or_else(|| payload.get("text").and_then(Value::as_str).map(str::to_owned))?;
    let files = payload
        .get("files")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|file| {
                    let uri = inbox_file_uri(file)?;
                    Some(PromptFileAttachment {
                        uri,
                        name: file
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        mention: parse_prompt_mention(file),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let agents = payload
        .get("agents")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|agent| {
                    Some(PromptAgentAttachment {
                        name: agent.get("name").and_then(Value::as_str)?.to_owned(),
                        mention: parse_prompt_mention(agent),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let skills = payload
        .get("skills")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|skill| {
                    Some(PromptSkillAttachment {
                        id: skill.get("id").and_then(Value::as_str)?.to_owned(),
                        mention: parse_prompt_mention(skill),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(SessionPromptInput {
        text,
        files,
        agents,
        skills,
        delivery: Some(item.delivery.unwrap_or(InboxDelivery::Queue)),
        metadata,
    })
}

pub(crate) fn push_outbox_prompt(
    s: &mut State,
    session: String,
    input: SessionPromptInput,
    error: String,
) {
    s.features.outbox.push(OutboxItem {
        session,
        prompt: Some(input),
        command: None,
        error,
    });
}

pub(crate) fn push_outbox_command(
    s: &mut State,
    session: String,
    input: SessionCommandInput,
    error: String,
) {
    s.features.outbox.push(OutboxItem {
        session,
        prompt: None,
        command: Some(input),
        error,
    });
}

fn retry_outbox_item(s: &mut State, index: usize) {
    if index >= s.features.outbox.len() {
        return;
    }
    let item = s.features.outbox.remove(index);
    if let Some(input) = item.prompt {
        s.enqueue(Request::Prompt {
            session: item.session,
            input,
        });
    } else if let Some(input) = item.command {
        s.enqueue(Request::Command {
            session: item.session,
            input,
        });
    }
}

fn dismiss_outbox_item(s: &mut State, index: usize) {
    if index < s.features.outbox.len() {
        s.features.outbox.remove(index);
    }
}

pub(crate) fn editing_inbox_banner(s: &State, l: Look) -> Option<El> {
    let edit = s.features.inbox_edit.as_ref()?;
    if s.open_session.as_deref() != Some(edit.session.as_str()) {
        return None;
    }
    let t = l.theme.t;
    Some(
        row()
            .key("inbox-edit-banner")
            .w_full()
            .min_w(0.0)
            .px(12.0)
            .pt(8.0)
            .gap(8.0)
            .center_y()
            .child(
                text("Editing queued prompt · Esc restores the queue item")
                    .font(l.styles.ui_label)
                    .color(t.text_secondary)
                    .grow(1.0)
                    .min_w(0.0)
                    .max_lines(2),
            )
            .child(
                el().key("inbox-edit-cancel")
                    .role("button")
                    .label("Restore queued prompt")
                    .min_h(24.0)
                    .px(8.0)
                    .center()
                    .radius(4.0)
                    .hover(t.hover)
                    .focusable(true)
                    .child(text("Restore").font(l.styles.ui_label).color(l.theme.accent))
                    .on_press(|s: &mut State, tx: &mut Tx| cancel_inbox_edit(s, tx)),
            ),
    )
}

pub(crate) fn outbox_strip(s: &State, l: Look) -> Option<El> {
    if s.features.outbox.is_empty() {
        return None;
    }
    let t = l.theme.t;
    let mut strip = col()
        .key("composer-outbox")
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .pt(8.0)
        .gap(4.0);
    for (index, item) in s.features.outbox.iter().enumerate() {
        let preview = item
            .prompt
            .as_ref()
            .map(|input| input.text.clone())
            .or_else(|| item.command.as_ref().map(|input| format!("/{} {}", input.name, input.text)))
            .unwrap_or_default()
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(80)
            .collect::<String>();
        strip = strip.child(
            row()
                .key(format!("outbox-item-{index}"))
                .w_full()
                .min_w(0.0)
                .px(8.0)
                .py(6.0)
                .gap(6.0)
                .center_y()
                .radius(6.0)
                .fill(error_color(l.theme.dark).alpha(0.10))
                .border(1.0, error_color(l.theme.dark).alpha(0.35))
                .child(
                    text(format!("Failed to send: {preview} · {}", item.error))
                        .font(l.styles.ui_label)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .max_lines(1)
                        .truncate(),
                )
                .child(
                    el().key(format!("outbox-retry-{index}"))
                        .role("button")
                        .label("Retry sending")
                        .min_h(22.0)
                        .px(6.0)
                        .center()
                        .radius(4.0)
                        .fill(l.theme.accent)
                        .focusable(true)
                        .child(text("Retry").font(l.styles.ui_label).color(t.bg))
                        .on_press(move |s: &mut State, _tx: &mut Tx| retry_outbox_item(s, index)),
                )
                .child(
                    el().key(format!("outbox-dismiss-{index}"))
                        .role("button")
                        .label("Dismiss failed send")
                        .size(22.0, 22.0)
                        .center()
                        .radius(4.0)
                        .hover(t.hover)
                        .focusable(true)
                        .child(icon(&ICON_CLOSE, 10.0).color(t.text_secondary))
                        .on_press(move |s: &mut State, _tx: &mut Tx| dismiss_outbox_item(s, index)),
                ),
        );
    }
    Some(strip)
}

#[derive(Default)]
struct RestoredPrompt {
    text: String,
    comments: Vec<quote::PendingComment>,
    mentions: Vec<ComposerMention>,
    files: Vec<ComposerAttachment>,
}

fn parse_restored_prompt(payload: &Value) -> RestoredPrompt {
    let metadata = payload.get("metadata");
    let mut restored = RestoredPrompt {
        text: metadata
            .and_then(quote::display_text)
            .or_else(|| payload.get("text").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_default(),
        comments: metadata
            .and_then(|metadata| metadata.get("comments"))
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(quote::pending_from_json).collect())
            .unwrap_or_default(),
        ..Default::default()
    };
    if let Some(files) = payload.get("files").and_then(Value::as_array) {
        for file in files {
            let Some(uri) = inbox_file_uri(file) else {
                continue;
            };
            let name = file
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| {
                    file.get("source")
                        .and_then(|source| source.get("uri"))
                        .and_then(Value::as_str)
                        .and_then(uri_basename)
                })
                .unwrap_or_else(|| "attachment".to_owned());
            let is_image = file_is_image(file, &uri, &name);
            if let Some(mention) = parse_prompt_mention(file) {
                restored.mentions.push(ComposerMention {
                    kind: ComposerMentionKind::File { uri, name },
                    token: mention.text.clone(),
                    start: mention.start,
                    end: mention.end,
                });
            } else {
                restored.files.push(ComposerAttachment {
                    file: PromptFileAttachment {
                        uri,
                        name: Some(name),
                        mention: None,
                    },
                    is_image,
                });
            }
        }
    }
    if let Some(agents) = payload.get("agents").and_then(Value::as_array) {
        for agent in agents {
            let name = agent.get("name").and_then(Value::as_str).unwrap_or("").to_owned();
            if let Some(mention) = parse_prompt_mention(agent) {
                restored.mentions.push(ComposerMention {
                    kind: ComposerMentionKind::Agent { name },
                    token: mention.text.clone(),
                    start: mention.start,
                    end: mention.end,
                });
            }
        }
    }
    if let Some(skills) = payload.get("skills").and_then(Value::as_array) {
        for skill in skills {
            let id = skill.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
            if let Some(mention) = parse_prompt_mention(skill) {
                restored.mentions.push(ComposerMention {
                    kind: ComposerMentionKind::Skill { id },
                    token: mention.text.clone(),
                    start: mention.start,
                    end: mention.end,
                });
            }
        }
    }
    restored.mentions.sort_by_key(|mention| mention.start);
    restored
}

fn apply_restored_prompt(
    text: &mut String,
    mentions: &mut Vec<ComposerMention>,
    files: &mut Vec<ComposerAttachment>,
    comments: &mut Vec<quote::PendingComment>,
    restored: RestoredPrompt,
    append: bool,
) {
    let (mut base_text, mut base_mentions, mut base_files, mut base_comments) = if append {
        (
            std::mem::take(text),
            std::mem::take(mentions),
            std::mem::take(files),
            std::mem::take(comments),
        )
    } else {
        Default::default()
    };
    let offset = if base_text.is_empty() {
        0
    } else {
        base_text.push_str("\n\n");
        base_text.len()
    };
    base_text.push_str(&restored.text);
    for mut mention in restored.mentions {
        mention.start += offset;
        mention.end += offset;
        base_mentions.push(mention);
    }
    base_mentions.sort_by_key(|mention| mention.start);
    base_files.extend(restored.files);
    base_comments.extend(restored.comments);
    *text = base_text;
    *mentions = base_mentions;
    *files = base_files;
    *comments = base_comments;
}

fn apply_restored_to_active(s: &mut State, restored: RestoredPrompt, append: bool) {
    let mut text = if append {
        std::mem::take(&mut s.composer.text)
    } else {
        String::new()
    };
    apply_restored_prompt(
        &mut text,
        &mut s.composer_mentions,
        &mut s.composer_files,
        &mut s.features.comments,
        restored,
        append,
    );
    let mut edit = TextEdit::new(text.clone());
    edit.set_caret(text.len());
    s.composer = edit;
    s.autocomplete.last_text = s.composer.text.clone();
    s.autocomplete.last_focus = s.composer.focus;
    s.autocomplete.last_directory = None;
    if let Some(session_id) = s.open_session.clone() {
        s.composer_buffers.remove(&session_id);
    }
}

fn apply_restored_to_buffer(buffer: &mut ComposerBuffer, restored: RestoredPrompt, append: bool) {
    let mut text = if append {
        std::mem::take(&mut buffer.edit.text)
    } else {
        String::new()
    };
    apply_restored_prompt(
        &mut text,
        &mut buffer.mentions,
        &mut buffer.files,
        &mut buffer.comments,
        restored,
        append,
    );
    let mut edit = TextEdit::new(text.clone());
    edit.set_caret(text.len());
    buffer.edit = edit;
}

/// Replaces the active composer with a prompt payload from an inbox item or server message.
pub(crate) fn restore_prompt_payload(s: &mut State, payload: &Value) {
    let restored = parse_restored_prompt(payload);
    apply_restored_to_active(s, restored, false);
}

/// Puts a prompt payload back for `session_id`, whether that session is still showing or
/// stashed in its composer buffer. Appends after anything typed there in the meantime.
pub(crate) fn restore_prompt_payload_for_session(
    s: &mut State,
    session_id: &str,
    payload: &Value,
) {
    let restored = parse_restored_prompt(payload);
    if s.open_session.as_deref() == Some(session_id) {
        apply_restored_to_active(s, restored, true);
        return;
    }
    let mut buffer = s.composer_buffers.remove(session_id).unwrap_or_default();
    apply_restored_to_buffer(&mut buffer, restored, true);
    if buffer.is_empty() {
        s.composer_buffers.remove(session_id);
    } else {
        s.composer_buffers.insert(session_id.to_owned(), buffer);
    }
}

fn inbox_file_uri(file: &Value) -> Option<String> {
    if let Some(uri) = file.get("uri").and_then(Value::as_str)
        && !uri.is_empty()
    {
        return Some(uri.to_owned());
    }
    if let Some(source) = file.get("source") {
        match source.get("type").and_then(Value::as_str) {
            Some("uri") => {
                if let Some(uri) = source.get("uri").and_then(Value::as_str)
                    && !uri.is_empty()
                {
                    return Some(uri.to_owned());
                }
            }
            Some("inline") => return inbox_inline_uri(file),
            _ => {}
        }
    }
    inbox_inline_uri(file)
}

fn inbox_inline_uri(file: &Value) -> Option<String> {
    let data = file.get("data").and_then(Value::as_str)?;
    if data.is_empty() {
        return None;
    }
    let mime = file
        .get("mime")
        .and_then(Value::as_str)
        .unwrap_or("application/octet-stream");
    Some(format!("data:{mime};base64,{data}"))
}

fn uri_basename(uri: &str) -> Option<String> {
    let path = uri
        .split(['?', '#'])
        .next()
        .unwrap_or(uri)
        .trim_end_matches('/');
    let name = path.rsplit('/').next().unwrap_or("");
    (!name.is_empty()).then(|| name.to_owned())
}

fn file_is_image(file: &Value, uri: &str, name: &str) -> bool {
    if file
        .get("mime")
        .and_then(Value::as_str)
        .is_some_and(|mime| mime.starts_with("image/"))
    {
        return true;
    }
    if uri.starts_with("data:image/") {
        return true;
    }
    let lower = name.to_lowercase();
    [
        ".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp", ".svg", ".ico",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

fn parse_prompt_mention(value: &Value) -> Option<PromptMention> {
    let mention = value.get("mention")?;
    let start = mention.get("start")?.as_u64()? as usize;
    let end = mention.get("end")?.as_u64()? as usize;
    let text = mention.get("text")?.as_str()?.to_owned();
    Some(PromptMention { start, end, text })
}

// ---------------------------------------------------------------------------
// Permission prompts and forms
// ---------------------------------------------------------------------------

pub(crate) fn request_session_prompts(s: &mut State, session_id: &str) {
    s.request(Request::SessionPermissions { session: session_id.to_owned() });
    s.request(Request::SessionForms { session: session_id.to_owned() });
}

pub(crate) fn handle_permissions(s: &mut State, session_id: String, requests: Vec<PermissionRequest>) {
    if s.open_session.as_deref() == Some(session_id.as_str()) {
        s.features.permissions = requests;
    }
}

pub(crate) fn handle_forms(s: &mut State, session_id: String, forms: Vec<FormInfo>) {
    if s.open_session.as_deref() == Some(session_id.as_str()) {
        s.features.forms = forms;
        let ids: Vec<String> = s.features.forms.iter().map(|f| f.id.clone()).collect();
        s.features.form_drafts.retain(|id, _| ids.contains(id));
        for form in &s.features.forms {
            if !s.features.form_drafts.contains_key(&form.id) {
                let draft = build_form_draft(form);
                s.features.form_drafts.insert(form.id.clone(), draft);
            }
        }
    }
}

pub(crate) fn on_permission_asked(s: &mut State, event: &ServerEvent) -> bool {
    if let Ok(request) = serde_json::from_value::<PermissionRequest>(event.data.clone()) {
        if !s.features.permissions.iter().any(|p| p.id == request.id) {
            s.features.permissions.push(request);
        }
        return true;
    }
    false
}

pub(crate) fn on_permission_replied(s: &mut State, event: &ServerEvent) -> bool {
    let Some(id) = event.data.get("requestID").and_then(Value::as_str) else {
        return false;
    };
    let before = s.features.permissions.len();
    s.features.permissions.retain(|p| p.id != id);
    s.features.permissions.len() != before
}

pub(crate) fn on_form_created(s: &mut State, event: &ServerEvent) -> bool {
    let value = event.data.get("form").unwrap_or(&event.data);
    let Ok(form) = serde_json::from_value::<FormInfo>(value.clone()) else { return false; };
    if let Some(existing) = s.features.forms.iter_mut().find(|f| f.id == form.id) {
        *existing = form.clone();
    } else {
        s.features.forms.push(form.clone());
    }
    let draft = build_form_draft(&form);
    s.features.form_drafts.insert(form.id.clone(), draft);
    true
}

pub(crate) fn on_form_settled(s: &mut State, event: &ServerEvent) -> bool {
    let Some(id) = event.data.get("id").and_then(Value::as_str) else {
        return false;
    };
    let before = s.features.forms.len();
    s.features.forms.retain(|f| f.id != id);
    s.features.form_drafts.remove(id);
    s.features.forms.len() != before
}

pub(crate) fn on_permission_payload(s: &mut State, session_id: &str, request_id: &str) -> bool {
    if s.open_session.as_deref() == Some(session_id) {
        s.features.permissions.retain(|p| p.id != request_id);
    }
    true
}

pub(crate) fn on_form_payload(s: &mut State, session_id: &str, form_id: &str) -> bool {
    if s.open_session.as_deref() == Some(session_id) {
        s.features.forms.retain(|f| f.id != form_id);
        s.features.form_drafts.remove(form_id);
    }
    true
}

fn build_form_draft(form: &FormInfo) -> FormDraft {
    let mut draft = FormDraft::default();
    for field in &form.fields {
        match field.kind.as_str() {
            "boolean" => {
                draft
                    .bools
                    .insert(field.key.clone(), field.default.as_bool());
            }
            "multiselect" => {
                let selected = field
                    .default
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                draft.selections.insert(field.key.clone(), selected);
                if field.custom.unwrap_or(false) {
                    draft
                        .custom
                        .insert(field.key.clone(), TextEdit::new(String::new()));
                }
            }
            "number" | "integer" => {
                let default = field
                    .default
                    .as_f64()
                    .map(|n| n.to_string())
                    .unwrap_or_default();
                draft.texts.insert(field.key.clone(), TextEdit::new(default));
            }
            _ => {
                let default = match &field.default {
                    Value::String(text) => text.clone(),
                    Value::Null => String::new(),
                    other => other.to_string(),
                };
                draft.texts.insert(field.key.clone(), TextEdit::new(default));
            }
        }
    }
    draft
}

pub(crate) fn prompt_cards(s: &State, l: Look, session_id: &str, width: f32) -> Option<El> {
    let permissions: Vec<&PermissionRequest> = s
        .features
        .permissions
        .iter()
        .filter(|p| p.session_id == session_id)
        .collect();
    let forms: Vec<&FormInfo> = s
        .features
        .forms
        .iter()
        .filter(|f| f.session_id == session_id)
        .collect();
    if permissions.is_empty() && forms.is_empty() {
        return None;
    }
    let t = l.theme.t;
    let mut cards = col()
        .key("prompt-cards")
        .w(width)
        .min_w(0.0)
        .padding(12.0)
        .gap(8.0)
        .fill(t.card);
    let permission_total = permissions.len();
    if let Some(request) = permissions.first() {
        cards = cards.child(permission_card(s, request, l, 1, permission_total));
    }
    for form in forms {
        cards = cards.child(form_card(s, form, l));
    }
    Some(cards)
}

fn permission_title(request: &PermissionRequest) -> String {
    match request.action.trim() {
        "shell" | "bash" => {
            if request.resources.len() > 1 {
                "Run shell commands".to_owned()
            } else {
                "Run a shell command".to_owned()
            }
        }
        "read" => "Read files".to_owned(),
        "edit" => "Edit files".to_owned(),
        "glob" => "Find files by pattern".to_owned(),
        "grep" => "Search file contents".to_owned(),
        "list" => "List directory contents".to_owned(),
        "task" | "subagent" => "Run a subagent".to_owned(),
        "skill" => "Load a skill".to_owned(),
        "lsp" => "Query the language server".to_owned(),
        "todowrite" => "Update the todo list".to_owned(),
        "webfetch" => "Fetch a URL".to_owned(),
        "websearch" => "Search the web".to_owned(),
        "external_directory" => "Access files outside the project".to_owned(),
        "doom_loop" => "Repeat an action in a loop".to_owned(),
        "question" => "Ask a question".to_owned(),
        other if other.is_empty() => "Tool permission".to_owned(),
        other => format!("Allow tool {other}"),
    }
}

fn permission_card(
    s: &State,
    request: &PermissionRequest,
    l: Look,
    position: usize,
    total: usize,
) -> El {
    let t = l.theme.t;
    let expanded = s.features.expanded_permissions.contains(&request.id);
    let mut card = col()
        .key(format!("permission-{}", request.id))
        .w_full()
        .min_w(0.0)
        .padding(10.0)
        .gap(6.0)
        .radius(8.0)
        .fill(warning_color(l.theme.dark).alpha(0.12))
        .border(1.0, warning_color(l.theme.dark).alpha(0.4));
    card = card.child(
        row()
            .w_full()
            .min_w(0.0)
            .gap(8.0)
            .center_y()
            .child(icon(&ICON_CLOCK, 14.0).color(warning_color(l.theme.dark)))
            .child(
                text(permission_title(request))
                    .key(format!("permission-title-{}", request.id))
                    .font(l.styles.ui_body)
                    .color(t.text)
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap_anywhere(),
            ),
    );
    if total > 1 {
        card = card.child(
            text(format!("{position} of {total}"))
                .key(format!("permission-queue-count-{}", request.id))
                .font(l.styles.ui_label)
                .color(t.text_secondary),
        );
    }
    if let Some(message) = &request.message
        && !message.trim().is_empty()
    {
        card = card.child(
            text(message.clone())
                .font(l.styles.ui_label)
                .color(t.text_secondary)
                .wrap_anywhere()
                .w_full()
                .min_w(0.0),
        );
    }
    if !request.resources.is_empty() {
        let resources = request.resources.join("\n");
        card = card.child(
            text(resources)
                .key(format!("permission-resources-{}", request.id))
                .font(l.styles.conversation_mono)
                .color(t.text)
                .selectable(true)
                .selection_color(selection_highlight(l))
                .wrap_anywhere()
                .w_full()
                .min_w(0.0),
        );
    }
    if !request.save.is_empty() {
        card = card.child(
            text(format!("Always allows: {}", request.save.join(", ")))
                .font(l.styles.ui_label)
                .color(t.text_secondary)
                .wrap_anywhere(),
        );
    }
    let has_metadata = !request.metadata.is_null() || !request.source.is_null();
    if has_metadata {
        let toggle_id = request.id.clone();
        card = card.child(
            el().key(format!("permission-details-toggle-{}", request.id))
                .role("button")
                .label("Toggle permission details")
                .min_h(24.0)
                .px(6.0)
                .center()
                .radius(4.0)
                .hover(t.hover)
                .focusable(true)
                .child(
                    text(if expanded { "Hide details" } else { "Show details" })
                        .font(l.styles.ui_label)
                        .color(l.theme.accent),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    if !s.features.expanded_permissions.remove(&toggle_id) {
                        s.features.expanded_permissions.insert(toggle_id.clone());
                    }
                }),
        );
        if expanded {
            let details = permission_details_text(request);
            card = card.child(
                text(details)
                    .key(format!("permission-details-{}", request.id))
                    .font(l.styles.conversation_mono)
                    .color(t.text)
                    .selectable(true)
                    .selection_color(selection_highlight(l))
                    .wrap_anywhere()
                    .w_full()
                    .min_w(0.0)
                    .padding(8.0)
                    .radius(4.0)
                    .fill(t.bg),
            );
        }
    }
    let session = request.session_id.clone();
    let id = request.id.clone();
    let can_save = !request.save.is_empty();
    let mut buttons = row().w_full().min_w(0.0).gap(6.0).justify_end();
    let mut decisions: Vec<(&str, &str)> = vec![("Reject", "reject"), ("Allow once", "once")];
    if can_save {
        decisions.push(("Allow always", "always"));
    }
    for (label, decision) in decisions {
        let session2 = session.clone();
        let id2 = id.clone();
        let key = format!("permission-{}-{}", decision, id);
        let accent = if can_save {
            decision == "always"
        } else {
            decision == "once"
        };
        buttons = buttons.child(
            el().key(key)
                .role("button")
                .label(label.to_owned())
                .min_h(28.0)
                .px(10.0)
                .center()
                .radius(6.0)
                .fill(if accent { l.theme.accent } else { t.hover })
                .hover(t.press)
                .focusable(true)
                .child(text(label).font(l.styles.ui_label).color(if accent { t.bg } else { t.text }))
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.enqueue(Request::ReplyPermission {
                        session: session2.clone(),
                        request: id2.clone(),
                        decision: decision.to_owned(),
                        message: None,
                    });
                }),
        );
    }
    card.child(buttons)
}

fn permission_details_text(request: &PermissionRequest) -> String {
    let mut lines = Vec::new();
    if let Some(script) = permission_script(&request.metadata) {
        lines.push(script);
    }
    if !request.metadata.is_null() && !request.metadata.as_object().is_some_and(|map| map.is_empty()) {
        let pretty = serde_json::to_string_pretty(&request.metadata)
            .unwrap_or_else(|_| request.metadata.to_string());
        if lines.first().is_none_or(|first| first != &pretty) {
            lines.push(pretty);
        }
    }
    if !request.source.is_null() {
        let source = &request.source;
        let kind = source.get("type").and_then(Value::as_str).unwrap_or("unknown");
        let mut line = format!("Source: {kind}");
        if let Some(id) = source.get("id").and_then(Value::as_str) {
            line.push_str(&format!(" call {id}"));
        }
        if let Some(message) = source.get("messageID").and_then(Value::as_str) {
            line.push_str(&format!(" in message {message}"));
        }
        lines.push(line);
    }
    lines.join("\n\n")
}

fn permission_script(metadata: &Value) -> Option<String> {
    for key in ["command", "script", "code"] {
        if let Some(value) = metadata.get(key).and_then(Value::as_str)
            && !value.trim().is_empty()
        {
            return Some(format!("$ {value}"));
        }
    }
    if let Some(input) = metadata.get("input") {
        if let Some(text) = input.as_str()
            && !text.trim().is_empty()
        {
            return Some(text.to_owned());
        }
        for key in ["command", "script", "code"] {
            if let Some(value) = input.get(key).and_then(Value::as_str)
                && !value.trim().is_empty()
            {
                return Some(format!("$ {value}"));
            }
        }
    }
    None
}

fn field_visible(field: &FormField, draft: &FormDraft) -> bool {
    if field.hidden.unwrap_or(false) {
        return false;
    }
    field.when.iter().all(|when| {
        let current: Value = if let Some(text) = draft.texts.get(&when.key) {
            Value::String(text.text.clone())
        } else if let Some(b) = draft.bools.get(&when.key).copied().flatten() {
            Value::Bool(b)
        } else if let Some(sel) = draft.selections.get(&when.key) {
            Value::Array(sel.iter().cloned().map(Value::String).collect())
        } else {
            Value::Null
        };
        let eq = match (&current, &when.value) {
            (Value::String(a), Value::String(b)) => a == b,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
            _ => current == when.value,
        };
        if when.op == "neq" { !eq } else { eq }
    })
}

fn form_card(s: &State, form: &FormInfo, l: Look) -> El {
    let t = l.theme.t;
    let draft = s.features.form_drafts.get(&form.id);
    let mut card = col()
        .key(format!("form-{}", form.id))
        .w_full()
        .min_w(0.0)
        .padding(10.0)
        .gap(8.0)
        .radius(8.0)
        .fill(l.theme.accent.alpha(0.10))
        .border(1.0, l.theme.accent.alpha(0.4));
    let mut header = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(icon(&ICON_BOT, 14.0).color(l.theme.accent))
        .child(
            text(form.title.clone())
                .font(l.styles.ui_body)
                .color(t.text)
                .grow(1.0)
                .min_w(0.0)
                .wrap_anywhere(),
        );
    let Some(draft) = draft else {
        card = card.child(header);
        return card.child(text("Loading form…").font(l.styles.ui_label).color(t.text_secondary));
    };
    let visible: Vec<&FormField> = form
        .fields
        .iter()
        .filter(|field| field_visible(field, draft))
        .collect();
    let current = if visible.is_empty() {
        0
    } else {
        draft.index.min(visible.len() - 1)
    };
    if !visible.is_empty() {
        header = header.child(
            text(format!("{} of {}", current + 1, visible.len()))
                .font(l.styles.ui_label)
                .color(t.text_secondary),
        );
    }
    card = card.child(header);
    let session = form.session_id.clone();
    let form_id = form.id.clone();
    if visible.is_empty() {
        card = card.child(
            text("No fields to answer")
                .font(l.styles.ui_label)
                .color(t.text_secondary),
        );
        let cancel_session = session.clone();
        let cancel_form = form_id.clone();
        return card.child(
            el().key(format!("form-cancel-{}", form.id))
                .role("button")
                .label("Cancel form")
                .min_h(28.0)
                .px(10.0)
                .center()
                .radius(6.0)
                .fill(t.hover)
                .focusable(true)
                .child(text("Cancel").font(l.styles.ui_label).color(t.text))
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.enqueue(Request::CancelForm {
                        session: cancel_session.clone(),
                        form: cancel_form.clone(),
                    });
                }),
        );
    }
    let field = visible[current];
    let label = form_field_label(field);
    let single_required = visible.len() == 1 && field.kind != "external";
    let required = field.required.unwrap_or(false) || single_required;
    card = card.child(
        text(if required { format!("{label} *") } else { label.clone() })
            .font(l.styles.ui_label)
            .color(t.text)
            .w_full()
            .min_w(0.0),
    );
    if let Some(description) = &field.description
        && !description.trim().is_empty()
    {
        card = card.child(
            text(description.clone())
                .font(l.styles.ui_label)
                .color(t.text_secondary)
                .wrap_anywhere(),
        );
    }
    match field.kind.as_str() {
        "boolean" => {
            let selected = draft.bools.get(&field.key).copied().flatten();
            let mut opts = row().w_full().min_w(0.0).gap(4.0);
            for (choice_label, choice) in [("Yes", true), ("No", false)] {
                let active = selected == Some(choice);
                let key = field.key.clone();
                let bool_form_id = form.id.clone();
                let field_label = label.clone();
                opts = opts.child(
                    el().key(format!(
                        "form-bool-{}-{}-{}",
                        form.id, field.key, choice_label
                    ))
                    .role("button")
                    .label(format!(
                        "{field_label}: {choice_label}{}",
                        if active { " (selected)" } else { "" }
                    ))
                    .min_h(28.0)
                    .px(10.0)
                    .center()
                    .radius(6.0)
                    .fill(if active { l.theme.accent } else { t.hover })
                    .focusable(true)
                    .child(
                        text(choice_label)
                            .font(l.styles.ui_label)
                            .color(if active { t.bg } else { t.text }),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        if let Some(draft) = s.features.form_drafts.get_mut(&bool_form_id) {
                            let next = if active && !required { None } else { Some(choice) };
                            draft.bools.insert(key.clone(), next);
                        }
                    }),
                );
            }
            card = card.child(opts);
        }
        "multiselect" => {
            let selected = draft.selections.get(&field.key).cloned().unwrap_or_default();
            let mut opts = row().w_full().min_w(0.0).gap(4.0);
            for option in &field.options {
                let active = selected.contains(&option.value);
                let form_id = form.id.clone();
                let key = field.key.clone();
                let value = option.value.clone();
                opts = opts.child(
                    el().key(format!("form-opt-{}-{}-{}", form.id, field.key, option.value))
                        .role("button")
                        .label(format!("{} {}", if active { "✓" } else { " " }, option.label))
                        .min_h(26.0)
                        .px(8.0)
                        .center()
                        .radius(5.0)
                        .fill(if active { l.theme.accent } else { t.hover })
                        .focusable(true)
                        .child(
                            text(option.label.clone())
                                .font(l.styles.ui_label)
                                .color(if active { t.bg } else { t.text }),
                        )
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            if let Some(draft) = s.features.form_drafts.get_mut(&form_id) {
                                let list = draft.selections.entry(key.clone()).or_default();
                                if let Some(index) = list.iter().position(|v| v == &value) {
                                    list.remove(index);
                                } else {
                                    list.push(value.clone());
                                }
                            }
                        }),
                );
            }
            card = card.child(opts);
            if field.custom.unwrap_or(false)
                && let Some(edit) = draft.custom.get(&field.key)
            {
                let form_id = form.id.clone();
                let key = field.key.clone();
                card = card.child(
                    rune::text_input(edit, l.styles.ui_body)
                        .key(format!("form-custom-{}-{}", form.id, field.key))
                        .label(format!("{label} custom answer"))
                        .placeholder("Custom answer", t.text_secondary)
                        .color(t.text)
                        .w_full()
                        .min_w(0.0)
                        .min_h(32.0)
                        .padding(8.0)
                        .radius(6.0)
                        .fill(t.bg)
                        .border(1.0, t.card_border)
                        .on_edit(move |s: &mut State| form_custom_mut(s, &form_id, &key)),
                );
            }
        }
        "external" => {
            if let Some(url) = &field.url {
                let open_url = url.clone();
                card = card.child(
                    el().key(format!("form-external-{}-{}", form.id, field.key))
                        .role("button")
                        .label(format!("Open {url}"))
                        .min_h(28.0)
                        .px(10.0)
                        .center()
                        .radius(6.0)
                        .fill(l.theme.accent)
                        .focusable(true)
                        .child(text("Open external").font(l.styles.ui_label).color(t.bg))
                        .on_press(move |_s: &mut State, tx: &mut Tx| {
                            let _ = tx.open_url(&open_url);
                        }),
                );
                card = card.child(
                    text(url.clone())
                        .font(l.styles.conversation_mono)
                        .color(l.theme.accent)
                        .selectable(true)
                        .selection_color(selection_highlight(l))
                        .wrap_anywhere(),
                );
            }
        }
        _ => {
            if !field.options.is_empty() {
                let mut opts = row().w_full().min_w(0.0).gap(4.0);
                let current_value = draft
                    .texts
                    .get(&field.key)
                    .map(|e| e.text.clone())
                    .unwrap_or_default();
                for option in &field.options {
                    let active = current_value == option.value;
                    let form_id = form.id.clone();
                    let key = field.key.clone();
                    let value = option.value.clone();
                    opts = opts.child(
                        el().key(format!("form-opt-{}-{}-{}", form.id, field.key, option.value))
                            .role("button")
                            .label(option.label.clone())
                            .min_h(26.0)
                            .px(8.0)
                            .center()
                            .radius(5.0)
                            .fill(if active { l.theme.accent } else { t.hover })
                            .focusable(true)
                            .child(
                                text(option.label.clone())
                                    .font(l.styles.ui_label)
                                    .color(if active { t.bg } else { t.text }),
                            )
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                if let Some(draft) = s.features.form_drafts.get_mut(&form_id) {
                                    draft.texts.insert(key.clone(), TextEdit::new(value.clone()));
                                }
                            }),
                    );
                }
                card = card.child(opts);
            }
            if (field.options.is_empty() || field.custom.unwrap_or(false))
                && let Some(edit) = draft.texts.get(&field.key)
            {
                let form_id = form.id.clone();
                let key = field.key.clone();
                let placeholder = field.placeholder.clone().unwrap_or_default();
                card = card.child(
                    rune::text_input(edit, l.styles.ui_body)
                        .key(format!("form-input-{}-{}", form.id, field.key))
                        .label(label)
                        .placeholder(placeholder, t.text_secondary)
                        .color(t.text)
                        .w_full()
                        .min_w(0.0)
                        .min_h(32.0)
                        .padding(8.0)
                        .radius(6.0)
                        .fill(t.bg)
                        .border(1.0, t.card_border)
                        .on_edit(move |s: &mut State| form_text_mut(s, &form_id, &key)),
                );
            }
        }
    }
    if let Some(error) = &draft.error {
        card = card.child(
            text(error.clone())
                .font(l.styles.ui_label)
                .color(error_color(l.theme.dark))
                .wrap_anywhere(),
        );
    }
    let cancel_session = session.clone();
    let cancel_form = form_id.clone();
    let mut buttons = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .justify_end()
        .child(
            el().key(format!("form-cancel-{}", form.id))
                .role("button")
                .label("Cancel form")
                .min_h(28.0)
                .px(10.0)
                .center()
                .radius(6.0)
                .fill(t.hover)
                .focusable(true)
                .child(text("Cancel").font(l.styles.ui_label).color(t.text))
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.enqueue(Request::CancelForm {
                        session: cancel_session.clone(),
                        form: cancel_form.clone(),
                    });
                }),
        );
    if current > 0 {
        let back_form = form_id.clone();
        buttons = buttons.child(
            el().key(format!("form-back-{}", form.id))
                .role("button")
                .label("Previous field")
                .min_h(28.0)
                .px(10.0)
                .center()
                .radius(6.0)
                .fill(t.hover)
                .focusable(true)
                .child(text("Back").font(l.styles.ui_label).color(t.text))
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    if let Some(draft) = s.features.form_drafts.get_mut(&back_form) {
                        draft.index = draft.index.saturating_sub(1);
                    }
                }),
        );
    }
    let has_next = current + 1 < visible.len();
    let submit_session = session.clone();
    let submit_form_id = form_id.clone();
    let next_form = form_id.clone();
    buttons = buttons.child(
        el().key(format!("form-submit-{}", form.id))
            .role("button")
            .label(if has_next { "Next field" } else { "Send answer" })
            .min_h(28.0)
            .px(10.0)
            .center()
            .radius(6.0)
            .fill(l.theme.accent)
            .hover(t.press)
            .focusable(true)
            .child(
                text(if has_next { "Next" } else { "Send answer" })
                    .font(l.styles.ui_label)
                    .color(t.bg),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                if has_next {
                    if let Some(draft) = s.features.form_drafts.get_mut(&next_form) {
                        draft.index = draft.index.saturating_add(1);
                    }
                } else {
                    submit_form(s, &submit_session, &submit_form_id);
                }
            }),
    );
    card.child(buttons)
}

fn form_field_label(field: &FormField) -> String {
    field
        .title
        .clone()
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| field.key.clone())
}

fn number_bound(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => match text.as_str() {
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            _ => None,
        },
        _ => None,
    }
}

fn check_number_bounds(field: &FormField, label: &str, value: f64) -> Result<(), String> {
    if !value.is_finite() {
        return Err(format!("{label} must be a finite number"));
    }
    if let Some(minimum) = field.minimum.as_ref().and_then(number_bound)
        && value < minimum
    {
        return Err(format!("{label} must be at least {minimum}"));
    }
    if let Some(maximum) = field.maximum.as_ref().and_then(number_bound)
        && value > maximum
    {
        return Err(format!("{label} must be at most {maximum}"));
    }
    Ok(())
}

fn validate_string_field(field: &FormField, label: &str, text: &str) -> Result<(), String> {
    let length = text.chars().count();
    if let Some(minimum) = field.min_length
        && length < minimum
    {
        return Err(format!("{label} must be at least {minimum} characters"));
    }
    if let Some(maximum) = field.max_length
        && length > maximum
    {
        return Err(format!("{label} must be at most {maximum} characters"));
    }
    if let Some(pattern) = &field.pattern
        && let Ok(regex) = regex::Regex::new(pattern)
        && !regex.is_match(text)
    {
        return Err(format!("{label} does not match the required pattern"));
    }
    let trimmed = text.trim();
    match field.format.as_deref() {
        Some("email") => {
            let valid = trimmed
                .split_once('@')
                .is_some_and(|(local, domain)| {
                    !local.is_empty()
                        && !domain.is_empty()
                        && !domain.contains('@')
                        && !trimmed.chars().any(char::is_whitespace)
                });
            if !valid {
                return Err(format!("{label} must be an email address"));
            }
        }
        Some("uri") => {
            let valid = trimmed
                .split_once(':')
                .is_some_and(|(scheme, rest)| {
                    !rest.is_empty()
                        && !scheme.is_empty()
                        && scheme
                            .chars()
                            .next()
                            .is_some_and(|ch| ch.is_ascii_alphabetic())
                        && scheme
                            .chars()
                            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
                });
            if !valid {
                return Err(format!("{label} must be a URI"));
            }
        }
        Some("date") => {
            if !valid_date(trimmed) {
                return Err(format!("{label} must be a date (YYYY-MM-DD)"));
            }
        }
        Some("date-time") => {
            let valid = trimmed
                .split_once(['T', 't', ' '])
                .is_some_and(|(date, time)| {
                    valid_date(date)
                        && time.split(['Z', 'z']).next().is_some_and(|clock| {
                            clock
                                .split(['+', '-'])
                                .next()
                                .is_some_and(|hms| {
                                    let mut parts = hms.split(':');
                                    let hour = parts.next().and_then(|v| v.parse::<u32>().ok());
                                    let minute = parts.next().and_then(|v| v.parse::<u32>().ok());
                                    let second = parts
                                        .next()
                                        .map(|v| {
                                            v.split('.').next().and_then(|s| s.parse::<f64>().ok())
                                        })
                                        .unwrap_or(Some(0.0));
                                    hour.is_some_and(|h| h < 24)
                                        && minute.is_some_and(|m| m < 60)
                                        && second.is_some_and(|s| (0.0..60.0).contains(&s))
                                })
                        })
                });
            if !valid {
                return Err(format!("{label} must be a date-time"));
            }
        }
        _ => {}
    }
    Ok(())
}

fn valid_date(text: &str) -> bool {
    let mut parts = text.split('-');
    let (Some(year), Some(month), Some(day), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let (Ok(year), Ok(month), Ok(day)) = (
        year.parse::<u32>(),
        month.parse::<u32>(),
        day.parse::<u32>(),
    ) else {
        return false;
    };
    if year == 0 || !(1..=12).contains(&month) || day == 0 {
        return false;
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => 0,
    };
    day <= days
}

pub(crate) fn build_form_answer(
    form: &FormInfo,
    draft: &FormDraft,
) -> Result<serde_json::Map<String, Value>, String> {
    let mut answer = serde_json::Map::new();
    let visible_answerable = form
        .fields
        .iter()
        .filter(|field| field_visible(field, draft) && field.kind != "external")
        .count();
    let single_required = visible_answerable == 1;
    for field in &form.fields {
        if !field_visible(field, draft) {
            continue;
        }
        let label = form_field_label(field);
        let required = field.required.unwrap_or(false)
            || (single_required && field.kind != "external");
        match field.kind.as_str() {
            "boolean" => match draft.bools.get(&field.key).copied().flatten() {
                Some(value) => {
                    answer.insert(field.key.clone(), Value::Bool(value));
                }
                None if required => return Err(format!("{label} is required")),
                None => {}
            },
            "multiselect" => {
                let mut list = draft.selections.get(&field.key).cloned().unwrap_or_default();
                if let Some(custom) = draft
                    .custom
                    .get(&field.key)
                    .map(|edit| edit.text.trim().to_owned())
                    .filter(|text| !text.is_empty())
                    && !list.iter().any(|value| value == &custom)
                {
                    list.push(custom);
                }
                if list.is_empty() {
                    if required {
                        return Err(format!("{label} is required"));
                    }
                    continue;
                }
                if let Some(minimum) = field.min_items
                    && list.len() < minimum
                {
                    return Err(format!("{label} needs at least {minimum} selections"));
                }
                if let Some(maximum) = field.max_items
                    && list.len() > maximum
                {
                    return Err(format!("{label} allows at most {maximum} selections"));
                }
                answer.insert(
                    field.key.clone(),
                    Value::Array(list.into_iter().map(Value::String).collect()),
                );
            }
            "number" => {
                let text = draft
                    .texts
                    .get(&field.key)
                    .map(|edit| edit.text.trim().to_owned())
                    .unwrap_or_default();
                if text.is_empty() {
                    if required {
                        return Err(format!("{label} is required"));
                    }
                    continue;
                }
                let number = text
                    .parse::<f64>()
                    .map_err(|_| format!("{label} must be a number"))?;
                check_number_bounds(field, &label, number)?;
                answer.insert(field.key.clone(), serde_json::json!(number));
            }
            "integer" => {
                let text = draft
                    .texts
                    .get(&field.key)
                    .map(|edit| edit.text.trim().to_owned())
                    .unwrap_or_default();
                if text.is_empty() {
                    if required {
                        return Err(format!("{label} is required"));
                    }
                    continue;
                }
                let number = text
                    .parse::<i64>()
                    .map_err(|_| format!("{label} must be an integer"))?;
                check_number_bounds(field, &label, number as f64)?;
                answer.insert(field.key.clone(), serde_json::json!(number));
            }
            "external" => {}
            _ => {
                let text = draft
                    .texts
                    .get(&field.key)
                    .map(|edit| edit.text.clone())
                    .unwrap_or_default();
                if text.trim().is_empty() {
                    if required {
                        return Err(format!("{label} is required"));
                    }
                    continue;
                }
                validate_string_field(field, &label, &text)?;
                answer.insert(field.key.clone(), Value::String(text));
            }
        }
    }
    Ok(answer)
}

fn submit_form(s: &mut State, session_id: &str, form_id: &str) {
    let Some(form) = s.features.forms.iter().find(|f| f.id == form_id).cloned() else {
        return;
    };
    let Some(draft) = s.features.form_drafts.get(form_id).cloned() else {
        return;
    };
    match build_form_answer(&form, &draft) {
        Ok(answer) => {
            if let Some(draft) = s.features.form_drafts.get_mut(form_id) {
                draft.error = None;
            }
            s.enqueue(Request::ReplyForm {
                session: session_id.to_owned(),
                form: form_id.to_owned(),
                answer: Value::Object(answer),
            });
        }
        Err(message) => set_form_error(s, form_id, message),
    }
}

fn form_text_mut<'a>(s: &'a mut State, form_id: &str, key: &str) -> &'a mut TextEdit {
    s.features
        .form_drafts
        .get_mut(form_id)
        .unwrap()
        .texts
        .get_mut(key)
        .unwrap()
}

fn form_custom_mut<'a>(s: &'a mut State, form_id: &str, key: &str) -> &'a mut TextEdit {
    s.features
        .form_drafts
        .get_mut(form_id)
        .unwrap()
        .custom
        .entry(key.to_owned())
        .or_default()
}

fn set_form_error(s: &mut State, form_id: &str, message: String) {
    if let Some(draft) = s.features.form_drafts.get_mut(form_id) {
        draft.error = Some(message);
    }
}

// ---------------------------------------------------------------------------
// Session lifecycle integration
// ---------------------------------------------------------------------------

pub(crate) fn on_session_opened(s: &mut State, session_id: &str, directory: Option<String>) {
    let draft = tabs::pending_draft(s);
    tabs::record_opened(s, session_id, draft, directory.clone());
    s.features.inbox.clear();
    s.features.inbox_loading = true;
    s.features.permissions.clear();
    s.features.forms.clear();
    s.features.form_drafts.clear();
    if s.features.side_panel == SidePanel::Files {
        s.features.files.open = true;
    }
    if s.features.side_panel == SidePanel::Review {
        s.features.review.open = true;
    }
    if let Some(directory) = directory {
        if s.features.files.directory.as_deref() != Some(directory.as_str()) {
            s.features.files.directory = Some(directory.clone());
            s.features.files.entries.clear();
            s.features.files.expanded.clear();
            s.features.files.selected = None;
            s.features.files.file = None;
            s.features.files.loading.clear();
        }
        if s.features.files.open {
            files::request_directory(s, &directory, "");
        }
        if s.features.review.directory.as_deref() != Some(directory.as_str()) {
            s.features.review.directory = Some(directory.clone());
            s.features.review.files.clear();
            s.features.review.selected = None;
            s.features.review.active_line = None;
            s.features.review.comments.clear();
        }
    }
    if s.features.review.open {
        review::refresh(s);
    }
}

pub(crate) fn open_files_panel(s: &mut State) {
    files::open_files_panel(s, None);
}

pub(crate) fn open_review_panel(s: &mut State) {
    review::open_review_panel(s);
}

pub(crate) fn on_session_prompt_sent(s: &mut State) {
    tabs::mark_active_not_draft(s);
    s.features.inbox_edit = None;
    s.features.review.comments.clear();
    if s.features.composer_delivery == InboxDelivery::Queue {
        s.features.composer_delivery = InboxDelivery::Steer;
    }
}

pub(crate) fn delivery_chip(s: &State, l: Look, compact: bool) -> El {
    let queued = s.features.composer_delivery == InboxDelivery::Queue;
    let t = l.theme.t;
    let label = if queued { "Queue next" } else { "Steer" };
    let detail = if queued {
        "Prompt waits in the queue"
    } else {
        "Prompt is delivered immediately"
    };
    el().key("composer-delivery")
        .role("button")
        .label(format!("Prompt delivery: {detail}"))
        .min_h(if compact { 24.0 } else { 28.0 })
        .px(if compact { 6.0 } else { 8.0 })
        .center()
        .radius(6.0)
        .fill(if queued {
            l.theme.accent.alpha(0.18)
        } else {
            t.control_track
        })
        .border(
            1.0,
            if queued { l.theme.accent } else { t.card_border },
        )
        .hover(t.hover)
        .focusable(true)
        .child(
            text(label)
                .font(l.styles.ui_label)
                .color(if queued { l.theme.accent } else { t.text_secondary }),
        )
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.features.composer_delivery = match s.features.composer_delivery {
                InboxDelivery::Steer => InboxDelivery::Queue,
                InboxDelivery::Queue => InboxDelivery::Steer,
            };
        })
}
