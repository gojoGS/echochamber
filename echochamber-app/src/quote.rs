//! Prompt quotes, file comments and note comments: composer chips, prompt metadata and sent cards.

use rune::TextEdit;
use serde_json::{Map, Value};

/// Longest quoted selection kept, matching Desktop's quote clamp.
pub(crate) const MAX_LEN: usize = 20_000;

#[derive(Clone, Debug)]
pub(crate) enum PendingKind {
    Quote {
        text: String,
        source: Option<Value>,
    },
    File {
        path: String,
        lines: Option<(u32, u32)>,
        side: Option<String>,
        end_side: Option<String>,
        preview: Option<String>,
        origin: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct PendingComment {
    pub kind: PendingKind,
    pub comment: TextEdit,
}

impl PendingComment {
    pub fn quote(text: impl Into<String>, source: Option<Value>) -> Self {
        Self {
            kind: PendingKind::Quote {
                text: text.into(),
                source,
            },
            comment: TextEdit::default(),
        }
    }

    pub fn file(
        path: impl Into<String>,
        line: u32,
        side: Option<String>,
        comment: impl Into<String>,
    ) -> Self {
        Self {
            kind: PendingKind::File {
                path: path.into(),
                lines: Some((line, line)),
                side,
                end_side: None,
                preview: None,
                origin: Some("review".to_owned()),
            },
            comment: TextEdit::new(comment),
        }
    }

    pub fn is_quote(&self) -> bool {
        matches!(self.kind, PendingKind::Quote { .. })
    }

    pub fn comment_text(&self) -> String {
        self.comment.text.trim().to_owned()
    }

    pub fn json(&self) -> Value {
        match &self.kind {
            PendingKind::Quote { text, source } => {
                let mut map = Map::new();
                map.insert("type".into(), Value::String("quote".into()));
                map.insert("text".into(), Value::String(text.clone()));
                let comment = self.comment_text();
                if !comment.is_empty() {
                    map.insert("comment".into(), Value::String(comment));
                }
                if let Some(source) = source {
                    map.insert("source".into(), source.clone());
                }
                Value::Object(map)
            }
            PendingKind::File {
                path,
                lines,
                side,
                end_side,
                preview,
                origin,
            } => {
                let mut map = Map::new();
                map.insert("path".into(), Value::String(path.clone()));
                if let Some((start, end)) = lines {
                    let mut selection = Map::new();
                    selection.insert("startLine".into(), Value::from(*start));
                    selection.insert("endLine".into(), Value::from(*end));
                    selection.insert("startChar".into(), Value::from(0));
                    selection.insert("endChar".into(), Value::from(0));
                    if let Some(side) = side {
                        selection.insert("side".into(), Value::String(side.clone()));
                    }
                    if let Some(end_side) = end_side {
                        selection.insert("endSide".into(), Value::String(end_side.clone()));
                    }
                    map.insert("selection".into(), Value::Object(selection));
                }
                map.insert("comment".into(), Value::String(self.comment_text()));
                if let Some(preview) = preview {
                    map.insert("preview".into(), Value::String(preview.clone()));
                }
                if let Some(origin) = origin {
                    map.insert("origin".into(), Value::String(origin.clone()));
                }
                Value::Object(map)
            }
        }
    }

    pub fn prompt_text(&self) -> String {
        match &self.kind {
            PendingKind::Quote { text, source } => {
                let subject = source
                    .as_ref()
                    .and_then(|source| source.get("subject"))
                    .and_then(Value::as_str);
                let mut out = String::new();
                if let Some(subject) = subject {
                    out.push_str("From ");
                    out.push_str(subject);
                    out.push_str(":\n");
                }
                for (index, line) in text.split('\n').enumerate() {
                    if index > 0 {
                        out.push('\n');
                    }
                    if line.is_empty() {
                        out.push('>');
                    } else {
                        out.push_str("> ");
                        out.push_str(line);
                    }
                }
                let comment = self.comment_text();
                if !comment.is_empty() {
                    out.push_str("\n\n");
                    out.push_str(&comment);
                }
                out
            }
            PendingKind::File {
                path,
                lines,
                side,
                end_side: _,
                preview: _,
                origin: _,
            } => {
                let mut out = String::from("The user made the following comment regarding ");
                match lines {
                    None => {
                        out.push_str("this file");
                    }
                    Some((a, b)) => {
                        let (a, b) = if a <= b { (*a, *b) } else { (*b, *a) };
                        if a == b {
                            out.push_str(&format!("line {a}"));
                        } else {
                            out.push_str(&format!("lines {a} through {b}"));
                        }
                        if let Some(side) = side {
                            out.push_str(if side == "old" { " (old)" } else { " (new)" });
                        }
                    }
                }
                out.push_str(" in ");
                out.push_str(path);
                let comment = self.comment_text();
                if !comment.is_empty() {
                    out.push_str(": ");
                    out.push_str(&comment);
                }
                out
            }
        }
    }
}

/// A prompt's model-facing text: quote blocks lead like an email reply, then the typed body and
/// any file/note comments.
pub(crate) fn model_text(body: &str, comments: &[PendingComment]) -> String {
    let mut out = String::new();
    let mut has_block = false;
    for comment in comments.iter().filter(|comment| comment.is_quote()) {
        if has_block {
            out.push_str("\n\n");
        }
        out.push_str(&comment.prompt_text());
        has_block = true;
    }
    let has_rest = comments.iter().any(|comment| !comment.is_quote());
    if !body.is_empty() || has_rest {
        if has_block {
            out.push_str("\n\n");
        }
        if !body.is_empty() {
            out.push_str(body);
        }
        let mut has_line = !body.is_empty();
        for comment in comments.iter().filter(|comment| !comment.is_quote()) {
            if has_line {
                out.push('\n');
            }
            out.push_str(&comment.prompt_text());
            has_line = true;
        }
    }
    out
}

/// Clamp a selection to MAX_LEN characters (not bytes), reporting whether it was cut.
pub(crate) fn clamp_selection(text: &str) -> (String, bool) {
    if text.chars().count() <= MAX_LEN {
        return (text.to_owned(), false);
    }
    let truncated: String = text.chars().take(MAX_LEN).collect();
    (truncated, true)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SentComment {
    Quote {
        text: String,
        comment: Option<String>,
        source: Option<Value>,
    },
    File {
        path: String,
        lines: Option<(u32, u32)>,
        side: Option<String>,
        end_side: Option<String>,
        comment: String,
        preview: Option<String>,
        origin: Option<String>,
    },
    Note {
        label: String,
        title: Option<String>,
        subtitle: Option<String>,
        subject: String,
        comment: String,
    },
}

impl SentComment {
    pub fn parse(value: &Value) -> Option<Self> {
        if let Some(text) = value.get("text").and_then(Value::as_str) {
            if value
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|kind| kind != "quote")
            {
                return None;
            }
            return Some(Self::Quote {
                text: text.to_owned(),
                comment: value
                    .get("comment")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                source: value
                    .get("source")
                    .filter(|source| source.is_object())
                    .cloned(),
            });
        }
        if let Some(path) = value.get("path").and_then(Value::as_str) {
            let comment = value.get("comment").and_then(Value::as_str)?.to_owned();
            let line = |key: &str| {
                value
                    .get("selection")
                    .and_then(|selection| selection.get(key))
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
            };
            let lines = line("startLine").zip(line("endLine"));
            let side = value
                .get("selection")
                .and_then(|selection| selection.get("side"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let end_side = value
                .get("selection")
                .and_then(|selection| selection.get("endSide"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            return Some(Self::File {
                path: path.to_owned(),
                lines,
                side,
                end_side,
                comment,
                preview: value.get("preview").and_then(Value::as_str).map(str::to_owned),
                origin: value.get("origin").and_then(Value::as_str).map(str::to_owned),
            });
        }
        if value.get("type").and_then(Value::as_str) == Some("note") {
            return Some(Self::Note {
                label: value
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or("Note")
                    .to_owned(),
                title: value.get("title").and_then(Value::as_str).map(str::to_owned),
                subtitle: value
                    .get("subtitle")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                subject: value
                    .get("subject")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                comment: value
                    .get("comment")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            });
        }
        None
    }

}

/// Decode one metadata.comments entry back into a composer comment card.
pub(crate) fn pending_from_json(value: &Value) -> Option<PendingComment> {
    if let Some(text) = value.get("text").and_then(Value::as_str) {
        let mut pending = PendingComment::quote(text, value.get("source").filter(|v| v.is_object()).cloned());
        if let Some(comment) = value.get("comment").and_then(Value::as_str) {
            pending.comment = TextEdit::new(comment);
        }
        return Some(pending);
    }
    let path = value.get("path").and_then(Value::as_str)?;
    let line = |key: &str| {
        value
            .get("selection")
            .and_then(|selection| selection.get(key))
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
    };
    let lines = line("startLine").zip(line("endLine"));
    let side = value
        .get("selection")
        .and_then(|selection| selection.get("side"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let end_side = value
        .get("selection")
        .and_then(|selection| selection.get("endSide"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some(PendingComment {
        kind: PendingKind::File {
            path: path.to_owned(),
            lines,
            side,
            end_side,
            preview: value.get("preview").and_then(Value::as_str).map(str::to_owned),
            origin: value.get("origin").and_then(Value::as_str).map(str::to_owned),
        },
        comment: TextEdit::new(value.get("comment").and_then(Value::as_str).unwrap_or("")),
    })
}

/// Parse a sent message's metadata.comments entries.
pub(crate) fn parse_comments(metadata: &Value) -> Vec<SentComment> {
    metadata
        .get("comments")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(SentComment::parse).collect())
        .unwrap_or_default()
}

/// The words the user typed for a sent message, when metadata.displayText carries them.
pub(crate) fn display_text(metadata: &Value) -> Option<String> {
    metadata
        .get("displayText")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
}

pub(crate) fn message_metadata(message: &crate::SessionMessage) -> Option<&Value> {
    message.extra.get("metadata")
}