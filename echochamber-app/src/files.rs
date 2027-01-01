//! Files panel: tree, text/code viewer, static HTML preview, PDF, Office and media previews.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use flate2::read::{DeflateDecoder, ZlibDecoder};
use quick_xml::Reader;
use quick_xml::events::Event;
use rune::{Image, ImageCache, PdfPreview, Player, ScrollSpec, TextEdit, col, el, icon, row, text, Tx};
use rune_kit::syntax::{Highlighter, lang_for_path};

use crate::*;

#[derive(Default)]
pub(crate) struct FilesState {
    pub open: bool,
    pub directory: Option<String>,
    pub entries: HashMap<String, Vec<FileSystemEntry>>,
    pub expanded: HashSet<String>,
    pub selected: Option<String>,
    pub loading: HashSet<String>,
    pub dir_error: Option<String>,
    pub file: Option<LoadedFile>,
    pub file_loading: bool,
    pub file_error: Option<String>,
    pub search: TextEdit,
    pub reveal_path: Option<String>,
    pub html_source: bool,
    pub markdown_source: bool,
    pub mermaid_source: bool,
    pub table_source: bool,
    pub image_zoom: f32,
    pub pdf_page: usize,
    pub pdf_pages: usize,
    pub pdf_bytes: Option<(String, Vec<u8>)>,
    pub tab_paths: Vec<String>,
    pub recent: Vec<(String, String)>,
}

pub(crate) struct LoadedFile {
    pub path: String,
    pub size: usize,
    pub kind: FileKind,
    pub text: Option<String>,
    pub image: Option<Image>,
    pub office_text: Option<String>,
    pub pdf_text: Option<String>,
    pub media: Option<Player>,
    pub _media_temp: Option<PathBuf>,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileKind {
    Text,
    Markdown,
    Html,
    Image,
    Pdf,
    Office,
    Audio,
    Video,
    Binary,
}

pub(crate) fn open_files_panel(s: &mut State, directory: Option<String>) {
    let directory = directory
        .or_else(|| s.features.files.directory.clone())
        .or_else(|| current_session_directory(s))
        .or_else(|| ordered_projects(s).first().map(|p| p.canonical.clone()));
    let changed = s.features.files.directory != directory;
    s.features.files.directory = directory.clone();
    if changed {
        s.features.files.entries.clear();
        s.features.files.expanded.clear();
        s.features.files.selected = None;
        s.features.files.file = None;
        s.features.files.file_loading = false;
        s.features.files.file_error = None;
        s.features.files.dir_error = None;
        s.features.files.tab_paths.clear();
        s.features.files.pdf_page = 1;
        s.features.files.pdf_pages = 0;
        s.features.files.pdf_bytes = None;
    }
    if let Some(directory) = directory
        && s.features.files.directory.as_deref() == Some(directory.as_str())
    {
        if !s.features.files.entries.contains_key("") && !s.features.files.loading.contains("") {
            request_directory(s, &directory, "");
        }
        if let Some(path) = s.features.files.reveal_path.take() {
            if let Some((dir, rel)) = path.split_once("::") {
                s.features.files.directory = Some(dir.to_owned());
                s.features.files.expanded.clear();
                let mut prefix = String::new();
                for part in rel.split('/') {
                    if !prefix.is_empty() {
                        prefix.push('/');
                    }
                    prefix.push_str(part);
                }
                request_directory(s, dir, "");
                let dirname = rel.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
                if !dirname.is_empty() {
                    let mut acc = String::new();
                    for part in dirname.split('/') {
                        if !acc.is_empty() {
                            acc.push('/');
                        }
                        acc.push_str(part);
                        s.features.files.expanded.insert(acc.clone());
                        request_directory(s, dir, &acc);
                    }
                }
                request_file(s, dir, rel);
            }
        }
    }
    panels::open_panel_default(s, features::SidePanel::Files);
}

pub(crate) fn close_files_panel(s: &mut State) {
    panels::close_panel(s, features::SidePanel::Files);
}

pub(crate) fn request_directory(s: &mut State, directory: &str, path: &str) {
    if !s.features.files.loading.insert(path.to_owned()) {
        return;
    }
    s.enqueue(Request::FsList {
        directory: directory.to_owned(),
        path: path.to_owned(),
    });
}

pub(crate) fn refresh(s: &mut State) {
    let Some(directory) = s.features.files.directory.clone() else {
        return;
    };
    let expanded: Vec<String> = s.features.files.expanded.iter().cloned().collect();
    s.features.files.entries.clear();
    s.features.files.loading.clear();
    s.features.files.dir_error = None;
    request_directory(s, &directory, "");
    for path in expanded {
        request_directory(s, &directory, &path);
    }
    if let Some(path) = s.features.files.selected.clone() {
        request_file(s, &directory, &path);
    }
}

pub(crate) fn request_file(s: &mut State, directory: &str, path: &str) {
    s.features.files.selected = Some(path.to_owned());
    s.features.files.file_loading = true;
    s.features.files.file_error = None;
    s.features.files.tab_paths.retain(|open| open != path);
    s.features.files.tab_paths.push(path.to_owned());
    if s.features.files.tab_paths.len() > 8 {
        s.features.files.tab_paths.remove(0);
    }
    s.features.files.image_zoom = 1.0;
    s.features.files.pdf_page = 1;
    s.features.files.pdf_pages = 0;
    s.features.files.pdf_bytes = None;
    s.enqueue(Request::FsRead {
        directory: directory.to_owned(),
        path: path.to_owned(),
    });
}

pub(crate) fn close_file_tab(s: &mut State, path: &str) {
    s.features.files.tab_paths.retain(|open| open != path);
    if s.features.files.selected.as_deref() == Some(path) {
        s.features.files.selected = None;
        s.features.files.file = None;
        s.features.files.file_error = None;
        s.features.files.file_loading = false;
    }
}

pub(crate) fn set_pdf_page(s: &mut State, page: usize) {
    let current = s.features.files.pdf_page.max(1);
    let page = page.max(1).min(s.features.files.pdf_pages.max(1));
    if page == current {
        return;
    }
    s.features.files.pdf_page = page;
    let Some((path, bytes)) = s.features.files.pdf_bytes.clone() else {
        return;
    };
    let (rendered, extracted, pages) = pdf_preview(s, &path, &bytes, page);
    if let Some(file) = s.features.files.file.as_mut() {
        file.image = rendered;
        file.pdf_text = extracted;
    }
    s.features.files.pdf_pages = pages;
}

pub(crate) fn handle_directory(
    s: &mut State,
    directory: String,
    path: String,
    mut entries: Vec<FileSystemEntry>,
) -> bool {
    if s.features.files.directory.as_deref() != Some(directory.as_str()) {
        return false;
    }
    entries.sort_by(|a, b| {
        let a_dir = matches!(a.kind, FileSystemKind::Directory);
        let b_dir = matches!(b.kind, FileSystemKind::Directory);
        b_dir
            .cmp(&a_dir)
            .then_with(|| a.path.to_lowercase().cmp(&b.path.to_lowercase()))
    });
    s.features.files.entries.insert(path.clone(), entries);
    s.features.files.loading.remove(&path);
    s.features.files.dir_error = None;
    true
}

pub(crate) fn handle_dir_error(s: &mut State, path: String, error: String) -> bool {
    s.features.files.loading.remove(&path);
    s.features.files.dir_error = Some(error);
    true
}

pub(crate) fn handle_file_error(s: &mut State, path: String, error: String) -> bool {
    if s.features.files.selected.as_deref() != Some(path.as_str()) {
        return false;
    }
    s.features.files.file_loading = false;
    s.features.files.file_error = Some(error);
    true
}

pub(crate) fn handle_file(
    s: &mut State,
    directory: String,
    path: String,
    bytes: Vec<u8>,
) -> bool {
    if s.features.files.directory.as_deref() != Some(directory.as_str()) {
        return false;
    }
    if s.features.files.selected.as_deref() != Some(path.as_str()) {
        return false;
    }
    let kind = classify_path(&path);
    let size = bytes.len();
    let text = matches!(kind, FileKind::Text | FileKind::Markdown | FileKind::Html)
        .then(|| String::from_utf8_lossy(&bytes).into_owned());
    let mut image = None;
    let mut office_text = None;
    let mut pdf_text = None;
    let mut media = None;
    let mut media_temp = None;
    let mut error = None;
    match kind {
        FileKind::Image => {
            if let Some(cache) = s.image_cache.as_ref() {
                image = Some(cache.load_scaled(bytes.clone(), 900.0, 1.0));
            }
        }
        FileKind::Pdf => {
            let page = s.features.files.pdf_page.max(1);
            let (rendered, extracted, pages) = pdf_preview(s, &path, &bytes, page);
            image = rendered;
            pdf_text = extracted;
            s.features.files.pdf_pages = pages;
            s.features.files.pdf_bytes = Some((path.clone(), bytes.clone()));
        }
        FileKind::Office => {
            office_text = office_preview(&path, &bytes);
            if office_text.is_none() {
                error = Some("Could not read Office document".to_owned());
            }
        }
        FileKind::Audio => {
            let name = path.rsplit('/').next().unwrap_or("audio");
            match write_open_file(name, &bytes) {
                Ok(temp) => {
                    let player = Player::audio(temp.clone());
                    media = Some(player);
                    media_temp = Some(PathBuf::from(temp));
                }
                Err(err) => error = Some(err),
            }
        }
        FileKind::Video => {
            let name = path.rsplit('/').next().unwrap_or("video");
            match write_open_file(name, &bytes) {
                Ok(temp) => {
                    let player = Player::file(temp.clone());
                    media = Some(player);
                    media_temp = Some(PathBuf::from(temp));
                }
                Err(err) => error = Some(err),
            }
        }
        _ => {}
    }
    s.features.files
        .recent
        .retain(|(dir, open)| !(dir == &directory && open == &path));
    s.features.files.recent.insert(0, (directory, path.clone()));
    s.features.files.recent.truncate(8);
    s.features.files.file = Some(LoadedFile {
        path,
        size,
        kind,
        text,
        image,
        office_text,
        pdf_text,
        media,
        _media_temp: media_temp,
        error,
    });
    s.features.files.file_loading = false;
    s.features.files.file_error = None;
    true
}

pub(crate) fn classify_path(path: &str) -> FileKind {
    let lower = path.to_ascii_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    if lower.ends_with(".html") || lower.ends_with(".htm") {
        FileKind::Html
    } else if lower.ends_with(".md") || lower.ends_with(".markdown") {
        FileKind::Markdown
    } else if matches!(
        ext,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "svg" | "avif"
    ) {
        FileKind::Image
    } else if lower.ends_with(".pdf") {
        FileKind::Pdf
    } else if matches!(
        ext,
        "docx" | "doc" | "xlsx" | "xls" | "pptx" | "ppt" | "odt" | "ods" | "odp"
    ) {
        FileKind::Office
    } else if matches!(
        ext,
        "mp3" | "wav" | "ogg" | "m4a" | "flac" | "aac"
    ) {
        FileKind::Audio
    } else if matches!(ext, "mp4" | "webm" | "mov" | "mkv" | "m4v") {
        FileKind::Video
    } else if lang_for_path(path).is_some()
        || matches!(
            ext,
            "txt" | "log" | "json" | "toml" | "yaml" | "yml" | "xml" | "csv" | "rs" | "js"
                | "ts" | "tsx" | "jsx" | "py" | "sh" | "css" | "go" | "c" | "h" | "cpp" | "java"
        )
    {
        FileKind::Text
    } else if is_probably_text(path) {
        FileKind::Text
    } else {
        FileKind::Binary
    }
}

fn is_probably_text(path: &str) -> bool {
    let ext = path.rsplit('.').next().unwrap_or("");
    matches!(
        ext,
        "txt" | "in" | "out" | "log" | "cfg" | "conf" | "env" | "gitignore" | "dockerfile"
    ) || !path.contains('.')
}

fn pdf_preview(
    s: &State,
    path: &str,
    bytes: &[u8],
    page: usize,
) -> (Option<Image>, Option<String>, usize) {
    let page = page.max(1);
    let pages = pdf_page_count(bytes).max(page);
    if let Some(cache) = s.image_cache.as_ref() {
        if PdfPreview::is_supported() {
            let data: std::sync::Arc<[u8]> = bytes.to_vec().into();
            if let Ok(document) = PdfPreview::open(data) {
                let count = document.page_count().max(1);
                if let Ok(image) = document.rasterize((page - 1).min(count - 1), 1400) {
                    return (
                        Some(cache.rgba(image.width, image.height, image.rgba)),
                        None,
                        count,
                    );
                }
            }
        }
        if let Some(image) = rasterize_pdf_command(cache, path, bytes, page) {
            return (Some(image), None, pages);
        }
    }
    let text = extract_pdf_text(bytes);
    (None, text, pages)
}

fn pdf_page_count(bytes: &[u8]) -> usize {
    let mut count = 0usize;
    let mut i = 0usize;
    while i + 6 <= bytes.len() {
        if &bytes[i..i + 5] == b"/Type" {
            let mut j = i + 5;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if bytes[j..].starts_with(b"/Page")
                && !bytes.get(j + 5).is_some_and(|b| b.is_ascii_alphanumeric())
            {
                count += 1;
            }
        }
        i += 1;
    }
    count.max(1)
}

fn rasterize_pdf_command(
    cache: &ImageCache,
    path: &str,
    bytes: &[u8],
    page: usize,
) -> Option<Image> {
    let stem = path.rsplit('/').next().unwrap_or("document");
    let temp = write_open_file(stem, bytes).ok()?;
    let prefix = format!("{temp}.page");
    let status = Command::new("pdftoppm")
        .args([
            "-png",
            "-f",
            &page.to_string(),
            "-l",
            &page.to_string(),
            "-singlefile",
            "-scale-to",
            "1400",
            &temp,
            &prefix,
        ])
        .status()
        .ok()?;
    if !status.success() {
        return None;
    }
    let png = std::fs::read(format!("{prefix}.png")).ok()?;
    let _ = std::fs::remove_file(format!("{prefix}.png"));
    Some(cache.load_scaled(png, 900.0, 1.0))
}

fn extract_pdf_text(bytes: &[u8]) -> Option<String> {
    let mut out = String::new();
    let mut cursor = 0usize;
    while let Some(pos) = find_bytes(&bytes[cursor..], b"stream") {
        let start = cursor + pos + 6;
        let start = if bytes.get(start) == Some(&b'\r') {
            start + 2
        } else if bytes.get(start) == Some(&b'\n') {
            start + 1
        } else {
            start
        };
        let Some(end_rel) = find_bytes(&bytes[start..], b"endstream") else {
            break;
        };
        let end = start + end_rel;
        let chunk = &bytes[start..end];
        let mut decoded = Vec::new();
        let ok = if chunk.starts_with(&[0x78]) {
            let mut z = ZlibDecoder::new(chunk);
            z.read_to_end(&mut decoded).is_ok()
        } else {
            let mut z = DeflateDecoder::new(chunk);
            z.read_to_end(&mut decoded).is_ok()
        };
        if ok {
            append_pdf_strings(&decoded, &mut out);
        } else {
            append_pdf_strings(chunk, &mut out);
        }
        cursor = end + 9;
        if out.len() > 60_000 {
            break;
        }
    }
    let trimmed = out.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn append_pdf_strings(bytes: &[u8], out: &mut String) {
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'(' {
            i += 1;
            let mut part = String::new();
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                match bytes[i] {
                    b'\\' => {
                        i += 1;
                        if i < bytes.len() {
                            let escaped = match bytes[i] {
                                b'n' => '\n',
                                b'r' => '\r',
                                b't' => '\t',
                                other => other as char,
                            };
                            part.push(escaped);
                            i += 1;
                        }
                    }
                    b'(' => {
                        depth += 1;
                        part.push('(');
                        i += 1;
                    }
                    b')' => {
                        depth -= 1;
                        if depth > 0 {
                            part.push(')');
                        }
                        i += 1;
                    }
                    b => {
                        if (0x20..0x7f).contains(&b) || b == b'\n' {
                            part.push(b as char);
                        }
                        i += 1;
                    }
                }
            }
            if !part.trim().is_empty() {
                if !out.ends_with(' ') && !out.ends_with('\n') && !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(part.trim());
            }
        } else if bytes[i] == b'T' && bytes.get(i + 1) == Some(&b'*') {
            out.push('\n');
            i += 2;
        } else if bytes[i] == b'E' && bytes.get(i + 1) == Some(&b'T') {
            out.push('\n');
            i += 2;
        } else {
            i += 1;
        }
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

// ---------------------------------------------------------------------------
// Office preview (docx / xlsx / pptx) via minimal ZIP + XML text extraction
// ---------------------------------------------------------------------------

fn office_preview(path: &str, bytes: &[u8]) -> Option<String> {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let entries = zip_entries(bytes);
    if entries.is_empty() {
        return None;
    }
    match ext.as_str() {
        "docx" | "doc" | "odt" => {
            let name = entries
                .iter()
                .find(|e| e.name == "word/document.xml")
                .or_else(|| entries.iter().find(|e| e.name == "content.xml"))
                .map(|e| e.name.clone())?;
            let xml = zip_read(bytes, &name)?;
            Some(extract_word_like(&xml))
        }
        "pptx" | "ppt" | "odp" => {
            let mut names: Vec<&ZipEntry> = entries
                .iter()
                .filter(|e| {
                    e.name.starts_with("ppt/slides/slide") && e.name.ends_with(".xml")
                })
                .collect();
            if names.is_empty() {
                names = entries
                    .iter()
                    .filter(|e| e.name == "content.xml")
                    .collect();
            }
            names.sort_by(|a, b| a.name.cmp(&b.name));
            let mut out = String::new();
            for (index, entry) in names.iter().enumerate() {
                if let Some(xml) = zip_read(bytes, &entry.name) {
                    let slide = extract_word_like(&xml);
                    if !slide.trim().is_empty() {
                        out.push_str(&format!("Slide {}\n", index + 1));
                        out.push_str(&slide);
                        out.push_str("\n\n");
                    }
                }
            }
            Some(out.trim().to_owned())
        }
        "xlsx" | "xls" | "ods" => {
            let shared = entries
                .iter()
                .find(|e| e.name == "xl/sharedStrings.xml")
                .and_then(|e| zip_read(bytes, &e.name))
                .map(|xml| extract_shared_strings(&xml))
                .unwrap_or_default();
            let mut sheets: Vec<&ZipEntry> = entries
                .iter()
                .filter(|e| {
                    e.name.starts_with("xl/worksheets/sheet") && e.name.ends_with(".xml")
                })
                .collect();
            sheets.sort_by(|a, b| a.name.cmp(&b.name));
            let mut out = String::new();
            for entry in sheets {
                if let Some(xml) = zip_read(bytes, &entry.name) {
                    if !out.is_empty() {
                        out.push_str("\n");
                    }
                    out.push_str(&extract_sheet(&xml, &shared));
                }
            }
            Some(out.trim().to_owned())
        }
        _ => None,
    }
}

struct ZipEntry {
    name: String,
    method: u16,
    compressed_size: usize,
    local_offset: usize,
}

fn zip_entries(bytes: &[u8]) -> Vec<ZipEntry> {
    let mut out = Vec::new();
    let search_start = bytes.len().saturating_sub(66_000);
    let Some(eocd_rel) = (search_start..bytes.len().saturating_sub(4))
        .rev()
        .find(|&i| bytes[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
    else {
        return out;
    };
    let eocd = eocd_rel;
    let count = read_u16(bytes, eocd + 10) as usize;
    let cd_offset = read_u32(bytes, eocd + 16) as usize;
    let mut cursor = cd_offset;
    for _ in 0..count {
        if cursor + 46 > bytes.len() || bytes[cursor..cursor + 4] != [0x50, 0x4b, 0x01, 0x02] {
            break;
        }
        let method = read_u16(bytes, cursor + 10);
        let compressed_size = read_u32(bytes, cursor + 20) as usize;
        let name_len = read_u16(bytes, cursor + 28) as usize;
        let extra_len = read_u16(bytes, cursor + 30) as usize;
        let comment_len = read_u16(bytes, cursor + 32) as usize;
        let local_offset = read_u32(bytes, cursor + 42) as usize;
        let name_start = cursor + 46;
        if name_start + name_len > bytes.len() {
            break;
        }
        let name = String::from_utf8_lossy(&bytes[name_start..name_start + name_len]).into_owned();
        out.push(ZipEntry {
            name,
            method,
            compressed_size,
            local_offset,
        });
        cursor = name_start + name_len + extra_len + comment_len;
    }
    out
}

fn zip_read(bytes: &[u8], name: &str) -> Option<Vec<u8>> {
    let entries = zip_entries(bytes);
    let entry = entries.iter().find(|e| e.name == name)?;
    let local = entry.local_offset;
    if local + 30 > bytes.len() || bytes[local..local + 4] != [0x50, 0x4b, 0x03, 0x04] {
        return None;
    }
    let name_len = read_u16(bytes, local + 26) as usize;
    let extra_len = read_u16(bytes, local + 28) as usize;
    let data_start = local + 30 + name_len + extra_len;
    let data_end = data_start.checked_add(entry.compressed_size)?;
    if data_end > bytes.len() {
        return None;
    }
    let data = &bytes[data_start..data_end];
    match entry.method {
        0 => Some(data.to_vec()),
        8 => {
            let mut decoder = DeflateDecoder::new(data);
            let mut out = Vec::new();
            decoder.read_to_end(&mut out).ok()?;
            Some(out)
        }
        _ => None,
    }
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([
        *bytes.get(offset).unwrap_or(&0),
        *bytes.get(offset + 1).unwrap_or(&0),
    ])
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        *bytes.get(offset).unwrap_or(&0),
        *bytes.get(offset + 1).unwrap_or(&0),
        *bytes.get(offset + 2).unwrap_or(&0),
        *bytes.get(offset + 3).unwrap_or(&0),
    ])
}

fn extract_word_like(xml: &[u8]) -> String {
    let mut reader = Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut out = String::new();
    let mut in_text = false;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                match e.local_name().as_ref() {
                    b"t" => in_text = true,
                    b"tab" => out.push('\t'),
                    b"br" | b"cr" => out.push('\n'),
                    _ => {}
                }
            }
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                b"t" => in_text = false,
                b"p" => {
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
                _ => {}
            },
            Ok(Event::Text(e)) => {
                if in_text {
                    if let Ok(decoded) = e.decode() {
                        out.push_str(&decoded);
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    out
}

fn extract_shared_strings(xml: &[u8]) -> Vec<String> {
    let mut reader = Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut strings = Vec::new();
    let mut current = String::new();
    let mut in_t = false;
    let mut in_si = false;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                b"si" => {
                    in_si = true;
                    current.clear();
                }
                b"t" => in_t = true,
                _ => {}
            },
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                b"t" => in_t = false,
                b"si" => {
                    in_si = false;
                    strings.push(std::mem::take(&mut current));
                }
                _ => {}
            },
            Ok(Event::Text(e)) => {
                if in_si && in_t {
                    if let Ok(decoded) = e.decode() {
                        current.push_str(&decoded);
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    strings
}

fn extract_sheet(xml: &[u8], shared: &[String]) -> String {
    let mut reader = Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut out = String::new();
    let mut cell_type = String::new();
    let mut in_value = false;
    let mut in_inline = false;
    let mut in_text = false;
    let mut current = String::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                b"c" => {
                    cell_type.clear();
                    current.clear();
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == b"t" {
                            cell_type = String::from_utf8_lossy(&attr.value).into_owned();
                        }
                    }
                }
                b"v" => in_value = true,
                b"is" => in_inline = true,
                b"t" if in_inline => in_text = true,
                _ => {}
            },
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                b"v" => in_value = false,
                b"t" => in_text = false,
                b"is" => in_inline = false,
                b"c" => {
                    let value = if cell_type == "s" {
                        current
                            .parse::<usize>()
                            .ok()
                            .and_then(|i| shared.get(i).cloned())
                            .unwrap_or_default()
                    } else {
                        current.clone()
                    };
                    out.push_str(&value);
                    out.push('\t');
                    current.clear();
                }
                b"row" => {
                    if out.ends_with('\t') {
                        out.pop();
                    }
                    out.push('\n');
                }
                _ => {}
            },
            Ok(Event::Text(e)) => {
                if (in_value || in_text) && let Ok(decoded) = e.decode() {
                    current.push_str(&decoded);
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    out
}

// ---------------------------------------------------------------------------
// Panel UI
// ---------------------------------------------------------------------------

pub(crate) fn files_panel(s: &State, l: Look, width: f32) -> El {
    let t = l.theme.t;
    let title = s
        .features
        .files
        .directory
        .as_deref()
        .and_then(|d| Path::new(d).file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Files".to_owned());
    let mut header = row()
        .key("files-header")
        .w_full()
        .min_h(48.0)
        .px(12.0)
        .gap(6.0)
        .center_y()
        .child(icon(&ICON_FOLDER, 15.0).color(t.text_secondary))
        .child(
            text(format!("Files · {title}"))
                .font(l.styles.ui_body)
                .color(t.text)
                .grow(1.0)
                .min_w(0.0)
                .max_lines(1)
                .truncate(),
        );
    let directory = s.features.files.directory.clone();
    header = header
        .child(panels::mode_buttons_for(s, l, features::SidePanel::Files))
        .child(
        el().key("files-refresh")
            .role("button")
            .label("Refresh files")
            .size(28.0, 28.0)
            .center()
            .radius(5.0)
            .hover(t.hover)
            .focusable(true)
            .child(icon(&ICON_REFRESH, 13.0).color(t.text_secondary))
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                if s.features.files.directory.is_some() {
                    refresh(s);
                } else if let Some(directory) = directory.clone() {
                    open_files_panel(s, Some(directory));
                }
            }),
    );
    header = header.child(
        el().key("files-close")
            .role("button")
            .label("Close files")
            .size(28.0, 28.0)
            .center()
            .radius(5.0)
            .hover(t.hover)
            .focusable(true)
            .child(icon(&ICON_CLOSE, 13.0).color(t.text_secondary))
            .on_press(|s: &mut State| close_files_panel(s)),
    );
    let directory_label = s
        .features
        .files
        .directory
        .clone()
        .unwrap_or_else(|| "No project directory".to_owned());
    let f = &s.features.files;
    let show_preview = f.file.is_some()
        || f.file_loading
        || f.file_error.is_some()
        || f.selected.is_some();
    let mut body = col()
        .key("files-body")
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0)
        .gap(6.0)
        .child(files_tree(s, l, !show_preview));
    if show_preview {
        body = body.child(files_preview(s, l, width));
    }
    col()
        .key("files-panel")
        .w(width)
        .h_full()
        .fill(t.card)
        .border(1.0, t.separator)
        .child(header)
        .child(
            row()
                .key("files-path-row")
                .w_full()
                .min_w(0.0)
                .px(12.0)
                .pb(6.0)
                .child(
                    text(directory_label)
                        .font(l.styles.ui_label)
                        .color(t.text_secondary)
                        .max_lines(1)
                        .truncate(),
                ),
        )
        .child(body)
}

fn files_tree(s: &State, l: Look, fill_height: bool) -> El {
    let t = l.theme.t;
    let f = &s.features.files;
    let search = text_input(&f.search, l.styles.ui_label)
        .key("files-search-input")
        .label("Filter files")
        .placeholder("Filter files…", t.text_secondary)
        .color(t.text)
        .single_line()
        .w_full()
        .min_w(0.0)
        .min_h(28.0)
        .padding(6.0)
        .radius(5.0)
        .fill(t.bg)
        .border(1.0, t.card_border)
        .on_edit(|s: &mut State| &mut s.features.files.search);
    let mut tree = col().key("files-tree").w_full().min_w(0.0).gap(1.0);
    if let Some(error) = &f.dir_error {
        tree = tree.child(
            text(error.clone())
                .font(l.styles.ui_label)
                .color(error_color(l.theme.dark))
                .wrap_anywhere(),
        );
    }
    if !f.entries.contains_key("") && f.directory.is_some() {
        tree = tree.child(
            text("Loading…")
                .font(l.styles.ui_label)
                .color(t.text_secondary),
        );
    } else if f.entries.get("").is_some_and(|entries| entries.is_empty()) {
        tree = tree.child(
            text("Empty directory")
                .font(l.styles.ui_label)
                .color(t.text_secondary),
        );
    }
    tree = tree.children(tree_rows(s, l, "", 0));
    let mut scroll = col()
        .key("files-tree-scroll")
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .gap(4.0);
    scroll = if fill_height {
        scroll.grow(1.0).min_h(0.0)
    } else {
        scroll.h(240.0)
    };
    scroll
        .child(search)
        .child(
            col()
                .key("files-tree-list")
                .w_full()
                .min_w(0.0)
                .gap(1.0)
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(tree),
        )
}

fn subtree_has_match(f: &FilesState, path: &str, filter: &str) -> bool {
    let prefix = format!("{path}/");
    f.entries.iter().any(|(dir, entries)| {
        (dir == path || dir.starts_with(&prefix))
            && entries
                .iter()
                .any(|entry| entry.path.to_lowercase().contains(filter))
    })
}

fn tree_rows(s: &State, l: Look, path: &str, depth: usize) -> Vec<El> {
    let t = l.theme.t;
    let f = &s.features.files;
    let Some(entries) = f.entries.get(path) else {
        return Vec::new();
    };
    let filter = f.search.text.trim().to_lowercase();
    let searching = !filter.is_empty();
    let mut out = Vec::new();
    for entry in entries {
        let name = entry
            .path
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or(&entry.path);
        let is_dir = matches!(entry.kind, FileSystemKind::Directory);
        if searching {
            let self_match = entry.path.to_lowercase().contains(&filter);
            if !self_match && !(is_dir && subtree_has_match(f, &entry.path, &filter)) {
                continue;
            }
        }
        let expanded = f.expanded.contains(&entry.path) || searching;
        let selected = f.selected.as_deref() == Some(entry.path.as_str());
        let indent = depth as f32 * 12.0;
        let mut row_el = row()
            .key(format!("files-entry-{}", entry.path))
            .role("button")
            .label(if is_dir {
                format!("Toggle directory {name}")
            } else {
                format!("Open file {name}")
            })
            .w_full()
            .min_w(0.0)
            .min_h(24.0)
            .ml(indent)
            .px(4.0)
            .gap(5.0)
            .center_y()
            .radius(4.0)
            .hover(t.hover)
            .fill(if selected { t.hover } else { Color::TRANSPARENT })
            .focusable(true)
            .child(
                text(if is_dir {
                    if expanded { "▾" } else { "▸" }
                } else {
                    " "
                })
                .font(l.styles.ui_label)
                .color(t.text_secondary)
                .w(10.0),
            )
            .child(icon(if is_dir { &ICON_FOLDER } else { &ICON_FILE }, 12.0).color(t.text_secondary))
            .child(
                text(name.to_owned())
                    .font(l.styles.ui_label)
                    .color(t.text)
                    .grow(1.0)
                    .min_w(0.0)
                    .max_lines(1)
                    .truncate(),
            );
        if is_dir {
            let dir_path = entry.path.clone();
            let dir = f.directory.clone().unwrap_or_default();
            row_el = row_el.on_press(move |s: &mut State, _tx: &mut Tx| {
                let path = dir_path.clone();
                let dir = dir.clone();
                if s.features.files.expanded.remove(&path) {
                    return;
                }
                s.features.files.expanded.insert(path.clone());
                if !s.features.files.entries.contains_key(&path)
                    && s.features.files.directory.as_deref() == Some(dir.as_str())
                {
                    request_directory(s, &dir, &path);
                }
            });
        } else {
            let file_path = entry.path.clone();
            let dir = f.directory.clone().unwrap_or_default();
            row_el = row_el.on_press(move |s: &mut State, _tx: &mut Tx| {
                let dir = dir.clone();
                let path = file_path.clone();
                if s.features.files.directory.as_deref() == Some(dir.as_str()) {
                    request_file(s, &dir, &path);
                }
            });
        }
        out.push(row_el);
        if is_dir && expanded {
            out.extend(tree_rows(s, l, &entry.path, depth + 1));
        }
    }
    out
}

fn files_preview(s: &State, l: Look, width: f32) -> El {
    let t = l.theme.t;
    let f = &s.features.files;
    let mut body = col()
        .key("files-preview-scroll")
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .px(12.0)
        .pb(12.0)
        .scroll(ScrollSpec::default())
        .selection_menu(
            |_s: &State, ctx: &SelectionMenuContext, menu: PopupMenu| {
                if ctx.text().trim().is_empty() {
                    menu
                } else {
                    menu.item(PopupItem::new("quote-selection", "Quote in composer"))
                }
            },
            |s: &mut State, id: &str, ctx: &SelectionMenuContext, tx: &mut Tx| {
                if id == "quote-selection" {
                    let source = s.features.files.selected.as_deref().map(|path| {
                        serde_json::json!({
                            "label": path.rsplit('/').next().unwrap_or(path),
                            "icon": "file",
                            "subject": path,
                        })
                    });
                    quote_text_with_source(s, tx, ctx.text(), source);
                }
            },
        );
    if let Some(error) = &f.file_error {
        return body.child(note(error, l));
    }
    if f.file_loading {
        return body.child(note("Loading file…", l));
    }
    let Some(file) = &f.file else {
        return body;
    };
    let directory = f.directory.clone().unwrap_or_default();
    let full_path = absolute_path(&directory, &file.path);
    if !f.tab_paths.is_empty() {
        let mut tabs = row()
            .key("files-open-tabs")
            .w_full()
            .min_w(0.0)
            .gap(4.0)
            .scroll_x();
        for path in &f.tab_paths {
            let active = path == &file.path;
            let open_path = path.clone();
            let close_path = path.clone();
            let label = path.rsplit('/').next().unwrap_or(path);
            tabs = tabs.child(
                row()
                    .key(format!("files-tab-{path}"))
                    .role("button")
                    .label(format!("Open file tab {label}"))
                    .min_h(24.0)
                    .px(6.0)
                    .gap(4.0)
                    .center_y()
                    .radius(4.0)
                    .fill(if active { t.hover } else { t.bg })
                    .border(1.0, if active { l.theme.accent.alpha(0.5) } else { t.card_border })
                    .focusable(true)
                    .child(
                        text(label.to_owned())
                            .font(l.styles.ui_label)
                            .color(if active { t.text } else { t.text_secondary })
                            .max_lines(1)
                            .truncate(),
                    )
                    .child(
                        el().key(format!("files-tab-close-{path}"))
                            .role("button")
                            .label(format!("Close file tab {label}"))
                            .size(16.0, 16.0)
                            .center()
                            .radius(3.0)
                            .hover(t.hover)
                            .focusable(true)
                            .child(icon(&ICON_CLOSE, 9.0).color(t.text_secondary))
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                close_file_tab(s, &close_path);
                            }),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        if let Some(directory) = s.features.files.directory.clone() {
                            request_file(s, &directory, &open_path);
                        }
                    }),
            );
        }
        body = body.child(tabs);
    }
    let mut header = row()
        .key("files-preview-header")
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(
            text(format!("{} · {} bytes", file.path, file.size))
                .font(l.styles.ui_label)
                .color(t.text_secondary)
                .grow(1.0)
                .min_w(0.0)
                .max_lines(2)
                .wrap_anywhere(),
        );
    let open_path = full_path.clone();
    header = header.child(
        el().key("files-open-external")
            .role("button")
            .label("Open file externally")
            .min_h(24.0)
            .px(6.0)
            .center()
            .radius(4.0)
            .hover(t.hover)
            .focusable(true)
            .child(text("Open").font(l.styles.ui_label).color(t.text))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                open_local_file(s, tx, &open_path, "");
            }),
    );
    let reveal_path = full_path.clone();
    header = header.child(
        el().key("files-reveal")
            .role("button")
            .label("Reveal file in file manager")
            .min_h(24.0)
            .px(6.0)
            .center()
            .radius(4.0)
            .hover(t.hover)
            .focusable(true)
            .child(text("Reveal").font(l.styles.ui_label).color(t.text))
            .on_press(move |_s: &mut State, _tx: &mut Tx| {
                spawn_reveal(&reveal_path);
            }),
    );
    body = body.child(header);
    if let Some(error) = &file.error {
        body = body.child(note(error, l));
    }
    match file.kind {
        FileKind::Image => {
            let zoom = f.image_zoom.max(0.5).min(4.0);
            body = body.child(
                row()
                    .key("files-image-controls")
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(
                        el().key("files-image-zoom-out")
                            .role("button")
                            .label("Zoom image out")
                            .min_h(24.0)
                            .px(8.0)
                            .center()
                            .radius(4.0)
                            .fill(t.hover)
                            .focusable(true)
                            .child(text("−").font(l.styles.ui_label).color(t.text))
                            .on_press(|s: &mut State, _tx: &mut Tx| {
                                s.features.files.image_zoom =
                                    (s.features.files.image_zoom - 0.25).max(0.5);
                            }),
                    )
                    .child(
                        text(format!("{}%", (zoom * 100.0).round() as u32))
                            .font(l.styles.ui_label)
                            .color(t.text_secondary),
                    )
                    .child(
                        el().key("files-image-zoom-in")
                            .role("button")
                            .label("Zoom image in")
                            .min_h(24.0)
                            .px(8.0)
                            .center()
                            .radius(4.0)
                            .fill(t.hover)
                            .focusable(true)
                            .child(text("+").font(l.styles.ui_label).color(t.text))
                            .on_press(|s: &mut State, _tx: &mut Tx| {
                                s.features.files.image_zoom =
                                    (s.features.files.image_zoom + 0.25).min(4.0);
                            }),
                    )
                    .child(
                        el().key("files-image-zoom-reset")
                            .role("button")
                            .label("Reset image zoom")
                            .min_h(24.0)
                            .px(8.0)
                            .center()
                            .radius(4.0)
                            .fill(t.hover)
                            .focusable(true)
                            .child(text("Reset").font(l.styles.ui_label).color(t.text))
                            .on_press(|s: &mut State, _tx: &mut Tx| {
                                s.features.files.image_zoom = 1.0;
                            }),
                    ),
            );
            if let Some(image) = &file.image {
                body = body.child(
                    el().key("files-preview-image")
                        .w_full()
                        .min_w(0.0)
                        .max_h(320.0 * zoom)
                        .pixels_fit(image.pixels(), SurfaceFit::Fit),
                );
            } else if !file.bytes_is_empty() {
                body = body.child(note("Decoding image…", l));
            }
        }
        FileKind::Pdf => {
            let pages = f.pdf_pages.max(1);
            let page = f.pdf_page.max(1).min(pages);
            if pages > 1 {
                body = body.child(
                    row()
                        .key("files-pdf-controls")
                        .w_full()
                        .gap(6.0)
                        .center_y()
                        .child(
                            el().key("files-pdf-prev")
                                .role("button")
                                .label("Previous PDF page")
                                .min_h(24.0)
                                .px(8.0)
                                .center()
                                .radius(4.0)
                                .fill(t.hover)
                                .focusable(true)
                                .child(text("Prev").font(l.styles.ui_label).color(t.text))
                                .on_press(move |s: &mut State, _tx: &mut Tx| {
                                    if s.features.files.pdf_page > 1 {
                                        set_pdf_page(s, s.features.files.pdf_page - 1);
                                    }
                                }),
                        )
                        .child(
                            text(format!("Page {page} of {pages}"))
                                .key("files-pdf-page-label")
                                .font(l.styles.ui_label)
                                .color(t.text_secondary),
                        )
                        .child(
                            el().key("files-pdf-next")
                                .role("button")
                                .label("Next PDF page")
                                .min_h(24.0)
                                .px(8.0)
                                .center()
                                .radius(4.0)
                                .fill(t.hover)
                                .focusable(true)
                                .child(text("Next").font(l.styles.ui_label).color(t.text))
                                .on_press(move |s: &mut State, _tx: &mut Tx| {
                                    if s.features.files.pdf_page < s.features.files.pdf_pages {
                                        set_pdf_page(s, s.features.files.pdf_page + 1);
                                    }
                                }),
                        ),
                );
            }
            if let Some(image) = &file.image {
                body = body.child(
                    el().key("files-preview-pdf-image")
                        .w_full()
                        .min_w(0.0)
                        .pixels_fit(image.pixels(), SurfaceFit::Fit),
                );
            } else if let Some(pdf_body) = &file.pdf_text {
                body = body.child(
                    text(pdf_body.clone())
                        .key("files-preview-pdf-text")
                        .font(l.styles.conversation_mono)
                        .color(t.text)
                        .selectable(true)
                        .selection_color(selection_highlight(l))
                        .wrap_anywhere()
                        .w_full()
                        .min_w(0.0),
                );
            } else {
                body = body.child(note("PDF preview unavailable", l));
            }
        }
        FileKind::Office => {
            if let Some(office_body) = &file.office_text {
                if office_body.trim().is_empty() {
                    body = body.child(note("No text content found in document", l));
                } else {
                    body = body.child(
                        text(office_body.clone())
                            .key("files-preview-office")
                            .font(l.styles.conversation)
                            .color(t.text)
                            .selectable(true)
                            .selection_color(selection_highlight(l))
                            .wrap_anywhere()
                            .w_full()
                            .min_w(0.0),
                    );
                }
            }
        }
        FileKind::Audio | FileKind::Video => {
            if let Some(player) = &file.media {
                if file.kind == FileKind::Video {
                    body = body.child(
                        el().key("files-preview-video")
                            .w_full()
                            .min_w(0.0)
                            .max_h(280.0)
                            .video(player, SurfaceFit::Fit),
                    );
                }
                body = body.child(media_controls(player, l));
            } else {
                body = body.child(note("Media player unavailable", l));
            }
        }
        FileKind::Html => {
            let source = file.text.clone().unwrap_or_default();
            let show_source = s.features.files.html_source;
            body = body.child(
                row()
                    .key("files-html-controls")
                    .w_full()
                    .gap(6.0)
                    .child(
                        el().key("files-html-preview-btn")
                            .role("button")
                            .label("HTML preview")
                            .min_h(24.0)
                            .px(8.0)
                            .center()
                            .radius(4.0)
                            .fill(if !show_source { l.theme.accent.alpha(0.18) } else { t.hover })
                            .focusable(true)
                            .child(text("Preview").font(l.styles.ui_label).color(t.text))
                            .on_press(|s: &mut State, _tx: &mut Tx| {
                                s.features.files.html_source = false;
                            }),
                    )
                    .child(
                        el().key("files-html-source-btn")
                            .role("button")
                            .label("HTML source")
                            .min_h(24.0)
                            .px(8.0)
                            .center()
                            .radius(4.0)
                            .fill(if show_source { l.theme.accent.alpha(0.18) } else { t.hover })
                            .focusable(true)
                            .child(text("Source").font(l.styles.ui_label).color(t.text))
                            .on_press(|s: &mut State, _tx: &mut Tx| {
                                s.features.files.html_source = true;
                            }),
                    ),
            );
            if show_source {
                body = body.child(highlighted_source(&file.path, &source, l, width));
            } else {
                let rendered = html_to_markdown(&source);
                if rendered.is_empty() {
                    body = body.child(note("No visible text in HTML document", l));
                } else {
                    let lookup = MarkdownImageLookup::default();
                    body = body.child(
                        col()
                            .key("files-html-preview")
                            .w_full()
                            .min_w(0.0)
                            .padding(8.0)
                            .radius(6.0)
                            .fill(t.bg)
                            .child(markdown_body(
                                "files-html-preview-md".to_owned(),
                                &rendered,
                                l,
                                width,
                                MarkdownMode::Render,
                                &lookup,
                            )),
                    );
                }
            }
        }
        FileKind::Markdown => {
            let source = file.text.clone().unwrap_or_default();
            if source.is_empty() {
                body = body.child(note("Empty file", l));
            } else {
                let show_source = f.markdown_source;
                body = body.child(
                    row()
                        .key("files-markdown-controls")
                        .w_full()
                        .gap(6.0)
                        .child(
                            el().key("files-md-preview-btn")
                                .role("button")
                                .label("Markdown preview")
                                .min_h(24.0)
                                .px(8.0)
                                .center()
                                .radius(4.0)
                                .fill(if !show_source { l.theme.accent.alpha(0.18) } else { t.hover })
                                .focusable(true)
                                .child(text("Preview").font(l.styles.ui_label).color(t.text))
                                .on_press(|s: &mut State, _tx: &mut Tx| {
                                    s.features.files.markdown_source = false;
                                }),
                        )
                        .child(
                            el().key("files-md-source-btn")
                                .role("button")
                                .label("Markdown source")
                                .min_h(24.0)
                                .px(8.0)
                                .center()
                                .radius(4.0)
                                .fill(if show_source { l.theme.accent.alpha(0.18) } else { t.hover })
                                .focusable(true)
                                .child(text("Source").font(l.styles.ui_label).color(t.text))
                                .on_press(|s: &mut State, _tx: &mut Tx| {
                                    s.features.files.markdown_source = true;
                                }),
                        ),
                );
                if show_source {
                    body = body.child(highlighted_source(&file.path, &source, l, width));
                } else {
                    let lookup = MarkdownImageLookup::default();
                    body = body.child(
                        col()
                            .key("files-markdown-preview")
                            .w_full()
                            .min_w(0.0)
                            .padding(8.0)
                            .radius(6.0)
                            .fill(t.bg)
                            .child(markdown_body(
                                "files-markdown-preview-md".to_owned(),
                                &source,
                                l,
                                width,
                                MarkdownMode::Render,
                                &lookup,
                            )),
                    );
                }
            }
        }
        FileKind::Text => {
            let source = file.text.clone().unwrap_or_default();
            let lower = file.path.to_ascii_lowercase();
            let is_table = lower.ends_with(".csv") || lower.ends_with(".tsv");
            let is_mermaid = lower.ends_with(".mmd") || lower.ends_with(".mermaid");
            if source.is_empty() {
                body = body.child(note("Empty file", l));
            } else if is_mermaid {
                let show_source = f.mermaid_source;
                body = body.child(
                    row()
                        .key("files-mermaid-controls")
                        .w_full()
                        .gap(6.0)
                        .child(
                            el().key("files-mermaid-diagram-btn")
                                .role("button")
                                .label("Mermaid diagram")
                                .min_h(24.0)
                                .px(8.0)
                                .center()
                                .radius(4.0)
                                .fill(if !show_source { l.theme.accent.alpha(0.18) } else { t.hover })
                                .focusable(true)
                                .child(text("Diagram").font(l.styles.ui_label).color(t.text))
                                .on_press(|s: &mut State, _tx: &mut Tx| {
                                    s.features.files.mermaid_source = false;
                                }),
                        )
                        .child(
                            el().key("files-mermaid-source-btn")
                                .role("button")
                                .label("Mermaid source")
                                .min_h(24.0)
                                .px(8.0)
                                .center()
                                .radius(4.0)
                                .fill(if show_source { l.theme.accent.alpha(0.18) } else { t.hover })
                                .focusable(true)
                                .child(text("Source").font(l.styles.ui_label).color(t.text))
                                .on_press(|s: &mut State, _tx: &mut Tx| {
                                    s.features.files.mermaid_source = true;
                                }),
                        ),
                );
                if show_source {
                    body = body.child(highlighted_source(&file.path, &source, l, width));
                } else {
                    body = body.child(mermaid_preview_el(&file.path, &source, l, width));
                }
            } else if is_table {
                let show_source = f.table_source;
                let delimiter = if lower.ends_with(".tsv") { '\t' } else { ',' };
                body = body.child(
                    row()
                        .key("files-table-controls")
                        .w_full()
                        .gap(6.0)
                        .child(
                            el().key("files-csv-table-btn")
                                .role("button")
                                .label("Table view")
                                .min_h(24.0)
                                .px(8.0)
                                .center()
                                .radius(4.0)
                                .fill(if !show_source { l.theme.accent.alpha(0.18) } else { t.hover })
                                .focusable(true)
                                .child(text("Table").font(l.styles.ui_label).color(t.text))
                                .on_press(|s: &mut State, _tx: &mut Tx| {
                                    s.features.files.table_source = false;
                                }),
                        )
                        .child(
                            el().key("files-csv-source-btn")
                                .role("button")
                                .label("CSV source")
                                .min_h(24.0)
                                .px(8.0)
                                .center()
                                .radius(4.0)
                                .fill(if show_source { l.theme.accent.alpha(0.18) } else { t.hover })
                                .focusable(true)
                                .child(text("Source").font(l.styles.ui_label).color(t.text))
                                .on_press(|s: &mut State, _tx: &mut Tx| {
                                    s.features.files.table_source = true;
                                }),
                        ),
                );
                if show_source {
                    body = body.child(highlighted_source(&file.path, &source, l, width));
                } else {
                    body = body.child(table_view(&source, delimiter, l));
                }
            } else {
                body = body.child(highlighted_source(&file.path, &source, l, width));
            }
        }
        FileKind::Binary => {
            body = body.child(note("Binary file — open externally to view", l));
        }
    }
    body
}

fn parse_delimited(source: &str, delimiter: char) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = source.chars().peekable();
    while let Some(ch) = chars.next() {
        if quoted {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cell.push('"');
                } else {
                    quoted = false;
                }
            } else {
                cell.push(ch);
            }
        } else if ch == '"' && cell.is_empty() {
            quoted = true;
        } else if ch == delimiter {
            row.push(std::mem::take(&mut cell));
        } else if ch == '\n' {
            if cell.ends_with('\r') {
                cell.pop();
            }
            row.push(std::mem::take(&mut cell));
            rows.push(std::mem::take(&mut row));
            if rows.len() >= 500 {
                break;
            }
        } else {
            cell.push(ch);
        }
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(cell);
        rows.push(row);
    }
    rows
}

fn table_view(source: &str, delimiter: char, l: Look) -> El {
    let t = l.theme.t;
    let rows = parse_delimited(source, delimiter);
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let mut table = col()
        .key("files-csv-table")
        .w_full()
        .min_w(0.0)
        .gap(1.0);
    for (row_index, data_row) in rows.iter().enumerate() {
        let mut visual = row();
        for column in 0..columns {
            let value = data_row.get(column).cloned().unwrap_or_default();
            visual = visual.child(
                el()
                    .key(format!("files-csv-cell-{row_index}-{column}"))
                    .min_w(96.0)
                    .px(6.0)
                    .py(4.0)
                    .radius(3.0)
                    .fill(if row_index == 0 { t.hover } else { t.bg })
                    .border(1.0, t.card_border)
                    .child(
                        text(value)
                            .font(if row_index == 0 {
                                l.styles.ui_section
                            } else {
                                l.styles.ui_label
                            })
                            .color(t.text)
                            .max_lines(3)
                            .wrap_anywhere(),
                    ),
            );
        }
        table = table.child(visual);
    }
    col()
        .key("files-csv-table-scroll")
        .w_full()
        .min_w(0.0)
        .scroll_x()
        .child(table)
}

fn highlighted_source(path: &str, source: &str, l: Look, _width: f32) -> El {
    let t = l.theme.t;
    let spans = Highlighter::builtin().shared_spans(
        lang_for_path(path),
        source,
        &l.theme.syntax,
        0,
    );
    text(source.to_owned())
        .key("files-viewer-text")
        .w_full()
        .min_w(0.0)
        .font(l.styles.conversation_mono)
        .color(t.text)
        .spans_shared(spans)
        .selectable(true)
        .selection_color(selection_highlight(l))
        .wrap_anywhere()
}

fn media_controls(player: &Player, l: Look) -> El {
    let t = l.theme.t;
    let state = player.state();
    let playing = matches!(state, rune::PlayerState::Playing);
    let duration = player
        .duration()
        .map(|d| format!("{:.1}s", d))
        .unwrap_or_else(|| "—".to_owned());
    let player_toggle = player.clone();
    let label = if playing { "Pause" } else { "Play" };
    row()
        .key("files-media-controls")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            el().key("files-media-toggle")
                .role("button")
                .label(label)
                .min_h(28.0)
                .px(10.0)
                .center()
                .radius(5.0)
                .fill(l.theme.accent)
                .focusable(true)
                .child(text(label).font(l.styles.ui_label).color(t.bg))
                .on_press(move |_s: &mut State, _tx: &mut Tx| {
                    if matches!(player_toggle.state(), rune::PlayerState::Playing) {
                        player_toggle.pause();
                    } else {
                        player_toggle.play();
                    }
                }),
        )
        .child(
            text(format!("Duration {duration}"))
                .font(l.styles.ui_label)
                .color(t.text_secondary),
        )
}

fn note(label: &str, l: Look) -> El {
    text(label.to_owned())
        .font(l.styles.ui_label)
        .color(l.theme.t.text_secondary)
        .wrap_anywhere()
}

impl LoadedFile {
    fn bytes_is_empty(&self) -> bool {
        self.size == 0
    }
}

pub(crate) fn absolute_path(directory: &str, path: &str) -> String {
    let path_obj = Path::new(path);
    if path_obj.is_absolute() {
        return path.to_owned();
    }
    Path::new(directory).join(path).display().to_string()
}

pub(crate) fn spawn_reveal(path: &str) {
    let path_obj = Path::new(path);
    let target = if path_obj.is_dir() {
        path_obj
    } else {
        path_obj.parent().unwrap_or(path_obj)
    };
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg("-R").arg(path).spawn();
    #[cfg(target_os = "windows")]
    let _ = Command::new("explorer").arg(format!("/select,{}", path)).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = Command::new("xdg-open").arg(target).spawn();
}
fn mermaid_preview_el(path: &str, source: &str, l: Look, width: f32) -> El {
    let t = l.theme.t;
    let style = markdown_style(l, width);
    if let Some(diagram) = rune_kit::mermaid::render(source, &style) {
        col()
            .key("files-mermaid-diagram")
            .w_full()
            .min_w(0.0)
            .child(diagram)
    } else {
        col()
            .key("files-mermaid-diagram")
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .child(
                text("Mermaid preview unavailable — showing source")
                    .font(l.styles.ui_label)
                    .color(t.text_secondary),
            )
            .child(highlighted_source(path, source, l, width))
    }
}

fn html_tag_attr(raw: &str, attr: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    let needle = format!("{attr}=");
    let start = lower.find(&needle)? + needle.len();
    let rest = raw.get(start..)?;
    let quote = rest.chars().next()?;
    if quote == '"' || quote == '\'' {
        let rest = &rest[1..];
        let end = rest.find(quote)?;
        return Some(rest[..end].to_owned());
    }
    let end = rest
        .find(|ch: char| ch.is_whitespace() || ch == '>')
        .unwrap_or(rest.len());
    Some(rest[..end].to_owned())
}

fn html_to_markdown(html: &str) -> String {
    let mut out = String::new();
    let lower = html.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0usize;
    let mut skipping = 0usize;
    let mut in_pre = false;
    let mut link_href: Option<String> = None;
    let mut table_cells = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if lower[i..].starts_with("<script")
                || lower[i..].starts_with("<style")
                || lower[i..].starts_with("<head")
            {
                skipping += 1;
            } else if lower[i..].starts_with("</script")
                || lower[i..].starts_with("</style")
                || lower[i..].starts_with("</head")
            {
                skipping = skipping.saturating_sub(1);
            }
            if let Some(end) = lower[i..].find('>') {
                let raw_tag = html[i + 1..i + end].trim().to_owned();
                let tag = lower[i + 1..i + end].trim().to_owned();
                let closing = tag.starts_with('/');
                let name = tag
                    .trim_start_matches('/')
                    .split(|c: char| c.is_whitespace() || c == '/')
                    .next()
                    .unwrap_or("")
                    .to_owned();
                if skipping == 0 {
                    match (name.as_str(), closing) {
                        ("h1" | "h2" | "h3" | "h4" | "h5" | "h6", false) => {
                            if !out.ends_with("\n\n") && !out.is_empty() {
                                out.push_str("\n\n");
                            }
                            let level = name[1..].parse::<usize>().unwrap_or(1).min(6);
                            out.push_str(&"#".repeat(level));
                            out.push(' ');
                        }
                        ("h1" | "h2" | "h3" | "h4" | "h5" | "h6", true) => out.push_str("\n\n"),
                        ("p" | "div" | "section" | "article" | "header" | "footer", true) => {
                            if !out.ends_with("\n\n") && !out.is_empty() {
                                out.push_str("\n\n");
                            }
                        }
                        ("br", _) => out.push_str("  \n"),
                        ("li", false) => {
                            if !out.ends_with('\n') && !out.is_empty() {
                                out.push('\n');
                            }
                            out.push_str("- ");
                        }
                        ("strong" | "b", false) => out.push_str("**"),
                        ("strong" | "b", true) => out.push_str("**"),
                        ("em" | "i", false) => out.push('*'),
                        ("em" | "i", true) => out.push('*'),
                        ("code", false) if !in_pre => out.push('`'),
                        ("code", true) if !in_pre => out.push('`'),
                        ("pre", false) => {
                            in_pre = true;
                            out.push_str("\n\n```\n");
                        }
                        ("pre", true) => {
                            in_pre = false;
                            out.push_str("\n```\n\n");
                        }
                        ("a", false) => {
                            link_href = html_tag_attr(&raw_tag, "href");
                            if link_href.is_some() {
                                out.push('[');
                            }
                        }
                        ("a", true) => {
                            if let Some(href) = link_href.take() {
                                out.push_str("](");
                                out.push_str(&href);
                                out.push(')');
                            }
                        }
                        ("tr", false) => {
                            if !out.ends_with('\n') && !out.is_empty() {
                                out.push('\n');
                            }
                            table_cells = 0;
                        }
                        ("tr", true) => out.push('\n'),
                        ("td" | "th", false) => {
                            if table_cells > 0 {
                                out.push_str(" | ");
                            }
                            table_cells += 1;
                        }
                        ("blockquote", false) => {
                            if !out.ends_with("\n\n") && !out.is_empty() {
                                out.push_str("\n\n");
                            }
                            out.push_str("> ");
                        }
                        ("blockquote", true) => out.push_str("\n\n"),
                        ("hr", _) => out.push_str("\n\n---\n\n"),
                        ("img", false) => {
                            if let Some(alt) = html_tag_attr(&raw_tag, "alt")
                                && !alt.trim().is_empty()
                            {
                                out.push_str(&alt);
                            }
                        }
                        _ => {}
                    }
                }
                i += end + 1;
                continue;
            }
        }
        if skipping == 0 {
            let ch_len = html[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            let ch = html[i..].chars().next().unwrap_or(' ');
            if ch == '&' {
                if let Some(semi) = html[i..].find(';').filter(|s| *s < 12) {
                    let entity = &html[i + 1..i + semi];
                    let decoded = match entity {
                        "amp" => Some('&'),
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "quot" => Some('"'),
                        "apos" | "#39" => Some('\''),
                        "nbsp" => Some(' '),
                        _ => None,
                    };
                    if let Some(ch) = decoded {
                        out.push(ch);
                        i += semi + 1;
                        continue;
                    }
                }
            }
            if ch == '\r' {
                i += ch_len;
                continue;
            }
            if ch == '\n' && in_pre {
                out.push('\n');
            } else if ch == '\n' || ch == '\t' {
                out.push(' ');
            } else {
                out.push(ch);
            }
            i += ch_len;
        } else {
            i += 1;
        }
    }
    let mut cleaned = String::new();
    let mut blank = 0usize;
    for line in out.lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            blank += 1;
            if blank <= 1 && !cleaned.is_empty() {
                cleaned.push_str("\n\n");
            }
        } else {
            blank = 0;
            cleaned.push_str(line);
            cleaned.push('\n');
        }
    }
    cleaned.trim().to_owned()
}
