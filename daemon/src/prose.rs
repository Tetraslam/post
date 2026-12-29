//! Turn an email body into the words its author wrote, as plain readable text.
//!
//! One path for every message, so odd cases are fixed here once instead of where they show up:
//!
//! 1. Prefer the HTML part. It says what is a link, what is a picture and what is quoted history,
//!    which the `text/plain` alternative has usually flattened into noise (`label<https://…>`,
//!    `[cid:…]`, a tracking address forty characters wide).
//! 2. Walk the HTML and keep text only: links become their label, pictures vanish, hidden blocks
//!    and quoted history are dropped.
//! 3. Tidy whatever text we ended with, whichever part it came from: unwrap link-protection
//!    addresses, drop picture placeholders, shorten addresses nobody reads, settle the blank lines.
//! 4. Cut quoted history that only shows as text ("On … wrote:", "From: … Sent: …").

use crate::model::{strip_quotes, truncate_chars};

use ego_tree::NodeRef;
use scraper::{Html, Node};

/// Raise this when the cleaner changes what it produces: stored messages are remade to match.
pub const VERSION: i64 = 5;

/// A link in the readable body: where its words are, and where it really goes.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LinkRef {
    /// Byte range in the cleaned body.
    pub start: usize,
    pub end: usize,
    /// The real address, with any link-protection wrapper taken off.
    pub url: String,
}

/// How a stretch of the readable body was set by its author: bold, italic, a heading, centred.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MarkRef {
    /// Byte range in the cleaned body.
    pub start: usize,
    pub end: usize,
    /// `b`, `i`, `u`, `s`, `code`, `h1`, `h2`, `h3`, `big`, `small` or `center`.
    pub kind: String,
}

/// Everything the cleaner makes of one message.
#[derive(Debug, Clone, Default)]
pub struct Cleaned {
    pub body: String,
    /// First line of the quoted history, when there was any.
    pub quoted_snippet: Option<String>,
    /// The whole quoted history as text, capped.
    pub quoted_text: Option<String>,
    pub links: Vec<LinkRef>,
    pub marks: Vec<MarkRef>,
}

const QUOTED_CAP: usize = 20_000;

/// The readable body and, when there was quoted history, its first line.
#[cfg(test)]
pub fn clean(body_text: &str, body_html: Option<&str>) -> (String, Option<String>) {
    let c = clean_full(body_text, body_html);
    (c.body, c.quoted_snippet)
}

pub fn clean_full(body_text: &str, body_html: Option<&str>) -> Cleaned {
    let text = body_text.trim();
    let text_is_html = looks_like_html(text);
    let html = body_html
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .or(if text_is_html { Some(text) } else { None });

    let mut quoted = None;
    let mut quoted_full = String::new();
    let mut anchors: Vec<(String, String)> = Vec::new();
    let mut raw_marks: Vec<(usize, usize, &'static str)> = Vec::new();
    let mut body = String::new();
    if let Some(h) = html {
        let doc = Html::parse_document(h);
        let mut w = Walker::default();
        w.walk(doc.tree.root());
        body = w.out;
        quoted = w.quoted;
        quoted_full = w.quoted_full;
        anchors = w.links;
        raw_marks = w.marks;
    }
    // HTML that held nothing but quoted history is a reply with no words (a file sent back,
    // say). Its text part is that same history with a > on each line, so it is not used.
    if body.trim().is_empty() && !text_is_html && quoted_full.trim().is_empty() {
        body = text.to_string();
        anchors.clear();
        raw_marks.clear();
    }
    let walked = body.clone();

    let mut shortened: Vec<(String, String)> = Vec::new();
    let tidy = tidy_text_noting(&body, &mut shortened);
    let (kept, q2) = strip_quotes(&tidy);
    if quoted_full.trim().is_empty() {
        if let Some(tail) = crate::model::quoted_tail(&tidy) {
            quoted_full = tail;
        }
    }
    let body = settle_blank_lines(&kept);
    let links = locate_links(&body, &anchors, &shortened);
    let marks = carry_marks(&walked, &body, &raw_marks);
    let quoted_text = Some(settle_blank_lines(&tidy_text(&quoted_full)))
        .filter(|q| !q.trim().is_empty())
        .map(|q| truncate_chars(&q, QUOTED_CAP));
    Cleaned { body, quoted_snippet: quoted.or(q2), quoted_text, links, marks }
}

/// Where each byte of `from` ended up in `to`, for two texts that are the same but for small
/// edits (lines dropped, addresses shortened, a tail cut). The walker marks formatting against
/// its own output; the tidying that follows moves things, and this carries the marks across.
fn offsets_across(from: &str, to: &str) -> Vec<usize> {
    let a: Vec<(usize, char)> = from.char_indices().collect();
    let b: Vec<(usize, char)> = to.char_indices().collect();
    let mut map = vec![to.len(); from.len() + 1];
    let (mut i, mut j) = (0, 0);
    // three characters in a row must agree before a skip is believed
    let agree = |i: usize, j: usize| (0..3).all(|k| match (a.get(i + k), b.get(j + k)) {
        (Some(x), Some(y)) => x.1 == y.1,
        (None, None) => true,
        _ => false,
    });
    while i < a.len() {
        if j >= b.len() {
            break;
        }
        if a[i].1 == b[j].1 {
            map[a[i].0] = b[j].0;
            i += 1;
            j += 1;
            continue;
        }
        // something was removed from `from` here, or put into `to`: find the nearer rejoin
        let mut jumped = false;
        for k in 1..400 {
            if i + k < a.len() && agree(i + k, j) {
                for x in i..i + k {
                    map[a[x].0] = b[j].0;
                }
                i += k;
                jumped = true;
                break;
            }
            if j + k < b.len() && agree(i, j + k) {
                j += k;
                jumped = true;
                break;
            }
        }
        if !jumped {
            map[a[i].0] = b[j].0;
            i += 1;
            j += 1;
        }
    }
    // fill bytes inside multi-byte characters and the end with the next known place
    let mut next = to.len();
    for x in (0..map.len()).rev() {
        if map[x] == to.len() && !(x < from.len() && from.is_char_boundary(x) && a.binary_search_by_key(&x, |c| c.0).is_ok_and(|ix| ix < i)) {
            map[x] = next;
        } else {
            next = map[x];
        }
    }
    map
}

/// Marks from the walker's text, placed on the finished body. One that lost its words is dropped.
fn carry_marks(walked: &str, body: &str, raw: &[(usize, usize, &'static str)]) -> Vec<MarkRef> {
    if raw.is_empty() {
        return Vec::new();
    }
    let map = offsets_across(walked, body);
    let mut out: Vec<MarkRef> = Vec::new();
    for &(a, b, kind) in raw {
        let (Some(&s), Some(&e)) = (map.get(a.min(walked.len())), map.get(b.min(walked.len()))) else { continue };
        if s >= e || e > body.len() || !body.is_char_boundary(s) || !body.is_char_boundary(e) {
            continue;
        }
        // not the white space around the words
        let text = &body[s..e];
        let (lead, trail) = (text.len() - text.trim_start().len(), text.len() - text.trim_end().len());
        if lead + trail >= text.len() {
            continue;
        }
        out.push(MarkRef { start: s + lead, end: e - trail, kind: kind.to_string() });
    }
    out.sort_by_key(|m| (m.start, m.end));
    out.dedup();
    out
}

/// Find each link's words in the finished body. Anchors are matched in document order, each
/// after the one before; then addresses that were shortened for display; then any bare address
/// or email left in the text. A link whose words did not survive (cut with the quoted history)
/// is dropped.
fn locate_links(body: &str, anchors: &[(String, String)], shortened: &[(String, String)]) -> Vec<LinkRef> {
    let mut out: Vec<LinkRef> = Vec::new();
    let free = |out: &[LinkRef], a: usize, b: usize| !out.iter().any(|l| a < l.end && l.start < b);
    let mut cursor = 0;
    for (label, url) in anchors {
        if label.is_empty() || cursor > body.len() {
            continue;
        }
        if let Some(at) = body[cursor..].find(label.as_str()) {
            let (a, b) = (cursor + at, cursor + at + label.len());
            out.push(LinkRef { start: a, end: b, url: url.clone() });
            cursor = b;
        }
    }
    for (shown, url) in shortened {
        let mut from = 0;
        while let Some(at) = body[from..].find(shown.as_str()) {
            let (a, b) = (from + at, from + at + shown.len());
            if free(&out, a, b) {
                out.push(LinkRef { start: a, end: b, url: url.clone() });
                break;
            }
            from = b;
        }
    }
    // Bare addresses and emails the author typed out.
    let mut pos = 0;
    for tok in body.split_inclusive(char::is_whitespace) {
        let start = pos;
        pos += tok.len();
        let word = tok.trim_end();
        let lead = word.len() - word.trim_start_matches(['(', '[', '<', '"', '\'']).len();
        let core = word[lead..].trim_end_matches(['.', ',', ';', ':', ')', ']', '>', '"', '\'', '!', '?']);
        if core.len() < 4 || core.contains('…') {
            continue;
        }
        let low = core.to_ascii_lowercase();
        let url = if low.starts_with("http://") || low.starts_with("https://") {
            Some(unwrap_url(core))
        } else if low.starts_with("www.") && low[4..].contains('.') {
            Some(format!("https://{core}"))
        } else if looks_like_email(core) {
            Some(format!("mailto:{core}"))
        } else {
            None
        };
        let (a, b) = (start + lead, start + lead + core.len());
        if let Some(url) = url.filter(|_| free(&out, a, b)) {
            out.push(LinkRef { start: a, end: b, url });
        }
    }
    out.sort_by_key(|l| l.start);
    out
}

fn looks_like_email(s: &str) -> bool {
    let Some((local, host)) = s.split_once('@') else { return false };
    !local.is_empty()
        && host.contains('.')
        && !host.starts_with('.')
        && !host.ends_with('.')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | '@' | '%'))
}

fn looks_like_html(t: &str) -> bool {
    let head: String = t.chars().take(400).collect::<String>().to_ascii_lowercase();
    head.starts_with("<!doctype") || head.starts_with("<html") || head.contains("xmlns:v=") || head.starts_with("<div") || head.starts_with("<table")
}

// ───────────────────────────────────────────────────────────── HTML

#[derive(Default)]
struct Walker {
    out: String,
    quoted: Option<String>,
    /// All of the quoted history, as text.
    quoted_full: String,
    /// Every link, in order: the words exactly as written into `out`, and the real address.
    links: Vec<(String, String)>,
    /// Formatting, as byte ranges of `out`.
    marks: Vec<(usize, usize, &'static str)>,
    /// Open lists, innermost last: the next number for a numbered one, nothing for bullets.
    lists: Vec<Option<u32>>,
    /// A list item's marker, written when the item's first word is.
    item_prefix: Option<String>,
    /// Set when the rest of the document is quoted history (Outlook puts it after a marker, not inside one).
    stop: bool,
}

enum Quote {
    No,
    /// This element is quoted history; what follows it may be new words.
    Block,
    /// This element and everything after it is quoted history.
    Tail,
}

impl Walker {
    fn walk(&mut self, node: NodeRef<Node>) {
        if self.stop {
            return;
        }
        match node.value() {
            Node::Text(t) => self.text(&t.text),
            Node::Element(el) => {
                let name = el.name();
                if matches!(
                    name,
                    "head" | "style" | "script" | "title" | "meta" | "link" | "svg" | "object" | "template" | "noscript" | "map" | "base"
                ) {
                    return;
                }
                if name == "img" {
                    // An emoji sent as a picture is still that emoji; any other picture is dropped.
                    let alt = el.attr("alt").unwrap_or("").trim();
                    if !alt.is_empty() && alt.chars().count() <= 4 && !alt.is_ascii() {
                        self.text(alt);
                    }
                    return;
                }
                let style = el.attr("style").map(squash).unwrap_or_default();
                if el.attr("hidden").is_some() || style.contains("display:none") || style.contains("mso-hide:all") || style.contains("visibility:hidden") {
                    return;
                }
                // "Get Outlook for Android" and its relatives: an advert the phone adds, not the author
                if el.attr("id").is_some_and(|i| i.eq_ignore_ascii_case("ms-outlook-mobile-signature")) {
                    return;
                }
                let mut kind = quote_kind(el, &style);
                // A forwarded message is the point of the email, not history to hide.
                if !matches!(kind, Quote::No) && name != "blockquote" {
                    let mut peek = Walker::default();
                    peek.walk_plain(node);
                    let head: String = peek.out.chars().take(160).collect::<String>().to_ascii_lowercase();
                    if head.contains("forwarded message") || head.contains("subject: fw:") || head.contains("subject: fwd:") {
                        kind = Quote::No;
                    }
                }
                match kind {
                    Quote::Block => {
                        self.note_quote(node);
                        return;
                    }
                    Quote::Tail => {
                        self.note_quote(node);
                        self.stop = true;
                        return;
                    }
                    Quote::No => {}
                }
                match name {
                    "br" => {
                        trim_line_end(&mut self.out);
                        self.out.push('\n');
                        return;
                    }
                    "hr" => {
                        self.para();
                        return;
                    }
                    "a" => {
                        self.link(node, el.attr("href").unwrap_or(""));
                        return;
                    }
                    _ => {}
                }
                let para = matches!(name, "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "ul" | "ol" | "table" | "pre" | "dl");
                let block = para
                    || matches!(
                        name,
                        "div" | "tr" | "li" | "section" | "article" | "header" | "footer" | "center" | "dt" | "dd" | "address" | "figure" | "body"
                    );
                // Word writes every line as its own zero-margin paragraph. Those are lines, not paragraphs.
                // A paragraph that only drops one of its margins still stands apart from its neighbours.
                let tight = name == "p"
                    && (el.attr("class").is_some_and(|c| c.contains("MsoNormal") || c.contains("MsoPlainText"))
                        || zero_margin(&style, "margin")
                        || (zero_margin(&style, "margin-top") && zero_margin(&style, "margin-bottom")));
                // A div holding nothing but a space is how some editors write an empty line.
                let blank_line = name == "div"
                    && node.has_children()
                    && node.children().all(|c| matches!(c.value(), Node::Text(t) if t.text.chars().all(char::is_whitespace)));
                // Inside a list item a paragraph or a nested list is the next line, not a new
                // paragraph: the list stays one block.
                let in_item = !self.lists.is_empty();
                if para && !tight && !in_item {
                    self.para();
                } else if block || para {
                    self.line();
                }
                if matches!(name, "ul" | "ol") {
                    self.lists.push((name == "ol").then(|| el.attr("start").and_then(|v| v.parse().ok()).unwrap_or(1)));
                }
                if name == "li" {
                    // nested items are indented two spaces a level; numbered lists keep their numbers
                    let indent = "  ".repeat(self.lists.len().saturating_sub(1));
                    let marker = match self.lists.last_mut() {
                        Some(Some(n)) => {
                            *n += 1;
                            format!("{}. ", *n - 1)
                        }
                        _ => "• ".to_string(),
                    };
                    self.item_prefix = Some(format!("{indent}{marker}"));
                }
                if matches!(name, "td" | "th") && !self.out.is_empty() && !self.out.ends_with(char::is_whitespace) {
                    self.out.push(' ');
                }
                let before = self.out.len();
                // how the author set this element: recorded against what its children write
                let kinds = style_kinds(name, el, &style);
                for child in node.children() {
                    self.walk(child);
                }
                let after = self.out.len();
                if after > before {
                    for k in kinds {
                        self.marks.push((before, after, k));
                    }
                }
                if matches!(name, "ul" | "ol") {
                    self.lists.pop();
                }
                if name == "li" {
                    self.item_prefix = None;
                }
                if (tight || blank_line) && !in_item && self.out[before.min(self.out.len())..].trim().is_empty() {
                    // an empty line in Word is a paragraph holding one space
                    self.out.truncate(before.min(self.out.len()));
                    self.para();
                } else if para && !tight && !in_item {
                    self.para();
                } else if block || para {
                    self.line();
                }
            }
            _ => {
                for child in node.children() {
                    self.walk(child);
                }
            }
        }
    }

    /// A list item's marker goes in front of the item's first word, on a line of its own.
    fn start_item(&mut self) {
        if let Some(p) = self.item_prefix.take() {
            trim_line_end(&mut self.out);
            if !self.out.is_empty() && !self.out.ends_with('\n') {
                self.out.push('\n');
            }
            self.out.push_str(&p);
        }
    }

    fn text(&mut self, t: &str) {
        for ch in t.chars() {
            if !(ch.is_whitespace() || ch == '\u{a0}') {
                self.start_item();
            }
            if ch.is_whitespace() || ch == '\u{a0}' {
                if !self.out.is_empty() && !self.out.ends_with(char::is_whitespace) {
                    self.out.push(' ');
                }
            } else {
                self.out.push(ch);
            }
        }
    }

    /// A link is its label. An address is only shown when it is all the author gave us.
    fn link(&mut self, node: NodeRef<Node>, href: &str) {
        let mut inner = Walker::default();
        for child in node.children() {
            inner.walk(child);
        }
        let label = inner.out.split_whitespace().collect::<Vec<_>>().join(" ");
        if label.is_empty() {
            return; // a linked picture, or a tracking pixel
        }
        self.start_item();
        let link_start = self.out.len();
        let inner_kinds: Vec<&'static str> = {
            let mut k: Vec<&'static str> = inner.marks.iter().map(|m| m.2).filter(|k| matches!(*k, "b" | "i" | "s" | "code")).collect();
            k.sort_unstable();
            k.dedup();
            k
        };
        if !self.out.is_empty() && !self.out.ends_with(char::is_whitespace) && inner.out.starts_with(char::is_whitespace) {
            self.out.push(' ');
        }
        let shown = if is_url(&label) {
            let target = if href.starts_with("http") { href } else { label.as_str() };
            display_url(target)
        } else {
            label.clone()
        };
        self.out.push_str(&shown);
        // bold or italic inside a link applies to the link's words
        for k in inner_kinds {
            self.marks.push((link_start, self.out.len(), k));
        }
        let low = href.trim().to_ascii_lowercase();
        if low.starts_with("http://") || low.starts_with("https://") {
            self.links.push((shown, unwrap_url(href.trim())));
        } else if low.starts_with("mailto:") {
            self.links.push((shown, href.trim().split('?').next().unwrap_or("").to_string()));
        } else if is_url(&label) {
            let l = label.trim();
            self.links.push((shown, if l.to_ascii_lowercase().starts_with("www.") { format!("https://{l}") } else { unwrap_url(l) }));
        }
        if inner.out.ends_with(char::is_whitespace) {
            self.out.push(' ');
        }
    }

    fn line(&mut self) {
        trim_line_end(&mut self.out);
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push('\n');
        }
    }

    fn para(&mut self) {
        trim_line_end(&mut self.out);
        if self.out.is_empty() {
            return;
        }
        while !self.out.ends_with("\n\n") {
            self.out.push('\n');
        }
    }

    fn note_quote(&mut self, node: NodeRef<Node>) {
        let mut inner = Walker::default();
        for child in node.children() {
            inner.walk_plain(child);
        }
        if self.quoted_full.len() < QUOTED_CAP {
            if !self.quoted_full.is_empty() {
                self.quoted_full.push_str("\n\n");
            }
            self.quoted_full.push_str(inner.out.trim());
        }
        if self.quoted.is_some() {
            return;
        }
        let first = inner.out.lines().map(str::trim).find(|l| {
            let low = l.to_ascii_lowercase();
            !l.is_empty()
                && !low.ends_with("wrote:")
                && !["from:", "sent:", "to:", "cc:", "subject:", "date:"].iter().any(|p| low.starts_with(p))
        });
        self.quoted = first.map(|l| truncate_chars(l, 120));
    }

    /// Like `walk`, but reads inside quoted history instead of skipping it.
    fn walk_plain(&mut self, node: NodeRef<Node>) {
        match node.value() {
            Node::Text(t) => self.text(&t.text),
            Node::Element(el) => {
                let name = el.name();
                if matches!(name, "head" | "style" | "script" | "title" | "img") {
                    return;
                }
                let block = matches!(name, "p" | "div" | "br" | "tr" | "li" | "blockquote" | "h1" | "h2" | "h3");
                if block {
                    self.line();
                }
                for child in node.children() {
                    self.walk_plain(child);
                }
                if block {
                    self.line();
                }
            }
            _ => {
                for child in node.children() {
                    self.walk_plain(child);
                }
            }
        }
    }
}

/// The formatting an element puts on its text: from its tag, and from the inline style mail
/// programs write instead of tags.
fn style_kinds(name: &str, el: &scraper::node::Element, style: &str) -> Vec<&'static str> {
    let mut k: Vec<&'static str> = Vec::new();
    match name {
        "b" | "strong" => k.push("b"),
        "i" | "em" | "cite" => k.push("i"),
        "u" | "ins" => k.push("u"),
        "s" | "strike" | "del" => k.push("s"),
        "code" | "tt" | "kbd" | "pre" => k.push("code"),
        "h1" => k.push("h1"),
        "h2" => k.push("h2"),
        "h3" | "h4" => k.push("h3"),
        "center" => k.push("center"),
        "small" => k.push("small"),
        _ => {}
    }
    if style.is_empty() {
        if el.attr("align").is_some_and(|a| a.eq_ignore_ascii_case("center")) && matches!(name, "p" | "div") {
            k.push("center");
        }
        return k;
    }
    let prop = |p: &str| -> Option<&str> {
        style.split(';').find_map(|d| d.strip_prefix(p).and_then(|v| v.strip_prefix(':')))
    };
    if let Some(w) = prop("font-weight") {
        if w.starts_with("bold") || w.parse::<u32>().is_ok_and(|n| n >= 600) {
            k.push("b");
        }
    }
    if prop("font-style").is_some_and(|v| v.starts_with("italic")) {
        k.push("i");
    }
    if let Some(d) = prop("text-decoration").or_else(|| prop("text-decoration-line")) {
        if d.contains("line-through") {
            k.push("s");
        }
        if d.contains("underline") && name != "a" {
            k.push("u");
        }
    }
    if prop("text-align").is_some_and(|v| v.starts_with("center")) && matches!(name, "p" | "div" | "td" | "h1" | "h2" | "h3") {
        k.push("center");
    }
    // Only sizes that are clearly a heading or clearly fine print. A body set at 11pt or 15px
    // is the sender's default, not emphasis.
    if let Some(v) = prop("font-size") {
        let px = if let Some(n) = v.strip_suffix("px") {
            n.parse::<f32>().ok()
        } else if let Some(n) = v.strip_suffix("pt") {
            n.parse::<f32>().ok().map(|p| p * 4.0 / 3.0)
        } else if let Some(n) = v.strip_suffix("em") {
            n.parse::<f32>().ok().map(|e| e * 16.0)
        } else {
            None
        };
        match px {
            Some(p) if p >= 21.0 => k.push("big"),
            Some(p) if p > 0.0 && p <= 11.0 => k.push("small"),
            _ => {}
        }
    }
    k.sort_unstable();
    k.dedup();
    k
}

/// Whether a squashed inline style sets `prop` to nothing at all: `0`, `0px`, `0 0 0 0`.
fn zero_margin(style: &str, prop: &str) -> bool {
    style.split(';').find_map(|d| d.strip_prefix(prop).and_then(|v| v.strip_prefix(':'))).is_some_and(|v| {
        let v = v.trim_end_matches("!important");
        let v = ["px", "pt", "em", "cm", "in", "%"].iter().fold(v.to_string(), |v, u| v.replace(u, ""));
        !v.is_empty() && v.chars().all(|c| c == '0')
    })
}

fn trim_line_end(out: &mut String) {
    while out.ends_with(' ') || out.ends_with('\t') {
        out.pop();
    }
}

/// Lowercase with no spaces, so `border-top: solid #E1E1E1` and `border-top:solid #e1e1e1` compare equal.
fn squash(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase()
}

fn quote_kind(el: &scraper::node::Element, style: &str) -> Quote {
    let name = el.name();
    let class = el.attr("class").unwrap_or("").to_ascii_lowercase();
    let id = el.attr("id").unwrap_or("").to_ascii_lowercase();
    if name == "blockquote" {
        return Quote::Block;
    }
    const BLOCK_CLASSES: &[&str] = &["gmail_quote", "gmail_extra", "yahoo_quoted", "protonmail_quote", "moz-cite-prefix", "zmail_extra", "tutanota_quote"];
    if BLOCK_CLASSES.iter().any(|c| class.split_whitespace().any(|have| have.starts_with(c))) {
        return Quote::Block;
    }
    const TAIL_IDS: &[&str] = &["divrplyfwdmsg", "mail-editor-reference-message-container", "appendonsend", "replyforwardmessage", "ms-outlook-mobile-body-separator-line"];
    if TAIL_IDS.iter().any(|t| id == *t) {
        return Quote::Tail;
    }
    if class.contains("outlookmessageheader") {
        return Quote::Tail;
    }
    // desktop Outlook marks the old message with a ruled-off header block and nothing else
    if name == "div" && (style.contains("border-top:solid#e1e1e1") || style.contains("border-top:solid#b5c4df")) {
        return Quote::Tail;
    }
    Quote::No
}

// ───────────────────────────────────────────────────────────── addresses

fn is_url(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    (low.starts_with("http://") || low.starts_with("https://") || low.starts_with("www.")) && !s.contains(' ')
}

fn percent_decode(s: &str) -> String {
    urlencoding::decode(s).map(|c| c.into_owned()).unwrap_or_else(|_| s.to_string())
}

fn query_param(url: &str, key: &str) -> Option<String> {
    let q = url.split_once('?')?.1;
    q.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k.eq_ignore_ascii_case(key)).then(|| v.to_string())
    })
}

/// The address a link-protection service is hiding. Mail gateways rewrite every link to pass
/// through themselves; what the author linked to is inside.
pub fn unwrap_url(url: &str) -> String {
    let low = url.to_ascii_lowercase();
    let host = low.split("://").nth(1).unwrap_or(&low).split('/').next().unwrap_or("").to_string();
    let inner = if host.ends_with("urldefense.proofpoint.com") && low.contains("/v2/") {
        // v2 spells the address with `_` for `/` and `-XX` for a percent escape
        query_param(url, "u").map(|u| percent_decode(&u.replace('_', "/").replace('-', "%")))
    } else if host.ends_with("urldefense.com") && low.contains("/v3/__") {
        url.split_once("/v3/__").and_then(|(_, rest)| rest.split("__;").next()).map(str::to_string)
    } else if host.ends_with("safelinks.protection.outlook.com") {
        query_param(url, "url").map(|u| percent_decode(&u))
    } else if (host == "www.google.com" || host == "google.com") && low.contains("/url?") {
        query_param(url, "q").or_else(|| query_param(url, "url")).map(|u| percent_decode(&u))
    } else if host.contains("mimecast") || host == "l.facebook.com" || host == "t.umblr.com" {
        query_param(url, "url").or_else(|| query_param(url, "u")).map(|u| percent_decode(&u))
    } else {
        None
    };
    match inner {
        Some(u) if u.starts_with("http") && u != url => unwrap_url(&u),
        _ => url.to_string(),
    }
}

/// An address as a person would want to read it: the real one, and only as much as says where it goes.
pub fn display_url(url: &str) -> String {
    let real = unwrap_url(url.trim_end_matches(['.', ',', ';', ')', '>']));
    if real.chars().count() <= 60 {
        return real;
    }
    match url::Url::parse(&real) {
        Ok(u) => {
            let host = u.host_str().unwrap_or("").trim_start_matches("www.");
            let first = u.path_segments().and_then(|mut s| s.next()).filter(|s| !s.is_empty() && s.len() <= 24);
            match first {
                Some(seg) => format!("{host}/{seg}/…"),
                None => format!("{host}/…"),
            }
        }
        Err(_) => truncate_chars(&real, 60),
    }
}

// ───────────────────────────────────────────────────────────── text

/// Clean text from either part: invisible characters, picture placeholders, and the
/// `label<address>` form Outlook writes links in when it makes a plain-text copy.
pub fn tidy_text(text: &str) -> String {
    tidy_text_noting(text, &mut Vec::new())
}

/// `tidy_text`, also noting each address it shortened for display: `(as shown, real address)`.
fn tidy_text_noting(text: &str, shortened: &mut Vec<(String, String)>) -> String {
    let mut out = String::with_capacity(text.len());
    for raw in text.replace("\r\n", "\n").replace('\r', "\n").lines() {
        let line: String = raw
            .chars()
            .filter(|c| !matches!(c, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}' | '\u{ad}' | '\u{34f}' | '\u{2060}'))
            .map(|c| if c == '\u{a0}' || c == '\u{202f}' { ' ' } else { c })
            .collect();
        let line = strip_angle_addresses(&line, shortened);
        let line = shorten_bare_urls(&line, shortened);
        let t = line.trim_end();
        if is_placeholder_line(t.trim()) {
            continue;
        }
        out.push_str(t);
        out.push('\n');
    }
    out
}

/// `Jasper<https://…>` is the word Jasper with a link on it; `[Jasper]<https://…>` is a linked
/// picture; `<https://…>` alone is an address. `name<mailto:…>` is a name.
fn strip_angle_addresses(line: &str, shortened: &mut Vec<(String, String)>) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    loop {
        let Some(open) = find_angle_address(rest) else {
            out.push_str(rest);
            break;
        };
        let Some(close_rel) = rest[open..].find('>') else {
            out.push_str(rest);
            break;
        };
        let close = open + close_rel;
        let addr = &rest[open + 1..close];
        out.push_str(&rest[..open]);
        let labelled = out.trim_end().chars().last().is_some_and(|c| !c.is_whitespace() && c != ':' && c != '(');
        let label_touches = !out.ends_with(char::is_whitespace);
        if out.trim_end().ends_with(']') && label_touches {
            // a linked picture: drop the bracketed description too
            if let Some(b) = out.rfind('[') {
                out.truncate(b);
            }
        } else if labelled && label_touches {
            // the label stays, the address goes
        } else if addr.to_ascii_lowercase().starts_with("mailto:") {
            out.push_str(addr[7..].split('?').next().unwrap_or(""));
        } else {
            let shown = display_url(addr);
            shortened.push((shown.clone(), unwrap_url(addr)));
            out.push_str(&shown);
        }
        rest = &rest[close + 1..];
    }
    out
}

fn find_angle_address(s: &str) -> Option<usize> {
    let low = s.to_ascii_lowercase();
    ["<http://", "<https://", "<mailto:"].iter().filter_map(|p| low.find(p)).min()
}

fn shorten_bare_urls(line: &str, shortened: &mut Vec<(String, String)>) -> String {
    if !line.contains("http") {
        return line.to_string();
    }
    line.split(' ')
        .map(|tok| {
            let core = tok.trim_start_matches(['(', '[', '<']);
            if (core.starts_with("http://") || core.starts_with("https://")) && core.len() > 60 {
                let lead = &tok[..tok.len() - core.len()];
                let shown = display_url(core);
                shortened.push((shown.clone(), unwrap_url(core.trim_end_matches(['.', ',', ';', ')', '>']))));
                format!("{lead}{shown}")
            } else {
                tok.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A line that stands for a picture or an attachment icon, not for anything the author wrote.
fn is_placeholder_line(t: &str) -> bool {
    if t.is_empty() {
        return false;
    }
    // every bracketed token on the line is a placeholder and there is nothing else
    let mut rest = t;
    let mut any = false;
    while let Some(stripped) = rest.strip_prefix('[') {
        let Some(end) = stripped.find(']') else { break };
        let inner = stripped[..end].to_ascii_lowercase();
        let pictureish = inner.starts_with("cid:")
            || inner.starts_with("image")
            || inner.starts_with("signature")
            || inner.starts_with("logo")
            || inner.starts_with("banner")
            || inner.starts_with("icon")
            || inner.contains("description automatically generated")
            || inner.starts_with("a picture containing")
            || inner.ends_with(".png")
            || inner.ends_with(".jpg")
            || inner.ends_with(".gif");
        if !pictureish {
            return false;
        }
        any = true;
        rest = stripped[end + 1..].trim_start();
    }
    if any && rest.is_empty() {
        return true;
    }
    // a lone mark left behind by a picture: ×, ·, |, a stray bullet
    let mut chars = t.chars();
    matches!((chars.next(), chars.next()), (Some(c), None) if !c.is_alphanumeric() && !matches!(c, '-' | '>' | '?' | '!' | '.' | ':' | ')'))
}

/// No leading or trailing blank lines, and never more than one in a row.
fn settle_blank_lines(text: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut blank = 0;
    for line in text.lines() {
        let t = line.trim_end();
        if t.trim().is_empty() {
            blank += 1;
            if blank == 1 && !out.is_empty() {
                out.push("");
            }
        } else {
            blank = 0;
            out.push(t);
        }
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const WRAPPED: &str = "https://urldefense.proofpoint.com/v2/url?u=http-3A__www.example.org_&d=DwMFaQ&c=B-abc&r=qFw&m=jrD&s=2h8&e=";

    #[test]
    fn a_protected_link_gives_up_the_address_inside() {
        assert_eq!(unwrap_url(WRAPPED), "http://www.example.org/");
        assert_eq!(
            unwrap_url("https://nam02.safelinks.protection.outlook.com/?url=https%3A%2F%2Fexample.org%2Fa%3Fb%3D1&data=05%7C01"),
            "https://example.org/a?b=1"
        );
        assert_eq!(unwrap_url("https://urldefense.com/v3/__https://example.org/x__;!!abc!def$"), "https://example.org/x");
        assert_eq!(unwrap_url("https://example.org/plain"), "https://example.org/plain");
    }

    #[test]
    fn outlooks_plain_text_links_become_their_labels() {
        let raw = format!(
            "Thank you!\n×\n\n[Ada]<{WRAPPED}>\nAda Example\nD: 555.0100\n\n45 Sample Street<{WRAPPED}> Springfield\nada@example.org<mailto:ada@example.org>\n"
        );
        let (clean, _) = clean(&raw, None);
        assert_eq!(clean, "Thank you!\n\nAda Example\nD: 555.0100\n\n45 Sample Street Springfield\nada@example.org");
    }

    #[test]
    fn an_address_standing_alone_is_kept_but_made_readable() {
        let (clean, _) = clean(&format!("The form is here:\n<{WRAPPED}>\n"), None);
        assert_eq!(clean, "The form is here:\nhttp://www.example.org/");
        let long = format!("See https://example.org/docs/{} for more", "a".repeat(90));
        assert_eq!(clean_one(&long), "See example.org/docs/… for more");
    }

    fn clean_one(s: &str) -> String {
        clean(s, None).0
    }

    #[test]
    fn html_is_preferred_and_links_pictures_and_hidden_text_are_handled() {
        let html = format!(
            "<html><head><style>p{{margin:0}}</style></head><body>\
             <div style=\"display:none\">preheader junk</div>\
             <p class=MsoNormal>Hello Sam,</p><p class=MsoNormal>Please reply with a <a href=\"{WRAPPED}\">confirmation</a>.</p>\
             <p class=MsoNormal>&nbsp;</p><p class=MsoNormal>Thank you!</p>\
             <p class=MsoNormal><a href=\"{WRAPPED}\"><img src=\"cid:x\" alt=\"Ada\"></a></p>\
             <p class=MsoNormal>Ada Example</p><p class=MsoNormal>Leasing Team</p></body></html>"
        );
        let (clean, q) = clean("Hello Sam,\nPlease reply with a confirmation<http://x>.", Some(&html));
        assert_eq!(clean, "Hello Sam,\nPlease reply with a confirmation.\n\nThank you!\n\nAda Example\nLeasing Team");
        assert!(q.is_none());
    }

    #[test]
    fn quoted_history_is_cut_in_gmail_and_outlook_html() {
        let gmail = "<div dir=ltr>Saturday works.</div><br><div class=\"gmail_quote\"><div class=\"gmail_attr\">On Tue, Ada wrote:<br></div><blockquote>Is it Saturday or Sunday?</blockquote></div>";
        let (clean_g, q) = clean("", Some(gmail));
        assert_eq!(clean_g, "Saturday works.");
        assert_eq!(q.as_deref(), Some("Is it Saturday or Sunday?"));

        let outlook = "<div>Confirmed.</div><div id=\"appendonsend\"></div><hr><div id=\"divRplyFwdMsg\"><b>From:</b> Ada<br><b>Sent:</b> Monday<br></div><div>Old words here</div>";
        assert_eq!(clean("", Some(outlook)).0, "Confirmed.");
    }

    #[test]
    fn the_phones_advert_is_not_the_authors_words() {
        let html = "<div dir=auto>Yep I'm free!</div><div><br></div><div id=\"ms-outlook-mobile-signature\">Get <a href=\"https://example.org/x\">Outlook for Android</a></div><hr><div id=\"divRplyFwdMsg\"><b>From:</b> Ada</div><div>old</div>";
        assert_eq!(clean("", Some(html)).0, "Yep I'm free!");
    }

    #[test]
    fn a_forwarded_message_is_kept() {
        let fwd = "<div>FYI</div><div class=\"gmail_quote\"><div>---------- Forwarded message ---------<br>From: Ada</div><div>The actual news.</div></div>";
        let (clean, _) = clean("", Some(fwd));
        assert!(clean.contains("The actual news."), "{clean}");
    }

    #[test]
    fn gmail_blank_lines_and_lists_survive() {
        let html = "<div>First line</div><div><br></div><div>Second paragraph</div><ul><li>one</li><li>two</li></ul>";
        assert_eq!(clean("", Some(html)).0, "First line\n\nSecond paragraph\n\n• one\n• two");
    }

    #[test]
    fn plain_text_with_no_html_is_left_alone() {
        let raw = "Hi,\n\nSee you at 5.\n\nThanks,\nAda";
        assert_eq!(clean(raw, None).0, raw);
    }
}

#[cfg(test)]
mod live {
    //! Not a test of correctness: a survey of what the cleaner does to a real mailbox.
    //! `POST_SURVEY_DB=~/.local/share/post/mail.db cargo test -q survey -- --ignored --nocapture`
    use super::*;

    #[test]
    #[ignore]
    fn survey() {
        let Ok(path) = std::env::var("POST_SURVEY_DB") else { return };
        let conn = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mut stmt = conn
            .prepare("SELECT id, body_text, body_html, clean_body, is_html_plate FROM messages WHERE length(body_text) > 0 OR body_html IS NOT NULL")
            .unwrap();
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, String>(3)?, r.get::<_, i64>(4)?)))
            .unwrap();
        let (mut n, mut emptied, mut shrunk, mut angle, mut wrapped, mut grew) = (0, 0, 0, 0, 0, 0);
        let (mut old_angle, mut old_wrapped) = (0, 0);
        let mut samples: Vec<String> = Vec::new();
        let t0 = std::time::Instant::now();
        for (id, text, html, old, plate) in rows.flatten() {
            n += 1;
            let (new, _) = clean(&text, html.as_deref());
            let (ol, nl) = (old.chars().count(), new.chars().count());
            if std::env::var("POST_SURVEY_SHOW").is_ok_and(|want| want.split(',').any(|w| id.ends_with(w))) {
                println!("=== {id}\n--- old ({ol})\n{}\n--- new ({nl})\n{}\n--- html head\n{}", truncate_chars(&old, 500), truncate_chars(&new, 500), truncate_chars(html.as_deref().unwrap_or(""), 700));
            }
            if old.contains("<http") { old_angle += 1; }
            if old.contains("urldefense") || old.contains("safelinks") { old_wrapped += 1; }
            if new.contains("<http") { angle += 1; }
            if new.contains("urldefense") || new.contains("safelinks.protection") { wrapped += 1; }
            if nl == 0 && ol > 0 { emptied += 1; if samples.len() < 400 { samples.push(format!("EMPTIED {id} plate={plate} old={ol}")); } }
            else if plate == 0 && ol > 300 && nl * 3 < ol { shrunk += 1; if samples.len() < 40 { samples.push(format!("SHRUNK {id} old={ol} new={nl}")); } }
            else if plate == 0 && nl > ol * 3 && nl > 600 { grew += 1; if samples.len() < 40 { samples.push(format!("GREW {id} old={ol} new={nl}")); } }
        }
        println!("messages {n} in {:?}", t0.elapsed());
        println!("angle-links: {old_angle} -> {angle}   protected links: {old_wrapped} -> {wrapped}");
        println!("emptied {emptied}  shrunk(non-plate) {shrunk}  grew(non-plate) {grew}");
        for s in samples { println!("{s}"); }
    }

    #[test]
    fn links_keep_their_real_address_and_their_place() {
        let html = "<p>Fill in <a href=\"https://nam02.safelinks.protection.outlook.com/?url=https%3A%2F%2Fexample.org%2Fform&data=1\">the form</a> or write to <a href=\"mailto:ada@example.org?subject=x\">Ada</a>.</p><p>Docs: https://example.org/docs and grace@example.org</p>";
        let c = clean_full("", Some(html));
        let got: Vec<(&str, &str)> = c.links.iter().map(|l| (&c.body[l.start..l.end], l.url.as_str())).collect();
        assert_eq!(
            got,
            [
                ("the form", "https://example.org/form"),
                ("Ada", "mailto:ada@example.org"),
                ("https://example.org/docs", "https://example.org/docs"),
                ("grace@example.org", "mailto:grace@example.org"),
            ]
        );
    }

    #[test]
    fn a_shortened_address_still_opens_the_whole_one() {
        let long = format!("https://example.org/docs/{}", "a".repeat(90));
        let c = clean_full(&format!("See {long} for more"), None);
        assert_eq!(c.body, "See example.org/docs/… for more");
        assert_eq!(c.links.len(), 1);
        assert_eq!(&c.body[c.links[0].start..c.links[0].end], "example.org/docs/…");
        assert_eq!(c.links[0].url, long);
    }

    #[test]
    fn quoted_history_is_kept_whole_beside_the_body() {
        let html = "<div>Sounds good.</div><blockquote><p>Can we meet Tuesday?</p><p>I am free after two.</p></blockquote>";
        let c = clean_full("", Some(html));
        assert_eq!(c.body, "Sounds good.");
        assert_eq!(c.quoted_text.as_deref(), Some("Can we meet Tuesday?\nI am free after two."));
        let c = clean_full("Yes.\n\nOn Mon, Ada wrote:\n> Can we meet?\n> After two.\n", None);
        assert_eq!(c.body, "Yes.");
        assert_eq!(c.quoted_text.as_deref(), Some("On Mon, Ada wrote:\nCan we meet?\nAfter two."));
    }

    #[test]
    fn bold_italic_and_lists_survive_as_marks_and_markers() {
        let html = "<div>Hi Ada,</div><div><br></div><div><strong>Next steps:</strong> <a href=\"https://example.org/p\"><b>open the portal</b></a> today</div>\
            <ul><li>First <i>thing</i></li><li><p>Second thing</p><ul><li>nested</li></ul></li></ul>\
            <ol><li>one</li><li>two</li></ol><h2>Timeline</h2><p style=\"text-align:center;font-weight:700\">Soon</p>";
        let c = clean_full("", Some(html));
        assert_eq!(
            c.body,
            "Hi Ada,\n\nNext steps: open the portal today\n\n• First thing\n• Second thing\n  • nested\n\n1. one\n2. two\n\nTimeline\n\nSoon"
        );
        let got: Vec<(&str, &str)> = c.marks.iter().map(|m| (&c.body[m.start..m.end], m.kind.as_str())).collect();
        assert!(got.contains(&("Next steps:", "b")), "{got:?}");
        assert!(got.contains(&("open the portal", "b")), "{got:?}");
        assert!(got.contains(&("thing", "i")), "{got:?}");
        assert!(got.contains(&("Timeline", "h2")), "{got:?}");
        assert!(got.contains(&("Soon", "b")) && got.contains(&("Soon", "center")), "{got:?}");
    }

    #[test]
    fn marks_stay_on_their_words_when_text_before_them_is_dropped() {
        // the picture placeholder line is removed by tidying, which moves everything after it
        let html = "<div>[cid:image001.png]</div><div>Read the <b>second</b> page.</div><div>An emoji <img alt=\"👉\" src=\"x\"> here</div>";
        let c = clean_full("", Some(html));
        assert_eq!(c.body, "Read the second page.\nAn emoji 👉 here");
        assert_eq!(c.marks.len(), 1);
        assert_eq!(&c.body[c.marks[0].start..c.marks[0].end], "second");
    }

    #[test]
    fn empty_line_divs_and_one_sided_margins_make_paragraphs() {
        let blank = "<div style=\"min-height:1.2em;margin-top:0;margin-bottom:0\">Hi Ada, </div><div style=\"margin-top:0;margin-bottom:0\"> </div><div>You are confirmed.</div><div>\u{a0}</div><div>Best,</div><div>Grace</div>";
        assert_eq!(clean_full("", Some(blank)).body, "Hi Ada,\n\nYou are confirmed.\n\nBest,\nGrace");
        let one_sided = "<p style=\"margin-top:0;margin-bottom:10px;\">First.</p><p style=\"margin-top:0;margin-bottom:10px;\">Second.</p>";
        assert_eq!(clean_full("", Some(one_sided)).body, "First.\n\nSecond.");
        let word = "<p style=\"margin:0in\">Line one</p><p style=\"margin: 0 0 0 0\">Line two</p>";
        assert_eq!(clean_full("", Some(word)).body, "Line one\nLine two");
    }

    #[test]
    fn a_reply_with_no_words_stays_empty() {
        let html = "<div dir=\"ltr\"><br></div><br><div class=\"gmail_quote\"><div class=\"gmail_attr\">On Mon, Ada wrote:<br></div><blockquote class=\"gmail_quote\">Please sign it.</blockquote></div>";
        let c = clean_full("On Mon, Ada <ada@example.org>\nwrote:\n\n> Please sign it.\n", Some(html));
        assert_eq!(c.body, "");
        assert!(c.quoted_text.unwrap().contains("Please sign it."));
    }
}
