//! Markdown to HTML that cannot run or fetch anything: raw HTML is shown as text, images
//! become their description, and only ordinary links survive.
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd, html};

fn safe(url: &str) -> bool {
    let url = url.to_ascii_lowercase();
    ["https://", "http://", "mailto:"]
        .iter()
        .any(|scheme| url.starts_with(scheme))
}

pub(crate) fn render(source: &str) -> String {
    let mut links = Vec::new();
    let events = Parser::new_ext(
        source,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH,
    )
    .filter_map(|event| match event {
        Event::Html(text) | Event::InlineHtml(text) => Some(Event::Text(text)),
        Event::Start(Tag::HtmlBlock) | Event::End(TagEnd::HtmlBlock) => None,
        Event::Start(Tag::Image { .. }) => Some(Event::Text("[image: ".into())),
        Event::End(TagEnd::Image) => Some(Event::Text("]".into())),
        Event::Start(Tag::Link { ref dest_url, .. }) => {
            let keep = safe(dest_url);
            links.push(keep);
            keep.then_some(event)
        }
        Event::End(TagEnd::Link) => links.pop().unwrap_or(false).then_some(event),
        other => Some(other),
    });
    let mut out = String::new();
    html::push_html(&mut out, events);
    out
}

#[cfg(test)]
mod tests {
    use super::render;

    #[test]
    fn hostile_markdown_stays_inert() {
        let out = render(
            "<script>alert(1)</script>\n\n<img src=x onerror=a()> hi <b onclick=a()>b</b>\n\n\
             [a](javascript:alert(1)) [b](JaVaScRiPt:x) [c](data:text/html,x) [d](/api/stream)\n\n\
             ![track](https://evil.example/pixel.png)\n\n\
             [ok](https://example.com/?q=\"><script>) <https://example.org>\n\n\
             ```\"><script>\n<i>\n```",
        );
        for bad in [
            "<script",
            "<img",
            "<b ",
            "<i>",
            "javascript:",
            "data:",
            "href=\"/",
        ] {
            assert!(!out.to_ascii_lowercase().contains(bad), "{bad}: {out}");
        }
        assert!(out.contains("href=\"https://example.org\""));
        assert!(out.contains("[image: track]"));
    }
}
