//! Read the shape of a directive, independently of the provider's vocabulary.
//! Annotation values are data. Never pass them through as Markdown or commands.
use std::{collections::BTreeMap, path::Path};
use url::Url;

use super::{escape_label, file_link};

fn identifier(input: &str) -> Option<(&str, &str)> {
    let end = input
        .bytes()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        .count();
    let (name, tail) = input.split_at(end);
    name.starts_with(|c: char| c.is_ascii_alphabetic())
        .then_some((name, tail))
}

/// Once the opening brace arrives the name is unambiguous. Before that, only
/// suppress the established completion prefix to preserve prose ending in "::".
pub(super) fn incomplete(line: &str) -> bool {
    let line = line.strip_suffix('…').unwrap_or(line);
    if line.starts_with(super::BROWSER_PARTIAL) && super::BROWSER_COMPLETE.starts_with(line) {
        return true;
    }
    line.strip_prefix("::")
        .and_then(identifier)
        .is_some_and(|(_, rest)| rest.starts_with('{') && !rest.contains('}'))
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

fn preview(kind: &str, fields: &Fields<'_>) -> String {
    // A path or URL often describes where work happened. Only explicit source
    // citations should create an action in the transcript.
    if fields.get("purpose").is_some_and(|p| p == "source")
        && let Some(path) = fields.get("path").map(Path::new)
    {
        let label = path
            .extension()
            .and_then(|ext| ext.to_str())
            .filter(|ext| ext.len() <= 8 && ext.bytes().all(|b| b.is_ascii_alphanumeric()))
            .map(|ext| ext.to_ascii_uppercase())
            .unwrap_or_else(|| "File".into());
        if let Some(link) = file_link(path, &label) {
            return link;
        }
    }
    let title = ["title", "caption", "alt", "label", "status", "description"]
        .into_iter()
        .find_map(|key| fields.get(key).map(|s| s.trim()).filter(|s| !s.is_empty()));
    if let Some(title) = title {
        return format!("_{}_", escape_label(title));
    }
    let name = kind.replace(['-', '_'], " ");
    let mut chars = name.trim().chars();
    let label = match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => "Activity".to_string(),
    };
    let host = fields
        .get("url")
        .or_else(|| fields.get("href"))
        .and_then(|raw| Url::parse(raw).ok())
        .filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
        })
        .and_then(|url| url.host_str().map(str::to_owned));
    if let Some(host) = host {
        return format!("_{label} · {}_", escape_label(&host));
    }
    if let Some(file) = fields
        .get("path")
        .and_then(|p| Path::new(p).file_name())
        .and_then(|s| s.to_str())
    {
        return format!("_{label} · {}_", escape_label(file));
    }
    format!("_{label}_")
}

pub(super) fn artifact(kind: &str, payload: &str) -> String {
    let label = match kind {
        "visualize" => "Visualization",
        _ => kind,
    };
    let Ok(serde_json::Value::Object(object)) = serde_json::from_str(payload) else {
        return format!("_{label} unavailable here._");
    };
    let fields = object
        .iter()
        .filter_map(|(k, v)| {
            let value = v.as_str()?;
            (!value.chars().any(char::is_control)).then(|| (k.as_str(), value.to_owned()))
        })
        .collect();
    preview(label, &fields)
}

pub(super) fn render(line: &str, at: usize) -> Option<(usize, String)> {
    let before = &line[..at];
    if before.ends_with(|c: char| c.is_alphanumeric() || matches!(c, ':' | '_' | '\\')) {
        return None;
    }
    let input = &line[at..];
    let rest = input.strip_prefix(':')?;

    let (kind, rest) = identifier(rest.strip_prefix(':').unwrap_or(rest))?;
    let (attrs, tail) = fields(rest.strip_prefix('{')?)?;
    if before.trim_start().starts_with('>') {
        return None;
    }
    Some((input.len() - tail.len(), preview(kind, &attrs)))
}
