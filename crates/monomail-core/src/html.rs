//! Mail HTML made safe to show: no scripts, forms or frames, and nothing
//! fetched from the network until the user allows it, so a sender can't tell
//! when, where or whether a message was read. Also HTML as plain text for
//! snippets, replies and search, and as simple blocks for a reader that draws
//! its own text.

use std::collections::{HashMap, HashSet};

/// What happens to images and styles from the network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Remote {
    Block,
    Allow,
}

/// A message's HTML, ready to show.
#[derive(Clone, Debug, PartialEq)]
pub struct Clean {
    pub html: String,
    /// How many remote images or styles were held back.
    pub blocked: usize,
    /// Links to known trackers and 1×1 pixels that were removed even with
    /// remote content allowed.
    pub trackers: usize,
}

/// Hosts that serve tracking pixels and nothing a reader needs.
const TRACKERS: &[&str] = &[
    "mailtrack.io",
    "list-manage.com/track",
    "sendgrid.net/wf/open",
    "mandrillapp.com/track",
    "mailchimp.com/track",
    "hubspotemail.net",
    "t.sidekickopen",
    "pixel.",
    "/open.gif",
    "/track/open",
    "email.mg.",
    "ct.sendgrid.net",
    "links.e.",
    "mltrk.io",
    "superhuman.com",
    "getnotify.com",
    "bananatag.com",
];

fn is_tracker(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    TRACKERS.iter().any(|t| lower.contains(t))
}

/// Sanitizes `html`. `cids` maps a `cid:` id to the `data:` URL of the part
/// it names.
pub fn sanitize(html: &str, remote: Remote, cids: &HashMap<String, String>) -> Clean {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    let blocked = Arc::new(AtomicUsize::new(0));
    let trackers = Arc::new(AtomicUsize::new(0));
    let tiny: HashSet<&str> = ["0", "1", "1px", "0px"].into_iter().collect();
    // A 1×1 image is a pixel whatever its host.
    let pixels: HashSet<String> = pixel_srcs(html, &tiny)
        .into_iter()
        .map(String::from)
        .collect();
    let cids = cids.clone();
    let (counted_blocked, counted_trackers) = (blocked.clone(), trackers.clone());
    let mut builder = ammonia::Builder::default();
    builder
        .add_tags([
            "center", "font", "table", "tbody", "thead", "tfoot", "tr", "td", "th", "caption",
            "col", "colgroup",
        ])
        .add_generic_attributes([
            "style",
            "class",
            "align",
            "valign",
            "width",
            "height",
            "bgcolor",
            "color",
            "dir",
            "border",
            "cellpadding",
            "cellspacing",
            "face",
            "size",
        ])
        .add_tag_attributes("img", ["src", "alt", "width", "height"])
        .add_tag_attributes("a", ["href", "title"])
        .add_url_schemes(["cid", "data", "mailto", "tel"])
        .link_rel(Some("noopener noreferrer"))
        .attribute_filter(move |element, attribute, value| {
            let (blocked, trackers) = (&counted_blocked, &counted_trackers);
            match (element, attribute) {
                ("img", "src") => {
                    let trimmed = value.trim();
                    if let Some(cid) = trimmed.strip_prefix("cid:") {
                        return cids
                            .get(cid.trim_matches(['<', '>']))
                            .map(|url| url.clone().into());
                    }
                    if trimmed.starts_with("data:") {
                        return Some(value.into());
                    }
                    if is_tracker(trimmed) || pixels.contains(trimmed) {
                        trackers.fetch_add(1, Relaxed);
                        return None;
                    }
                    match remote {
                        Remote::Allow => Some(value.into()),
                        Remote::Block => {
                            blocked.fetch_add(1, Relaxed);
                            None
                        }
                    }
                }
                (_, "style") => {
                    // `url(...)` in a style fetches as an image would.
                    if value.contains("url(") {
                        match remote {
                            Remote::Allow if !is_tracker(value) => Some(value.into()),
                            _ => {
                                blocked.fetch_add(1, Relaxed);
                                Some(strip_urls(value).into())
                            }
                        }
                    } else {
                        Some(value.into())
                    }
                }
                _ => Some(value.into()),
            }
        });
    // ammonia keeps `<style>` out by default; mail lays itself out with it,
    // so keep it as text after removing anything that fetches.
    let styles = collect_styles(html, remote, &blocked);
    let body = builder.clean(html).to_string();
    Clean {
        html: format!("{styles}{body}"),
        blocked: blocked.load(Relaxed),
        trackers: trackers.load(Relaxed),
    }
}

fn strip_urls(style: &str) -> String {
    let mut out = String::new();
    let mut rest = style;
    while let Some(at) = rest.find("url(") {
        out.push_str(&rest[..at]);
        rest = rest[at..].find(')').map_or("", |end| &rest[at + end + 1..]);
        out.push_str("none");
    }
    out.push_str(rest);
    out
}

fn collect_styles(html: &str, remote: Remote, blocked: &std::sync::atomic::AtomicUsize) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::new();
    let mut from = 0;
    while let Some(open) = lower[from..].find("<style") {
        let open = from + open;
        let Some(body) = lower[open..].find('>').map(|i| open + i + 1) else {
            break;
        };
        let Some(close) = lower[body..].find("</style>").map(|i| body + i) else {
            break;
        };
        let css = &html[body..close];
        let css = if css.contains("url(") || css.contains("@import") {
            match remote {
                Remote::Allow => css.replace("@import", "/* @import */"),
                Remote::Block => {
                    blocked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    strip_urls(&css.replace("@import", "/* @import */"))
                }
            }
        } else {
            css.to_string()
        };
        // No closing tag can be smuggled in: the text ends at the first one.
        out.push_str("<style>");
        out.push_str(&css.replace('<', ""));
        out.push_str("</style>");
        from = close + 8;
    }
    out
}

/// The `src` of every `<img>` declared 1×1 or smaller.
fn pixel_srcs<'a>(html: &'a str, tiny: &HashSet<&str>) -> HashSet<&'a str> {
    let mut out = HashSet::new();
    for tag in tags(html) {
        if !tag.name.eq_ignore_ascii_case("img") {
            continue;
        }
        let small = |name| tag.attr(name).is_some_and(|v| tiny.contains(v.trim()));
        if small("width")
            && small("height")
            && let Some(src) = tag.attr("src")
        {
            out.insert(src.trim());
        }
    }
    out
}

/// A start tag, read loosely.
struct Tag<'a> {
    name: &'a str,
    attrs: &'a str,
}

impl<'a> Tag<'a> {
    fn attr(&self, name: &str) -> Option<&'a str> {
        let lower = self.attrs.to_ascii_lowercase();
        let mut from = 0;
        while let Some(at) = lower[from..].find(name) {
            let at = from + at;
            from = at + name.len();
            let before_ok = at == 0 || lower.as_bytes()[at - 1].is_ascii_whitespace();
            let rest = self.attrs[from..].trim_start();
            if !before_ok || !rest.starts_with('=') {
                continue;
            }
            let rest = rest[1..].trim_start();
            return Some(match rest.chars().next() {
                Some(q @ ('"' | '\'')) => rest[1..].split(q).next().unwrap_or(""),
                _ => rest
                    .split(|c: char| c.is_whitespace() || c == '>')
                    .next()
                    .unwrap_or(""),
            });
        }
        None
    }
}

fn tags(html: &str) -> impl Iterator<Item = Tag<'_>> {
    html.split('<').skip(1).filter_map(|chunk| {
        let end = chunk.find('>')?;
        let inner = &chunk[..end];
        let name_end = inner
            .find(|c: char| c.is_whitespace() || c == '/')
            .unwrap_or(inner.len());
        let name = &inner[..name_end];
        (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric())).then(|| Tag {
            name,
            attrs: &inner[name_end..],
        })
    })
}

/// A piece of text with its look, for a reader that draws its own.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub mono: bool,
    pub link: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Paragraph(Vec<Span>),
    Heading(u8, Vec<Span>),
    /// A list item, `depth` lists deep, with its marker.
    Item {
        depth: u8,
        marker: String,
        spans: Vec<Span>,
    },
    Quote(Vec<Span>),
    Code(String),
    Image {
        src: String,
        alt: String,
    },
    Rule,
}

const BLOCK_TAGS: &[&str] = &[
    "p",
    "div",
    "br",
    "tr",
    "table",
    "li",
    "ul",
    "ol",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "blockquote",
    "pre",
    "hr",
    "center",
    "section",
    "article",
    "header",
    "footer",
    "td",
    "th",
];

/// Decodes the entities mail uses.
pub fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let Some(end) = rest[..rest.len().min(12)].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let name = &rest[1..end];
        let decoded = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "nbsp" | "#160" => Some(' '),
            "mdash" => Some('—'),
            "ndash" => Some('–'),
            "hellip" => Some('…'),
            "rsquo" => Some('’'),
            "lsquo" => Some('‘'),
            "rdquo" => Some('”'),
            "ldquo" => Some('“'),
            "copy" => Some('©'),
            "reg" => Some('®'),
            "trade" => Some('™'),
            "zwnj" | "#8204" | "#847" | "zwj" => Some('\u{200b}'),
            _ => name.strip_prefix('#').and_then(|n| {
                let n = match n.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                    None => n.parse().ok()?,
                };
                char::from_u32(n)
            }),
        };
        match decoded {
            Some('\u{200b}') => {}
            Some(c) => out.push(c),
            None => out.push_str(&rest[..=end]),
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

/// One token of HTML.
enum Token<'a> {
    Text(&'a str),
    Open(&'a str, &'a str),
    Close(&'a str),
}

fn tokenize(html: &str) -> Vec<Token<'_>> {
    let mut out = Vec::new();
    let mut rest = html;
    while !rest.is_empty() {
        match rest.find('<') {
            Some(0) => {
                if rest.starts_with("<!--") {
                    rest = rest.find("-->").map_or("", |end| &rest[end + 3..]);
                    continue;
                }
                let Some(end) = rest.find('>') else {
                    out.push(Token::Text(rest));
                    break;
                };
                let inner = &rest[1..end];
                rest = &rest[end + 1..];
                if let Some(name) = inner.strip_prefix('/') {
                    out.push(Token::Close(name.trim()));
                } else if !inner.starts_with('!') && !inner.starts_with('?') {
                    let inner = inner.trim_end_matches('/');
                    let split = inner.find(char::is_whitespace).unwrap_or(inner.len());
                    let name = &inner[..split];
                    // Script, style and head hold no text to read.
                    if ["script", "style", "head", "title"]
                        .iter()
                        .any(|t| name.eq_ignore_ascii_case(t))
                    {
                        let close = format!("</{}", name.to_ascii_lowercase());
                        let lower = rest.to_ascii_lowercase();
                        rest = lower.find(&close).map_or("", |at| {
                            let after = &rest[at..];
                            after.find('>').map_or("", |e| &after[e + 1..])
                        });
                        continue;
                    }
                    out.push(Token::Open(name, &inner[split..]));
                }
            }
            Some(at) => {
                out.push(Token::Text(&rest[..at]));
                rest = &rest[at..];
            }
            None => {
                out.push(Token::Text(rest));
                break;
            }
        }
    }
    out
}

/// `html` as plain text: blocks on their own lines, links' text only.
pub fn to_text(html: &str) -> String {
    let mut out = String::new();
    let mut pre = false;
    for token in tokenize(html) {
        match token {
            Token::Text(text) => {
                let text = decode_entities(text);
                if pre {
                    out.push_str(&text);
                } else {
                    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !collapsed.is_empty() {
                        if text.starts_with(char::is_whitespace)
                            && !out.ends_with(['\n', ' '])
                            && !out.is_empty()
                        {
                            out.push(' ');
                        }
                        out.push_str(&collapsed);
                        if text.ends_with(char::is_whitespace) {
                            out.push(' ');
                        }
                    }
                }
            }
            Token::Open(name, _) | Token::Close(name) => {
                let lower = name.to_ascii_lowercase();
                if lower == "pre" {
                    pre = matches!(token, Token::Open(..));
                }
                if lower == "li" && matches!(token, Token::Open(..)) {
                    newline(&mut out);
                    out.push_str("• ");
                } else if lower == "td" || lower == "th" {
                    if matches!(token, Token::Close(_)) && !out.ends_with(['\n', ' ']) {
                        out.push(' ');
                    }
                } else if BLOCK_TAGS.contains(&lower.as_str()) {
                    newline(&mut out);
                }
            }
        }
    }
    let mut text = String::new();
    let mut blank = 0;
    for line in out.lines().map(str::trim_end) {
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 || text.is_empty() {
                continue;
            }
        } else {
            blank = 0;
        }
        text.push_str(line.trim_start_matches(' '));
        text.push('\n');
    }
    text.trim_end().to_string()
}

fn newline(out: &mut String) {
    while out.ends_with(' ') {
        out.pop();
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

/// `html` as blocks to draw.
pub fn to_blocks(html: &str) -> Vec<Block> {
    #[derive(Default)]
    struct State {
        blocks: Vec<Block>,
        spans: Vec<Span>,
        bold: u32,
        italic: u32,
        mono: u32,
        link: Vec<Option<String>>,
        heading: Option<u8>,
        quote: u32,
        lists: Vec<(bool, u32)>,
        item: Option<String>,
        pre: Option<String>,
    }
    impl State {
        fn flush(&mut self) {
            let spans: Vec<Span> = std::mem::take(&mut self.spans);
            let has_text = spans.iter().any(|s| !s.text.trim().is_empty());
            if let Some(marker) = self.item.take() {
                if has_text {
                    self.blocks.push(Block::Item {
                        depth: self.lists.len().saturating_sub(1) as u8,
                        marker,
                        spans: trim(spans),
                    });
                }
                return;
            }
            if !has_text {
                return;
            }
            let spans = trim(spans);
            self.blocks.push(if let Some(level) = self.heading {
                Block::Heading(level, spans)
            } else if self.quote > 0 {
                Block::Quote(spans)
            } else {
                Block::Paragraph(spans)
            });
        }
        fn push(&mut self, text: &str) {
            if text.is_empty() {
                return;
            }
            let link = self.link.last().cloned().flatten();
            let (bold, italic, mono) = (
                self.bold > 0 || self.heading.is_some(),
                self.italic > 0,
                self.mono > 0,
            );
            if let Some(last) = self.spans.last_mut()
                && last.bold == bold
                && last.italic == italic
                && last.mono == mono
                && last.link == link
            {
                last.text.push_str(text);
                return;
            }
            self.spans.push(Span {
                text: text.into(),
                bold,
                italic,
                mono,
                link,
            });
        }
    }
    fn trim(mut spans: Vec<Span>) -> Vec<Span> {
        if let Some(first) = spans.first_mut() {
            first.text = first.text.trim_start().to_string();
        }
        if let Some(last) = spans.last_mut() {
            last.text = last.text.trim_end().to_string();
        }
        spans.retain(|s| !s.text.is_empty());
        spans
    }
    let mut s = State::default();
    for token in tokenize(html) {
        match token {
            Token::Text(text) => {
                let text = decode_entities(text);
                if let Some(pre) = &mut s.pre {
                    pre.push_str(&text);
                    continue;
                }
                let mut collapsed = String::new();
                let mut space = false;
                for c in text.chars() {
                    if c.is_whitespace() {
                        space = true;
                    } else {
                        if space
                            && (!collapsed.is_empty()
                                || s.spans.last().is_some_and(|l| !l.text.ends_with(' ')))
                        {
                            collapsed.push(' ');
                        }
                        space = false;
                        collapsed.push(c);
                    }
                }
                if space && !collapsed.is_empty() {
                    collapsed.push(' ');
                }
                s.push(&collapsed);
            }
            Token::Open(name, attrs) => match name.to_ascii_lowercase().as_str() {
                "b" | "strong" => s.bold += 1,
                "i" | "em" => s.italic += 1,
                "code" | "tt" => s.mono += 1,
                "a" => {
                    let tag = Tag { name, attrs };
                    s.link.push(tag.attr("href").map(decode_entities));
                }
                "br" => {
                    if let Some(pre) = &mut s.pre {
                        pre.push('\n');
                    } else {
                        s.push("\n");
                    }
                }
                "img" => {
                    let tag = Tag { name, attrs };
                    if let Some(src) = tag.attr("src") {
                        s.flush();
                        s.blocks.push(Block::Image {
                            src: decode_entities(src),
                            alt: tag.attr("alt").map(decode_entities).unwrap_or_default(),
                        });
                    }
                }
                "hr" => {
                    s.flush();
                    s.blocks.push(Block::Rule);
                }
                "pre" => {
                    s.flush();
                    s.pre = Some(String::new());
                }
                "blockquote" => {
                    s.flush();
                    s.quote += 1;
                }
                "ul" | "ol" => {
                    s.flush();
                    s.lists.push((name.eq_ignore_ascii_case("ol"), 0));
                }
                "li" => {
                    s.flush();
                    let marker = match s.lists.last_mut() {
                        Some((true, n)) => {
                            *n += 1;
                            format!("{n}.")
                        }
                        _ => "•".into(),
                    };
                    s.item = Some(marker);
                }
                h if h.len() == 2 && h.starts_with('h') && h.as_bytes()[1].is_ascii_digit() => {
                    s.flush();
                    s.heading = Some(h.as_bytes()[1] - b'0');
                }
                other if BLOCK_TAGS.contains(&other) => s.flush(),
                _ => {}
            },
            Token::Close(name) => match name.to_ascii_lowercase().as_str() {
                "b" | "strong" => s.bold = s.bold.saturating_sub(1),
                "i" | "em" => s.italic = s.italic.saturating_sub(1),
                "code" | "tt" => s.mono = s.mono.saturating_sub(1),
                "a" => {
                    s.link.pop();
                }
                "pre" => {
                    if let Some(code) = s.pre.take() {
                        s.blocks.push(Block::Code(code.trim_end().to_string()));
                    }
                }
                "blockquote" => {
                    s.flush();
                    s.quote = s.quote.saturating_sub(1);
                }
                "ul" | "ol" => {
                    s.flush();
                    s.lists.pop();
                }
                h if h.len() == 2 && h.starts_with('h') && h.as_bytes()[1].is_ascii_digit() => {
                    s.flush();
                    s.heading = None;
                }
                other if BLOCK_TAGS.contains(&other) => s.flush(),
                _ => {}
            },
        }
    }
    s.flush();
    s.blocks
}

/// Plain text as blocks: paragraphs at blank lines, `>` lines as quotes.
pub fn text_to_blocks(text: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut paragraph: Vec<&str> = Vec::new();
    let mut quote: Vec<&str> = Vec::new();
    let flush = |lines: &mut Vec<&str>, blocks: &mut Vec<Block>, quoted: bool| {
        if lines.is_empty() {
            return;
        }
        let spans = linkify(&lines.join("\n"));
        blocks.push(if quoted {
            Block::Quote(spans)
        } else {
            Block::Paragraph(spans)
        });
        lines.clear();
    };
    for line in text.lines() {
        if let Some(q) = line.strip_prefix('>') {
            flush(&mut paragraph, &mut blocks, false);
            quote.push(q.strip_prefix(' ').unwrap_or(q));
        } else if line.trim().is_empty() {
            flush(&mut paragraph, &mut blocks, false);
            flush(&mut quote, &mut blocks, true);
        } else {
            flush(&mut quote, &mut blocks, true);
            paragraph.push(line);
        }
    }
    flush(&mut paragraph, &mut blocks, false);
    flush(&mut quote, &mut blocks, true);
    blocks
}

/// Splits `text` into spans with its URLs as links.
pub fn linkify(text: &str) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut plain = String::new();
    let words = text.split_inclusive(char::is_whitespace);
    for word in words {
        let bare = word.trim_end();
        let url = bare.trim_end_matches(['.', ',', ')', ';', ':', '!', '?']);
        if url.starts_with("https://") || url.starts_with("http://") || url.starts_with("mailto:") {
            if !plain.is_empty() {
                spans.push(Span {
                    text: std::mem::take(&mut plain),
                    ..Span::default()
                });
            }
            spans.push(Span {
                text: url.into(),
                link: Some(url.into()),
                ..Span::default()
            });
            plain.push_str(&word[url.len()..]);
        } else {
            plain.push_str(word);
        }
    }
    if !plain.is_empty() {
        spans.push(Span {
            text: plain,
            ..Span::default()
        });
    }
    spans
}

/// `text` as HTML, for a reply that quotes a plain message.
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_images_are_blocked_and_counted_until_allowed() {
        let html = r#"<p onclick="x()">Hi<script>alert(1)</script><img src="https://cdn.x.com/a.png"><img src="cid:logo"></p>"#;
        let cids = HashMap::from([("logo".to_string(), "data:image/png;base64,AA".to_string())]);
        let clean = sanitize(html, Remote::Block, &cids);
        assert!(!clean.html.contains("script"));
        assert!(!clean.html.contains("onclick"));
        assert!(!clean.html.contains("cdn.x.com"));
        assert!(clean.html.contains("data:image/png;base64,AA"));
        assert_eq!(clean.blocked, 1);
        let allowed = sanitize(html, Remote::Allow, &cids);
        assert!(allowed.html.contains("cdn.x.com"));
        assert_eq!(allowed.blocked, 0);
    }

    #[test]
    fn tracking_pixels_go_even_with_remote_content_allowed() {
        let html = r#"<img src="https://t.example.com/o.gif" width="1" height="1"><img src="https://mailtrack.io/x">"#;
        let clean = sanitize(html, Remote::Allow, &HashMap::new());
        assert_eq!(clean.trackers, 2);
        assert!(!clean.html.contains("example.com/o.gif"));
    }

    #[test]
    fn styles_keep_their_rules_but_not_their_urls() {
        let html = "<style>p{color:red;background:url(https://x/y.png)}</style><p>Hi</p>";
        let clean = sanitize(html, Remote::Block, &HashMap::new());
        assert!(clean.html.contains("color:red"));
        assert!(!clean.html.contains("https://x/y.png"));
    }

    #[test]
    fn html_reads_as_text_with_lines_for_blocks() {
        let html = "<html><head><title>T</title><style>p{}</style></head><body><p>Hello&nbsp;<b>there</b></p><ul><li>One</li><li>Two</li></ul><div>Bye &amp; thanks</div></body></html>";
        assert_eq!(to_text(html), "Hello there\n• One\n• Two\nBye & thanks");
    }

    #[test]
    fn html_becomes_blocks_with_links_and_marks() {
        let blocks = to_blocks(
            r#"<h1>Title</h1><p>Go <a href="https://x.org?a=1&amp;b=2">here</a> <i>now</i></p><ol><li>a</li><li>b</li></ol><blockquote>q</blockquote>"#,
        );
        assert_eq!(blocks.len(), 5);
        assert!(matches!(&blocks[0], Block::Heading(1, s) if s[0].text == "Title"));
        let Block::Paragraph(spans) = &blocks[1] else {
            panic!()
        };
        assert_eq!(spans[1].link.as_deref(), Some("https://x.org?a=1&b=2"));
        assert!(spans[2].text.contains("now") && spans[2].italic);
        assert!(matches!(&blocks[3], Block::Item { marker, .. } if marker == "2."));
        assert!(matches!(&blocks[4], Block::Quote(_)));
    }

    #[test]
    fn plain_text_finds_its_links_and_quotes() {
        let blocks = text_to_blocks("See https://x.org/a.\n\n> quoted\n> more\nback");
        let Block::Paragraph(spans) = &blocks[0] else {
            panic!()
        };
        assert_eq!(spans[1].link.as_deref(), Some("https://x.org/a"));
        assert_eq!(spans[2].text, ".");
        assert!(matches!(&blocks[1], Block::Quote(s) if s[0].text == "quoted\nmore"));
    }
}
