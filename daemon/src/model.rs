use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Gmail,
    M365Graph,
    M365Imap,
    Demo,
}

impl Provider {
    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Gmail => "gmail",
            Provider::M365Graph => "m365_graph",
            Provider::M365Imap => "m365_imap",
            Provider::Demo => "demo",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "gmail" => Provider::Gmail,
            "m365_graph" => Provider::M365Graph,
            "m365_imap" => Provider::M365Imap,
            _ => Provider::Demo,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub email: String,
    pub label: String,
    pub provider: Provider,
    pub pattern: String,
    pub hue: f32,
    pub chroma: f32,
    pub lightness: f32,
    pub unread_count: i64,
    pub last_sync_at: Option<i64>,
    pub sync_error: Option<String>,
    /// When a sync last finished without an error. `last_sync_at` is the last attempt.
    #[serde(default)]
    pub last_ok_at: Option<i64>,
    #[serde(default)]
    pub synced_messages: i64,
    #[serde(default)]
    pub remote_total: i64,
    #[serde(default)]
    pub backfill_done: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadSummary {
    pub id: String,
    pub account_id: String,
    pub account_label: String,
    pub account_email: String,
    pub subject: String,
    pub sender_name: String,
    pub sender_email: String,
    pub snippet: String,
    pub last_ts: i64,
    pub unread: bool,
    pub starred: bool,
    pub archived: bool,
    pub snoozed_until: Option<i64>,
    pub split: String,
    pub message_count: i64,
    pub has_attachments: bool,
    pub has_html_plate: bool,
    /// To be kept out of sight while NSFW mail is hidden. Always false when that is off.
    #[serde(default)]
    pub nsfw: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachmentMeta {
    pub id: String,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalendarAttendee {
    pub name: String,
    pub email: String,
    pub status: String, // accepted, declined, tentative, needs-action
    pub role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalendarEvent {
    pub uid: String,
    pub sequence: i32,
    pub method: String, // REQUEST, CANCEL, REPLY, PUBLISH
    pub status: String, // CONFIRMED, CANCELLED, TENTATIVE
    pub summary: String,
    pub start_ts: Option<i64>,
    pub end_ts: Option<i64>,
    pub all_day: bool,
    pub date_month: String,   // e.g. "DEC"
    pub date_day: String,     // e.g. "4"
    pub date_weekday: String, // e.g. "FRI"
    pub time_range: String,   // e.g. "Fri, Dec 4 · 2:00 – 3:00 PM EST"
    pub original_tz: Option<String>,
    pub recurrence: Option<String>,
    pub location: Option<String>,
    pub meeting_url: Option<String>,
    pub description: Option<String>,
    pub organizer_name: String,
    pub organizer_email: String,
    pub attendees: Vec<CalendarAttendee>,
    pub my_rsvp: Option<String>, // accepted, tentative, declined
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SenderRule {
    pub sender_email: String,
    pub action: String, // "mute" | "feeds"
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftItem {
    pub id: String,
    pub account_id: String,
    pub to: Vec<String>,
    #[serde(default)]
    pub cc: Vec<String>,
    #[serde(default)]
    pub bcc: Vec<String>,
    pub subject: String,
    pub body_text: String,
    #[serde(default)]
    pub body_html: Option<String>,
    #[serde(default)]
    pub attachments: Vec<SendAttachment>,
    #[serde(default)]
    pub reply_to_thread_id: Option<String>,
    #[serde(default)]
    pub in_reply_to: Option<String>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachmentInfo {
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: usize,
    pub kind: String, // "pdf" | "image" | "text" | "ics" | "other"
    pub page_count: u32,
    #[serde(default)]
    pub text_preview: Option<String>,
    #[serde(default)]
    pub local_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageView {
    pub id: String,
    pub thread_id: String,
    pub account_id: String,
    pub rfc_message_id: String,
    pub from_name: String,
    pub from_email: String,
    pub to_addrs: Vec<String>,
    pub cc_addrs: Vec<String>,
    pub subject: String,
    pub ts: i64,
    pub is_unread: bool,
    pub is_from_me: bool,
    pub clean_body: String,
    pub first_sentence: String,
    pub quoted_snippet: Option<String>,
    pub has_html: bool,
    pub is_html_plate: bool,
    pub attachments: Vec<AttachmentMeta>,
    pub cc_added: Vec<String>,
    /// Links in `clean_body`, by byte range, with their real addresses.
    #[serde(default)]
    pub links: Vec<crate::prose::LinkRef>,
    /// How stretches of `clean_body` were set by the author: bold, italic, headings.
    #[serde(default)]
    pub marks: Vec<crate::prose::MarkRef>,
    /// The whole quoted history, when the message carried any.
    #[serde(default)]
    pub quoted_text: Option<String>,
    #[serde(default)]
    pub quoted_lines: u32,
    #[serde(default)]
    pub otp_code: Option<String>,
    #[serde(default)]
    pub can_unsubscribe: bool,
    #[serde(default)]
    pub calendar_event: Option<CalendarEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadDetail {
    pub summary: ThreadSummary,
    pub messages: Vec<MessageView>,
    pub participants: Vec<ParticipantInfo>,
    pub first_unread_idx: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParticipantInfo {
    pub name: String,
    pub email: String,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawMessage {
    pub id: String,
    pub thread_id: String,
    pub account_id: String,
    pub rfc_message_id: String,
    pub in_reply_to: Option<String>,
    pub from_name: String,
    pub from_email: String,
    pub to_addrs: Vec<String>,
    pub cc_addrs: Vec<String>,
    pub subject: String,
    pub snippet: String,
    pub ts: i64,
    pub is_unread: bool,
    pub is_starred: bool,
    pub in_inbox: bool,
    pub is_sent: bool,
    pub body_text: String,
    pub body_html: Option<String>,
    pub list_unsubscribe: bool,
    #[serde(default)]
    pub list_unsubscribe_header: Option<String>,
    #[serde(default)]
    pub list_unsubscribe_post: bool,
    #[serde(default)]
    pub ics_raw: Option<String>,
    #[serde(default = "default_true")]
    pub body_hydrated: bool,
    pub attachments: Vec<AttachmentMeta>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendAttachment {
    pub path: String,
    pub filename: String,
    #[serde(default)]
    pub mime_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendRequest {
    pub account_id: String,
    pub to: Vec<String>,
    #[serde(default)]
    pub cc: Vec<String>,
    #[serde(default)]
    pub bcc: Vec<String>,
    pub subject: String,
    pub body_text: String,
    #[serde(default)]
    pub body_html: Option<String>,
    #[serde(default)]
    pub attachments: Vec<SendAttachment>,
    pub reply_to_thread_id: Option<String>,
    pub in_reply_to: Option<String>,
    #[serde(default)]
    pub immediate: bool,
    /// Optional scheduled Unix timestamp (`Send later`). Overrides undo-send delay when in the future.
    #[serde(default)]
    pub send_at: Option<i64>,
    /// Optional iTIP `text/calendar; method=REPLY` payload for calendar RSVP replies.
    #[serde(default)]
    pub ics_reply: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlateTextLine {
    pub x: f32,
    pub y: f32,
    pub h: f32,
    pub text: String,
    /// Logical x coordinate of each character boundary in `text` (len == text.chars().count() + 1).
    pub char_x: Vec<f32>,
    #[serde(default)]
    pub href: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlateLink {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub href: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlateImage {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub src: String,
    #[serde(default)]
    pub alt: String,
    #[serde(default)]
    pub href: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlateLayout {
    pub logical_w: f32,
    pub logical_h: f32,
    pub lines: Vec<PlateTextLine>,
    pub links: Vec<PlateLink>,
    pub images: Vec<PlateImage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutboxItem {
    pub id: String,
    pub account_id: String,
    pub to_addrs: Vec<String>,
    pub subject: String,
    pub send_after: i64,
    pub status: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OtpInfo {
    pub code: String,
    pub service: String,
    pub account_id: String,
    pub account_label: String,
    pub thread_id: String,
    pub msg_id: String,
    pub ts: i64,
    pub expires_at: i64,
    pub attempt_count: usize,
    #[serde(default)]
    pub verify_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusResponse {
    pub accounts: Vec<Account>,
    pub total_messages: i64,
    pub split_counts: SplitCounts,
    pub mailbox_counts: MailboxCounts,
    pub last_sync_at: Option<i64>,
    pub pending_outbox: Vec<OutboxItem>,
    #[serde(default)]
    pub latest_otp: Option<OtpInfo>,
    #[serde(default)]
    pub recent_otps: Vec<OtpInfo>,
    #[serde(default)]
    pub sender_rules: Vec<SenderRule>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SplitCounts {
    pub important: i64,
    pub waiting: i64,
    pub receipts: i64,
    pub feeds: i64,
    pub everything: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MailboxCounts {
    pub inbox: i64,
    pub waiting: i64,
    pub snoozed: i64,
    pub drafts: i64,
    pub sent: i64,
    pub done: i64,
    /// Threads under "Needs you"; absent when the decisions model is not set up.
    #[serde(default)]
    pub needs: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContactSuggestion {
    pub email: String,
    pub name: String,
    /// `"mail"`, `"directory"`, or `"both"`
    pub source: String,
    pub sent_count: i64,
    pub recv_count: i64,
    pub last_ts: Option<i64>,
    #[serde(default)]
    pub job_title: Option<String>,
    #[serde(default)]
    pub department: Option<String>,
    #[serde(default)]
    pub office_location: Option<String>,
    #[serde(default)]
    pub company: Option<String>,
    #[serde(default)]
    pub same_account: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContactSuggestResponse {
    pub query: String,
    pub account_id: String,
    pub items: Vec<ContactSuggestion>,
    pub remote_available: bool,
    pub remote_used: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContactProfile {
    pub email: String,
    pub name: String,
    pub source: String,
    #[serde(default)]
    pub job_title: Option<String>,
    #[serde(default)]
    pub department: Option<String>,
    #[serde(default)]
    pub office_location: Option<String>,
    #[serde(default)]
    pub company: Option<String>,
    pub thread_count: i64,
    pub sent_count: i64,
    pub recv_count: i64,
    pub last_ts: Option<i64>,
    /// The latest threads with this person: subject and when.
    #[serde(default)]
    pub recent: Vec<(String, i64)>,
    /// The first time mail passed between you.
    #[serde(default)]
    pub first_ts: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectoryCapability {
    pub account_id: String,
    pub provider: Provider,
    pub remote_enabled: bool,
    pub active_backends: Vec<String>,
    pub missing_scopes: Vec<String>,
}

/// Strip `Re:` / `Fwd:` / `[list-tag]` noise for thread grouping & cleaner scannable display.
pub fn normalize_subject(raw: &str) -> String {
    let mut s = raw.trim();
    loop {
        let lower = s.to_ascii_lowercase();
        if let Some(rest) = lower
            .strip_prefix("re:")
            .or_else(|| lower.strip_prefix("fwd:"))
            .or_else(|| lower.strip_prefix("fw:"))
        {
            let cut = s.len() - rest.len();
            s = s[cut..].trim_start();
        } else {
            break;
        }
    }
    if s.is_empty() {
        "(no subject)".to_string()
    } else {
        s.to_string()
    }
}

/// Separate the new words an author actually wrote from quoted history & boilerplate signatures.
/// Everything from the first quote marker on, with `>` marks taken off: the history a reply
/// carries under the words its author wrote. `None` when there is no marker.
pub fn quoted_tail(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out: Vec<String> = Vec::new();
    let mut in_tail = false;
    for i in 0..lines.len() {
        let trimmed = lines[i].trim();
        if !in_tail {
            let lower = trimmed.to_ascii_lowercase();
            let boundary = (lower.starts_with("on ") && lower.ends_with("wrote:"))
                || (lower.starts_with("on ")
                    && i + 1 < lines.len()
                    && lines[i + 1].trim().to_ascii_lowercase().ends_with("wrote:"))
                || trimmed == "-----Original Message-----"
                || trimmed.starts_with("________________________________")
                || (trimmed.starts_with("From:") && i + 1 < lines.len() && lines[i + 1].trim().starts_with("Sent:"));
            if boundary {
                in_tail = true;
            } else if trimmed == "--" || trimmed == "Sent from my iPhone" {
                return None;
            } else if trimmed.starts_with('>') {
                out.push(trimmed.trim_start_matches(['>', ' ']).to_string());
                continue;
            } else {
                continue;
            }
        }
        if trimmed.starts_with("________________________________") {
            continue;
        }
        out.push(trimmed.trim_start_matches('>').trim_start_matches([' ', '>']).to_string());
    }
    let joined = out.join("\n");
    (!joined.trim().is_empty()).then_some(joined)
}

pub fn strip_quotes(text: &str) -> (String, Option<String>) {
    let mut kept: Vec<&str> = Vec::new();
    let mut quoted: Option<String> = None;

    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();

        // Standard RFC / Gmail / Apple Mail quote boundary ("On Mon, ... wrote:")
        let lower = trimmed.to_ascii_lowercase();
        if (lower.starts_with("on ") && lower.ends_with("wrote:"))
            || (lower.starts_with("on ")
                && i + 1 < lines.len()
                && lines[i + 1].trim().to_ascii_lowercase().ends_with("wrote:"))
            || trimmed == "-----Original Message-----"
            || trimmed.starts_with("________________________________")
            || (trimmed.starts_with("From:")
                && i + 1 < lines.len()
                && lines[i + 1].trim().starts_with("Sent:"))
        {
            // Grab first meaningful quoted line for the subtle inline quote reference.
            for qline in &lines[i + 1..] {
                let q = qline.trim().trim_start_matches('>').trim();
                if !q.is_empty()
                    && !q.to_ascii_lowercase().ends_with("wrote:")
                    && !q.starts_with("From:")
                    && !q.starts_with("Sent:")
                    && !q.starts_with("To:")
                    && !q.starts_with("Subject:")
                {
                    quoted = Some(truncate_chars(q, 120));
                    break;
                }
            }
            break;
        }

        // Standard signature divider
        if trimmed == "--" || trimmed == "-- " || trimmed == "Sent from my iPhone" {
            break;
        }

        // Inline `>` quote line: capture snippet if we haven't yet, keep going if interleaved reply follows
        if trimmed.starts_with('>') {
            if quoted.is_none() {
                let q = trimmed.trim_start_matches('>').trim();
                if !q.is_empty() {
                    quoted = Some(truncate_chars(q, 120));
                }
            }
            i += 1;
            continue;
        }

        kept.push(lines[i]);
        i += 1;
    }

    let cleaned = kept.join("\n").trim().to_string();
    let final_body = if cleaned.is_empty() {
        text.trim().to_string()
    } else {
        cleaned
    };
    (final_body, quoted)
}

/// First readable sentence (up to ~110 chars) for folded earlier messages in long threads.
pub fn first_sentence(clean_body: &str) -> String {
    let one_line = clean_body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if one_line.is_empty() {
        return String::new();
    }
    if let Some(pos) = one_line.find(". ").or_else(|| one_line.find("? ")).or_else(|| one_line.find("! ")) {
        let end = pos + 1;
        if end <= 115 {
            return one_line[..end].to_string();
        }
    }
    truncate_chars(&one_line, 110)
}

pub fn truncate_chars(s: &str, max: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// Classify whether an HTML email is a designed "plate" (receipt, itinerary, newsletter with layout
/// tables / backgrounds / hero cards) versus simple human correspondence that should read as a serif letter.
pub fn detect_html_plate(html: Option<&str>) -> bool {
    let Some(h) = html else { return false };
    if h.len() < 400 {
        return false;
    }
    let low = h.to_ascii_lowercase();
    let has_table = low.contains("<table") && (low.contains("width=") || low.contains("cellpadding") || low.contains("role=\"presentation\""));
    let has_bg = low.contains("background-color:") || low.contains("bgcolor=");
    let has_style = low.contains("<style");
    let has_img = low.contains("<img");
    let score = usize::from(has_table) + usize::from(has_bg) + usize::from(has_style) + usize::from(has_img);
    score >= 2
}

/// Heuristic split assignment matching Superhuman/Notion Mail's actually-useful buckets.
pub fn classify_split(
    subject: &str,
    from_email: &str,
    list_unsubscribe: bool,
    last_is_from_me: bool,
) -> &'static str {
    if last_is_from_me {
        return "waiting";
    }
    let sub = subject.to_ascii_lowercase();
    let from = from_email.to_ascii_lowercase();

    let receipt_kw = [
        "receipt",
        "invoice",
        "itinerary",
        "confirmation",
        "order #",
        "your order",
        "flight",
        "eticket",
        "boarding",
        "statement is ready",
        "payment",
        "shipped",
        "dispatch",
        "booking",
    ];
    if receipt_kw.iter().any(|k| sub.contains(k))
        || from.contains("receipts@")
        || from.contains("billing@")
        || from.contains("orders@")
        || from.contains("stripe.com")
    {
        return "receipts";
    }

    if list_unsubscribe
        || from.contains("newsletter")
        || from.contains("digest")
        || from.contains("substack")
        || from.contains("notifications@github.com")
        || from.starts_with("noreply@")
        || from.starts_with("no-reply@")
    {
        return "feeds";
    }

    "important"
}

/// Assign a distinct, recognizable security-envelope lining pattern + OKLCH ink per account email.
pub fn default_identity_style(email: &str, idx: usize) -> (String, String, f32, f32, f32) {
    let presets = [
        ("hatch", 258.0, 0.125, 0.45),
        ("wave", 158.0, 0.095, 0.47),
        ("basket", 22.0, 0.135, 0.45),
        ("scale", 205.0, 0.085, 0.50),
        ("herring", 72.0, 0.115, 0.60),
        ("plus", 240.0, 0.020, 0.40),
        ("dots", 328.0, 0.115, 0.46),
        ("confetti", 60.0, 0.035, 0.52),
    ];
    let (pat, h, c, l) = presets[idx % presets.len()];
    let label = email.split('@').next().unwrap_or(email).to_string();
    (label, pat.into(), h, c, l)
}

/// Convert plain text from HTML when a provider only ships an HTML body.
pub fn html_to_plain(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let mut in_tag = false;
    let mut in_skip = false;
    let mut tag_buf = String::new();
    for ch in html.chars() {
        if ch == '<' {
            in_tag = true;
            tag_buf.clear();
            continue;
        }
        if ch == '>' && in_tag {
            in_tag = false;
            let t = tag_buf.trim().to_ascii_lowercase();
            let name = t.split_whitespace().next().unwrap_or("");
            if name == "style" || name == "script" || name == "head" {
                in_skip = true;
            } else if name == "/style" || name == "/script" || name == "/head" {
                in_skip = false;
            } else if matches!(name, "br" | "br/" | "p" | "/p" | "div" | "/div" | "tr" | "li" | "h1" | "h2" | "h3") {
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            continue;
        }
        if in_tag {
            if tag_buf.len() < 32 {
                tag_buf.push(ch);
            }
        } else if !in_skip {
            out.push(ch);
        }
    }
    let decoded = out
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'");
    let mut collapsed = Vec::new();
    let mut blanks = 0;
    for line in decoded.lines() {
        let t = line.trim();
        if t.is_empty() {
            blanks += 1;
            if blanks <= 1 {
                collapsed.push("");
            }
        } else {
            blanks = 0;
            collapsed.push(t);
        }
    }
    collapsed.join("\n").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_gmail_quote_and_extracts_snippet() {
        let raw = "Saturday morning in the main hall.\n\nOn Tue, Nov 24, 2026 at 8:11 PM Ada wrote:\n> Booked. Is the systems session on Saturday or Sunday?\n> I'd rather not fly out early.";
        let (clean, q) = strip_quotes(raw);
        assert_eq!(clean, "Saturday morning in the main hall.");
        assert_eq!(
            q.as_deref(),
            Some("Booked. Is the systems session on Saturday or Sunday?")
        );
    }

    #[test]
    fn classifies_splits_cleanly() {
        assert_eq!(
            classify_split("Your trip to Lisbon is confirmed", "receipts@atlanticair.example", false, false),
            "receipts"
        );
        assert_eq!(
            classify_split("Weekly Systems Notes", "newsletter@systemsnotes.example", true, false),
            "feeds"
        );
        assert_eq!(
            classify_split("Saturday trail run", "nora@patel.example", false, true),
            "waiting"
        );
        assert_eq!(
            classify_split("API rate-limit change", "liam@harborworks.io", false, false),
            "important"
        );
    }

    #[test]
    fn detects_designed_html_vs_plain_prose() {
        assert!(!detect_html_plate(Some("<div><p>Hey, see you Thursday.</p></div>")));
        let ticket = format!(
            "<html><head><style>body{{margin:0}}</style></head><body><table width=\"600\" bgcolor=\"#ffffff\"><tr><td>{}</td></tr></table></body></html>",
            "x".repeat(400)
        );
        assert!(detect_html_plate(Some(&ticket)));
    }
}


/// The ending most of these messages share, and how many share it: the last two lines when a
/// third or more end with them ("Thanks,\nAda"), else the last line when two in five do ("Ada").
/// Nothing when you do not sign off the same way that often.
pub fn common_sign_off(bodies: &[String]) -> (Option<String>, usize) {
    use std::collections::HashMap;
    if bodies.len() < 5 {
        return (None, 0);
    }
    let (mut two, mut one): (HashMap<String, usize>, HashMap<String, usize>) = (HashMap::new(), HashMap::new());
    for b in bodies {
        let lines: Vec<&str> = b.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        // a sign-off is short lines, not the end of a paragraph
        let short = |l: &str| l.chars().count() <= 40 && !l.ends_with(['?', ':']);
        if let Some(last) = lines.last().filter(|l| short(l)) {
            *one.entry((*last).to_string()).or_default() += 1;
            if lines.len() >= 3 {
                if let Some(prev) = lines.get(lines.len() - 2).filter(|l| short(l)) {
                    *two.entry(format!("{prev}\n{last}")).or_default() += 1;
                }
            }
        }
    }
    let best = |m: &HashMap<String, usize>| m.iter().max_by_key(|(k, n)| (**n, k.len())).map(|(k, n)| (k.clone(), *n));
    if let Some((t, n)) = best(&two).filter(|(_, n)| n * 3 >= bodies.len()) {
        return (Some(t), n);
    }
    if let Some((t, n)) = best(&one).filter(|(_, n)| n * 5 >= bodies.len() * 2) {
        return (Some(t), n);
    }
    (None, 0)
}

#[cfg(test)]
mod sign_off_tests {
    use super::common_sign_off;

    #[test]
    fn finds_the_ending_most_messages_share() {
        let mut bodies: Vec<String> = (0..6).map(|i| format!("Message {i} says something.\n\nThanks,\nAda")).collect();
        bodies.push("Sounds good.".into());
        bodies.push("See you then.\n\nBest,\nAda".into());
        assert_eq!(common_sign_off(&bodies), (Some("Thanks,\nAda".into()), 6));
        let mixed: Vec<String> = (0..10).map(|i| format!("Reply number {i} with its own last line {i}.")).collect();
        assert_eq!(common_sign_off(&mixed).0, None);
    }
}
