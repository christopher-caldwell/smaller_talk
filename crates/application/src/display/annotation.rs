//! Read the shape of a directive, independently of the provider's vocabulary.
//! Annotation values are data. Never pass them through as Markdown or commands.
use std::{collections::BTreeMap, path::Path};
use url::{Url, form_urlencoded};

use super::{escape_label, file_link};

const DETAILS: &str = "#smaller-talk-details?";

/// Decode only inert text for the desktop details dialog.
pub fn annotation_details(target: &str) -> Option<String> {
    let query = target.strip_prefix(DETAILS)?;
    let fields = form_urlencoded::parse(query.as_bytes())
        .map(|(key, value)| format!("{key}: {value}"))
        .collect::<Vec<_>>();
    (!fields.is_empty()).then(|| fields.join("\n"))
}

fn identifier(input: &str) -> Option<(&str, &str)> {
    let end = input
        .bytes()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        .count();
    let (name, tail) = input.split_at(end);
    name.starts_with(|c: char| c.is_ascii_alphabetic())
        .then_some((name, tail))
}

fn value(input: &str) -> Option<(String, &str)> {
    // Some providers use typographic quotes. JSON strings handle escaped quotes and braces.
    if let Some(rest) = input.strip_prefix('“') {
        let (text, tail) = rest.split_once('”')?;
        return Some((text.to_owned(), tail));
    }
    if let Some(rest) = input.strip_prefix('\'') {
        let (text, tail) = rest.split_once('\'')?;
        return Some((text.to_owned(), tail));
    }
    let mut stream = serde_json::Deserializer::from_str(input).into_iter::<serde_json::Value>();
    let field = stream.next()?.ok()?;
    let text = match field {
        serde_json::Value::String(text) => text,
        other => other.to_string(),
    };
    Some((text, &input[stream.byte_offset()..]))
}

type Fields<'a> = BTreeMap<&'a str, String>;

fn fields(mut rest: &str) -> Option<(Fields<'_>, &str)> {
    let mut fields = Fields::new();
    loop {
        rest = rest.trim_start();
        if let Some(tail) = rest.strip_prefix('}') {
            return (!fields.is_empty()).then_some((fields, tail));
        }
        let (key, tail) = if let Some(quoted) = rest.strip_prefix('"') {
            let (key, tail) = identifier(quoted)?;
            (key, tail.strip_prefix('"')?)
        } else {
            identifier(rest)?
        };
        let tail = tail.trim_start().strip_prefix(['=', ':'])?;
        let (text, tail) = value(tail.trim_start())?;
        if text.chars().any(char::is_control) || fields.insert(key, text).is_some() {
            return None;
        }
        rest = tail.trim_start();
        if let Some(next) = rest.strip_prefix(',') {
            rest = next;
        } else if rest.len() == tail.len() && !rest.starts_with('}') {
            return None;
        }
    }
}

fn preview(kind: &str, fields: &Fields<'_>) -> Option<String> {
    if let Some(path) = fields.get("path") {
        let path = Path::new(path);
        let label = path
            .extension()
            .and_then(|ext| ext.to_str())
            .filter(|ext| ext.len() <= 8 && ext.bytes().all(|b| b.is_ascii_alphanumeric()))
            .map(|ext| ext.to_ascii_uppercase())
            .unwrap_or_else(|| "File".into());
        return file_link(path, &label);
    }
    let title = ["title", "status", "label"]
        .into_iter()
        .find_map(|key| fields.get(key).map(|s| s.trim()).filter(|s| !s.is_empty()));
    if let Some(raw) = fields.get("url").or_else(|| fields.get("href")) {
        let url = Url::parse(raw).ok()?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return None;
        }
        let host = url.host_str()?;
        let label = match title {
            Some(title) => format!("{} · {}", escape_label(title), escape_label(host)),
            None => escape_label(host),
        };
        return Some(format!(
            "[{label}](<{}>)",
            url.as_str().replace('&', "&amp;")
        ));
    }
    if let Some(title) = title {
        return Some(format!("_{}_", escape_label(title)));
    }
    let query = form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .finish();
    let label = kind.replace(['-', '_'], " ");
    Some(format!(
        "[{} · Details](<{DETAILS}{}>)",
        escape_label(&label),
        query.replace('&', "&amp;")
    ))
}

pub(super) fn render(line: &str, at: usize) -> Option<(usize, String)> {
    let before = &line[..at];
    if before.ends_with(|c: char| c.is_alphanumeric() || matches!(c, ':' | '_' | '\\')) {
        return None;
    }
    let input = &line[at..];
    let rest = input.strip_prefix(':')?;
    let block = rest.starts_with(':');
    let (kind, rest) = identifier(rest.strip_prefix(':').unwrap_or(rest))?;
    let (attrs, tail) = fields(rest.strip_prefix('{')?)?;
    // Block directives occupy their own line. Don't reinterpret quoted examples in prose.
    if block && (!before.trim().is_empty() || !tail.trim().is_empty()) {
        return None;
    }
    Some((input.len() - tail.len(), preview(kind, &attrs)?))
}
