//! Agents' Markdown, rendered to HTML for the page to show.
//!
//! What's rendered comes from a model, which may have been led by text it read to write anything, so nothing in it may run, or reach anywhere, on the page's behalf.
//! Raw HTML is shown as the text it is, and links go only to addresses that can't run script.
//! Images are shown as links to them rather than loaded, since loading one would send its address, which could carry anything the model saw, to whoever it names without the user doing anything.

use pulldown_cmark::{CowStr, Event, LinkType, Options, Parser, Tag, TagEnd};
use pulldown_cmark_escape::{escape_href, escape_html};

/// `text` as HTML.
pub fn to_html(text: &str) -> String {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    // Whether each link or image open was written as a link, so its end closes one only if it was.
    // An image inside a link is left as its text, since a link can't hold another.
    let mut open = Vec::<bool>::new();
    let events = Parser::new_ext(text, options).map(|event| match event {
        Event::Html(html) | Event::InlineHtml(html) => Event::Text(html),
        // Raw HTML stands as a block of its own, its lines kept, as it was typed.
        Event::Start(Tag::HtmlBlock) => Event::InlineHtml(r#"<p class="raw">"#.into()),
        Event::End(TagEnd::HtmlBlock) => Event::InlineHtml("</p>\n".into()),
        // A reply is read as it was written, as chat apps show it, rather than as a document whose lines a writer wrapped by hand.
        Event::SoftBreak => Event::HardBreak,
        Event::Start(Tag::Link {
            link_type,
            dest_url,
            title,
            ..
        })
        | Event::Start(Tag::Image {
            link_type,
            dest_url,
            title,
            ..
        }) => {
            let tag = if !open.is_empty() {
                None
            } else {
                link(link_type, &dest_url, &title)
            };
            open.push(tag.is_some());
            match tag {
                Some(tag) => Event::InlineHtml(tag.into()),
                None => Event::Text(CowStr::Borrowed("")),
            }
        }
        Event::End(TagEnd::Link | TagEnd::Image) => match open.pop() {
            Some(true) => Event::InlineHtml("</a>".into()),
            _ => Event::Text(CowStr::Borrowed("")),
        },
        event => event,
    });
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, events);
    html
}

/// The opening tag of a link to `dest`, opened in a new tab so following it doesn't leave the app, or none if `dest` could run script.
fn link(link_type: LinkType, dest: &str, title: &str) -> Option<String> {
    let dest = match link_type {
        LinkType::Email => format!("mailto:{dest}"),
        _ => dest.to_owned(),
    };
    if !is_safe(&dest) {
        return None;
    }
    let mut open = String::from(r#"<a href=""#);
    escape_href(&mut open, &dest).ok()?;
    open.push('"');
    if !title.is_empty() {
        open.push_str(r#" title=""#);
        escape_html(&mut open, title).ok()?;
        open.push('"');
    }
    open.push_str(r#" target="_blank" rel="noopener noreferrer">"#);
    Some(open)
}

/// Whether following `dest` only fetches a page or starts an email.
///
/// An address with a colon anywhere is let through only with a scheme known to be safe, rather than the scheme being picked out of it, since browsers ignore characters such as tabs inside one, so `java\tscript:` would get past a check of the scheme alone.
fn is_safe(dest: &str) -> bool {
    let lower = dest.to_ascii_lowercase();
    !dest.contains(':')
        || ["http://", "https://", "mailto:"]
            .iter()
            .any(|s| lower.starts_with(s))
}

#[cfg(test)]
mod tests {
    use super::to_html;

    #[test]
    fn links_only_to_safe_addresses() {
        for dest in [
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "data:text/html,hi",
            "vbscript:x",
            "<java\tscript:alert(1)>",
        ] {
            assert_eq!(to_html(&format!("[x]({dest})")), "<p>x</p>\n", "{dest:?}");
        }
        for dest in [
            "https://example.com/a?b#c",
            "HTTP://example.com",
            "mailto:a@b.c",
            "#top",
            "notes/plan",
        ] {
            assert!(
                to_html(&format!("[x]({dest})")).contains("<a href="),
                "{dest:?}"
            );
        }
    }

    #[test]
    fn shows_raw_html_and_images_without_running_or_loading_them() {
        assert_eq!(
            to_html("<script>alert(1)</script>\n\nhi <img src=x onerror=alert(1)>"),
            "<p class=\"raw\">&lt;script&gt;alert(1)&lt;/script&gt;\n</p>\n<p>hi &lt;img src=x onerror=alert(1)&gt;</p>\n"
        );
        assert_eq!(
            to_html("![a \"cat\"](https://example.com/cat.png \"the <cat>\")"),
            "<p><a href=\"https://example.com/cat.png\" title=\"the &lt;cat&gt;\" target=\"_blank\" rel=\"noopener noreferrer\">a \"cat\"</a></p>\n"
        );
    }

    #[test]
    fn links_an_image_inside_a_link_only_once() {
        assert_eq!(
            to_html("[![a](https://example.com/i.png)](https://example.com/l)"),
            "<p><a href=\"https://example.com/l\" target=\"_blank\" rel=\"noopener noreferrer\">a</a></p>\n"
        );
        assert_eq!(to_html("[![a](javascript:x)](javascript:y)"), "<p>a</p>\n");
        assert_eq!(
            to_html("[![a](https://example.com/i.png)](javascript:y)"),
            "<p>a</p>\n"
        );
    }

    #[test]
    fn links_email_autolinks_with_mailto() {
        assert!(to_html("<a@b.c>").contains(r#"href="mailto:a@b.c""#));
    }
}
