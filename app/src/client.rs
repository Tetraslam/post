//! Non-blocking HTTP client to `postd` on 127.0.0.1:4729.
//! Requests run on a dedicated background worker thread and push events back to Rune via `mpsc` + `Waker`.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

#[derive(Debug, Clone, Deserialize)]
pub struct Account {
    pub id: String,
    pub email: String,
    pub label: String,
    pub provider: String,
    pub pattern: String,
    pub hue: f32,
    pub chroma: f32,
    pub lightness: f32,
    pub unread_count: i64,
    pub last_sync_at: Option<i64>,
    pub sync_error: Option<String>,
    #[serde(default)]
    pub last_ok_at: Option<i64>,
    #[serde(default)]
    pub synced_messages: i64,
    #[serde(default)]
    pub remote_total: i64,
    #[serde(default)]
    pub backfill_done: bool,
}

impl Account {
    /// What is wrong with this account's sync, said plainly, and what to do about it. `None`
    /// while it is healthy. A single failed attempt is not reported: it has to have been failing
    /// for ten minutes, or never have worked.
    pub fn sync_trouble(&self, now: i64) -> Option<(String, &'static str)> {
        let err = self.sync_error.as_deref()?;
        if self.last_ok_at.is_some_and(|ok| now - ok < 600) {
            return None;
        }
        let since = match self.last_ok_at {
            Some(ok) => format!("no new mail since {}", crate::theme::fmt_time_short(ok).to_lowercase()),
            None => "not syncing".to_string(),
        };
        let low = err.to_ascii_lowercase();
        let auth = ["401", "invalid_grant", "unauthorized", "authenticat", "token", "expired", "aadsts", "login"]
            .iter()
            .any(|k| low.contains(k));
        Some((since, if auth { "sign in again" } else { "the server is not answering; it will keep trying" }))
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ThreadSummary {
    pub id: String,
    pub account_id: String,
    pub account_label: String,
    pub account_email: String,
    pub subject: String,
    pub sender_name: String,
    #[allow(dead_code)]
    pub sender_email: String,
    pub snippet: String,
    pub last_ts: i64,
    pub unread: bool,
    #[allow(dead_code)]
    pub starred: bool,
    pub archived: bool,
    pub snoozed_until: Option<i64>,
    pub split: String,
    pub message_count: i64,
    pub has_attachments: bool,
    #[allow(dead_code)]
    pub has_html_plate: bool,
    /// Kept out of sight while NSFW mail is hidden.
    #[serde(default)]
    pub nsfw: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AttachmentMeta {
    #[allow(dead_code)]
    pub id: String,
    pub filename: String,
    #[allow(dead_code)]
    pub mime_type: String,
    pub size_bytes: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CalendarAttendee {
    pub name: String,
    #[allow(dead_code)]
    pub email: String,
    pub status: String,
    #[allow(dead_code)]
    pub role: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CalendarEvent {
    #[allow(dead_code)]
    pub uid: String,
    #[allow(dead_code)]
    pub sequence: i32,
    #[allow(dead_code)]
    pub method: String,
    pub status: String,
    pub summary: String,
    #[allow(dead_code)]
    pub start_ts: Option<i64>,
    #[allow(dead_code)]
    pub end_ts: Option<i64>,
    #[allow(dead_code)]
    pub all_day: bool,
    pub date_month: String,
    pub date_day: String,
    pub date_weekday: String,
    pub time_range: String,
    #[allow(dead_code)]
    pub original_tz: Option<String>,
    pub recurrence: Option<String>,
    pub location: Option<String>,
    pub meeting_url: Option<String>,
    #[allow(dead_code)]
    pub description: Option<String>,
    pub organizer_name: String,
    #[allow(dead_code)]
    pub organizer_email: String,
    pub attendees: Vec<CalendarAttendee>,
    pub my_rsvp: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SenderRule {
    pub sender_email: String,
    pub action: String,
    #[allow(dead_code)]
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
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AttachmentInfo {
    #[allow(dead_code)]
    pub filename: String,
    #[allow(dead_code)]
    pub mime_type: String,
    pub size_bytes: usize,
    pub kind: String,
    pub page_count: u32,
    #[serde(default)]
    pub text_preview: Option<String>,
    #[serde(default)]
    pub local_path: String,
}

/// Where a sign-in stands: `browser` (a page to open), `code` (a code to type on a page),
/// `done`, `failed`.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct SigninProgress {
    pub stage: String,
    pub provider: String,
    pub url: Option<String>,
    pub code: Option<String>,
    pub detail: String,
    #[serde(default)]
    pub started_at: i64,
}

/// What a forward carries besides your note, made by the daemon from the stored original.
#[derive(Debug, Clone, Deserialize)]
pub struct ForwardPrep {
    pub subject: String,
    pub block_text: String,
    pub block_html: String,
    pub attachments: Vec<ForwardFile>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ForwardFile {
    pub path: String,
    pub filename: String,
    pub size_bytes: u64,
}

/// How the author set a stretch of the body: `b`, `i`, `u`, `code`, `h1`..`h3`, `big`, `small`, `center`.
#[derive(Debug, Clone, Deserialize)]
pub struct MarkRef {
    pub start: usize,
    pub end: usize,
    pub kind: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LinkRef {
    pub start: usize,
    pub end: usize,
    pub url: String,
}

impl AttachmentMeta {
    /// A picture worth showing in the letter itself. Signature logos and icons are pictures too,
    /// but small ones; those stay as files.
    pub fn is_picture(&self) -> bool {
        let name = self.filename.to_ascii_lowercase();
        let image = self.mime_type.starts_with("image/")
            || [".png", ".jpg", ".jpeg", ".gif", ".webp"].iter().any(|e| name.ends_with(e));
        image && !name.ends_with(".svg") && self.size_bytes >= 20 * 1024
    }
}

impl LinkRef {
    /// The host of the real address, without `www.`.
    pub fn host(&self) -> String {
        let rest = self.url.split("://").nth(1).unwrap_or("");
        rest.split(['/', '?', '#']).next().unwrap_or("").trim_start_matches("www.").to_ascii_lowercase()
    }

    /// When the words of a link are themselves an address that goes somewhere else, the host
    /// the words name. That is the one way a link can lie about where it goes.
    pub fn claims(&self, label: &str) -> Option<String> {
        let l = label.trim().to_ascii_lowercase();
        if self.url.starts_with("mailto:") || l.contains(' ') || l.contains('…') || !l.contains('.') {
            return None;
        }
        let rest = l.split("://").nth(1).unwrap_or(&l);
        let said = rest.split(['/', '?', '#']).next().unwrap_or("").trim_start_matches("www.").to_string();
        let real = self.host();
        if said.is_empty() || said.contains('@') || real.is_empty() {
            return None;
        }
        let same = real == said || real.ends_with(&format!(".{said}")) || said.ends_with(&format!(".{real}"));
        (!same).then_some(said)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct MessageView {
    pub id: String,
    #[allow(dead_code)]
    pub thread_id: String,
    #[allow(dead_code)]
    pub account_id: String,
    pub rfc_message_id: String,
    pub from_name: String,
    pub from_email: String,
    pub to_addrs: Vec<String>,
    pub cc_addrs: Vec<String>,
    #[allow(dead_code)]
    pub subject: String,
    pub ts: i64,
    pub is_unread: bool,
    pub is_from_me: bool,
    pub clean_body: String,
    pub first_sentence: String,
    pub quoted_snippet: Option<String>,
    pub has_html: bool,
    #[allow(dead_code)]
    pub is_html_plate: bool,
    pub attachments: Vec<AttachmentMeta>,
    /// Links in `clean_body`, by byte range, with their real addresses.
    #[serde(default)]
    pub links: Vec<LinkRef>,
    #[serde(default)]
    pub marks: Vec<MarkRef>,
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

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct ParticipantInfo {
    pub name: String,
    pub email: String,
    pub note: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ThreadDetail {
    pub summary: ThreadSummary,
    pub messages: Vec<MessageView>,
    #[allow(dead_code)]
    pub participants: Vec<ParticipantInfo>,
    pub first_unread_idx: Option<usize>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SplitCounts {
    #[allow(dead_code)]
    pub important: i64,
    #[allow(dead_code)]
    pub waiting: i64,
    #[allow(dead_code)]
    pub receipts: i64,
    #[allow(dead_code)]
    pub feeds: i64,
    #[allow(dead_code)]
    pub everything: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MailboxCounts {
    pub inbox: i64,
    pub waiting: i64,
    pub snoozed: i64,
    pub drafts: i64,
    #[allow(dead_code)]
    pub sent: i64,
    #[allow(dead_code)]
    pub done: i64,
    /// Threads the decisions model thinks you will answer; absent when it is not set up.
    #[serde(default)]
    pub needs: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OutboxItem {
    pub id: String,
    #[allow(dead_code)]
    pub account_id: String,
    pub to_addrs: Vec<String>,
    pub subject: String,
    pub send_after: i64,
    pub status: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OtpInfo {
    pub code: String,
    pub service: String,
    pub account_id: String,
    pub account_label: String,
    pub thread_id: String,
    pub msg_id: String,
    pub ts: i64,
    #[allow(dead_code)]
    pub expires_at: i64,
    pub attempt_count: usize,
    #[serde(default)]
    pub verify_url: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct StatusResponse {
    pub accounts: Vec<Account>,
    #[allow(dead_code)]
    pub total_messages: i64,
    #[allow(dead_code)]
    pub split_counts: SplitCounts,
    pub mailbox_counts: MailboxCounts,
    pub last_sync_at: Option<i64>,
    pub pending_outbox: Vec<OutboxItem>,
    #[serde(default)]
    pub latest_otp: Option<OtpInfo>,
    #[serde(default)]
    #[allow(dead_code)]
    pub recent_otps: Vec<OtpInfo>,
    #[serde(default)]
    pub sender_rules: Vec<SenderRule>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ContactSuggestion {
    pub email: String,
    pub name: String,
    pub source: String,
    #[allow(dead_code)]
    pub sent_count: i64,
    #[allow(dead_code)]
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
    #[allow(dead_code)]
    pub same_account: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ContactSuggestResponse {
    pub query: String,
    pub account_id: String,
    pub items: Vec<ContactSuggestion>,
    pub remote_available: bool,
    #[allow(dead_code)]
    pub remote_used: bool,
}

#[derive(Debug, Clone, Deserialize)]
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
    #[allow(dead_code)]
    pub sent_count: i64,
    #[allow(dead_code)]
    pub recv_count: i64,
    pub last_ts: Option<i64>,
    #[serde(default)]
    pub recent: Vec<(String, i64)>,
    #[serde(default)]
    pub first_ts: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendAttachment {
    pub path: String,
    pub filename: String,
    #[serde(default)]
    pub mime_type: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SendRequest {
    pub account_id: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub body_text: String,
    pub body_html: Option<String>,
    pub attachments: Vec<SendAttachment>,
    pub reply_to_thread_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub immediate: bool,
    pub send_at: Option<i64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PlateTextLine {
    pub x: f32,
    pub y: f32,
    pub h: f32,
    pub text: String,
    pub char_x: Vec<f32>,
    #[serde(default)]
    #[allow(dead_code)]
    pub href: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlateLink {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub href: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlateImage {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub src: String,
    #[serde(default)]
    pub alt: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub href: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PlateLayout {
    #[allow(dead_code)]
    pub logical_w: f32,
    #[allow(dead_code)]
    pub logical_h: f32,
    pub lines: Vec<PlateTextLine>,
    pub links: Vec<PlateLink>,
    pub images: Vec<PlateImage>,
}

#[derive(Debug, Clone)]
pub struct PlateData {
    pub msg_id: String,
    pub req_width: u32,
    pub width_px: u32,
    pub height_px: u32,
    pub logical_w: f32,
    pub logical_h: f32,
    pub bg_hex: String,
    pub rgba: Vec<u8>,
    pub layout: PlateLayout,
}

#[derive(Debug, Clone)]
pub struct PreviewPlateData {
    pub tag: u64,
    pub width_px: u32,
    pub height_px: u32,
    pub logical_w: f32,
    pub logical_h: f32,
    pub bg_hex: String,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct QuickLookPageData {
    pub msg_id: String,
    pub att_idx: usize,
    pub page: u32,
    pub width_px: u32,
    pub height_px: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug)]
pub enum Cmd {
    Refresh {
        account: Option<String>,
        mailbox: String,
        split: Option<String>,
        query: String,
        offset: usize,
    },
    LoadAllInbox,
    LoadMoreInbox(usize),
    SearchCmdPalette(String),
    FetchThread(String),
    FetchPlate {
        msg_id: String,
        width: u32,
        scale: f32,
    },
    RenderPreview {
        tag: u64,
        html: String,
        width: u32,
        scale: f32,
    },
    CopyImageAsset {
        url: String,
    },
    SaveImageAsset {
        url: String,
        dest: PathBuf,
    },
    Archive(String),
    /// One operation on many threads.
    Triage { ids: Vec<String>, op: &'static str, until_ts: Option<i64>, split: Option<String> },
    /// Mark every unread inbox thread read (one account, one tab, or all).
    AllRead { account: Option<String>, split: Option<String> },
    MarkRead {
        thread_id: String,
        read: bool,
    },
    Unsubscribe(String),
    SetSenderRule {
        sender_email: String,
        action: String,
    },
    OpenQuickLook {
        msg_id: String,
        att_idx: usize,
        scale: f32,
        token: u64,
    },
    FetchSource(String),
    /// Read Spam or Trash from the servers, then list it.
    RefreshFolder(String),
    /// Put threads from Spam or Trash back in the inbox.
    RestoreThreads(Vec<String>),
    /// Say a thread's sender is always hidden (`Some(true)`), never (`Some(false)`), or the model's call.
    NsfwSender(String, Option<bool>),
    /// Stop offering an address as a recipient, or offer it again.
    HideContact { email: String, hidden: bool },
    LoadHiddenContacts,
    /// A person's picture, if their directory or your contacts hold one.
    FetchContactPhoto { account_id: String, email: String },
    /// Start signing in: `gmail`, `m365_graph` or `m365_imap`.
    SigninStart(String),
    SigninStatus,
    /// Ask what each notification setting would have shown over the last two weeks.
    NotifyPreview,
    /// Show one notification, to see what they look like.
    NotifyTest,
    /// Ask how an account's sent mail usually ends.
    SuggestSignature(String),
    /// A picture attachment, scaled for the letter.
    FetchPicture { msg_id: String, att_idx: usize },
    PrepForward(String),
    FetchQuickLookPage {
        msg_id: String,
        att_idx: usize,
        page: u32,
        scale: f32,
        /// The viewer's token when this was asked for; a page for a file no longer shown is skipped.
        token: u64,
    },
    /// Save several attachments into one folder: `(message, index, file name)` each.
    SaveAttachments { items: Vec<(String, usize, String)>, dir: PathBuf },
    SaveAttachment {
        msg_id: String,
        att_idx: usize,
        dest: PathBuf,
    },
    CopyAttachmentImage {
        msg_id: String,
        att_idx: usize,
        mime_type: String,
    },
    Rsvp {
        msg_id: String,
        status: String,
    },
    LoadDrafts,
    SaveDraft(DraftItem),
    DeleteDraft(String),
    Send(SendRequest),
    CancelOutbox(String),
    /// Try a failed send again.
    RetryOutbox(String),
    SyncNow {
        quiet: bool,
    },
    SuggestContacts {
        seq: u64,
        account_id: String,
        query: String,
        remote: bool,
    },
    FetchContactProfile {
        account_id: String,
        email: String,
        remote: bool,
    },
}

#[derive(Debug)]
pub enum Event {
    Status(StatusResponse),
    AllInbox(Vec<ThreadSummary>),
    MoreInbox(Vec<ThreadSummary>),
    Threads {
        items: Vec<ThreadSummary>,
        append: bool,
    },
    CmdPaletteMail(String, Vec<ThreadSummary>),
    Thread(ThreadDetail),
    Plate(PlateData),
    PlateFailed(String, u32),
    PreviewPlate(PreviewPlateData),
    QuickLookInfo {
        msg_id: String,
        att_idx: usize,
        info: AttachmentInfo,
    },
    Source(String, Result<crate::source_view::Source, String>),
    ForwardReady(String, Result<ForwardPrep, String>),
    Picture(QuickLookPageData),
    QuickLookPage(QuickLookPageData),
    /// The viewer scrolled to another page.
    QlScrolled { token: u64, page: u32 },
    QuickLookError(String),
    Drafts(Vec<DraftItem>),
    RsvpSaved {
        #[allow(dead_code)]
        msg_id: String,
        status: String,
        sent_reply: bool,
    },
    SentQueued(OutboxItem),
    OutboxCancelled(()),
    SyncDone {
        ok: bool,
        quiet: bool,
    },
    ContactSuggestions {
        seq: u64,
        #[allow(dead_code)]
        query: String,
        #[allow(dead_code)]
        account_id: String,
        items: Vec<ContactSuggestion>,
        remote_available: bool,
        is_remote: bool,
    },
    ContactProfile {
        account_id: String,
        profile: ContactProfile,
    },
    PushWake,
    /// Spam or Trash was read: the folder, and accounts it could not be read for.
    FolderRead(String, Vec<String>),
    HiddenContacts(Vec<String>),
    /// A contact's picture as 96x96 RGBA, or none.
    ContactPhoto { email: String, rgba: Option<Vec<u8>> },
    /// A sign-in moved on; ask where it stands.
    SigninChanged,
    Signin(SigninProgress),
    /// A desktop notification was pressed: show this thread.
    OpenThread(String),
    /// What each notification setting would have shown lately.
    NotifyPreview(serde_json::Value),
    /// How an account usually signs off, if it does.
    SignatureSuggestion(String, Option<String>),
    /// The threads `AllRead` marked read.
    AllReadDone(Vec<String>),
    Toast(String),
    Error(String),
}

pub struct Client {
    tx: Sender<Cmd>,
    fast_tx: Sender<Cmd>,
    /// Page renders for the viewer, on their own thread so a long PDF never holds up mail.
    ql_tx: Sender<Cmd>,
    ql_token: Arc<AtomicU64>,
    ev_tx: Sender<Event>,
    waker: rune::Waker,
    rx: Receiver<Event>,
}

/// What the viewer's scroll handler needs to ask for pages and say where it is. The handler
/// runs outside the app's state, so it talks to the client directly.
#[derive(Clone)]
pub struct QlHandle {
    ql_tx: Sender<Cmd>,
    ev_tx: Sender<Event>,
    waker: rune::Waker,
}

impl QlHandle {
    pub fn fetch(&self, msg_id: &str, att_idx: usize, page: u32, token: u64) {
        let _ = self.ql_tx.send(Cmd::FetchQuickLookPage {
            msg_id: msg_id.to_string(),
            att_idx,
            page,
            scale: crate::quicklook::QL_SCALE,
            token,
        });
    }

    pub fn scrolled(&self, token: u64, page: u32) {
        let _ = self.ev_tx.send(Event::QlScrolled { token, page });
        (self.waker)();
    }
}

impl Client {
    pub fn spawn(base_url: String, waker: rune::Waker) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
        let (fast_tx, fast_rx) = mpsc::channel::<Cmd>();
        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let (ql_tx, ql_rx) = mpsc::channel::<Cmd>();
        let ql_token = Arc::new(AtomicU64::new(0));
        let (handle_ev_tx, handle_waker) = (ev_tx.clone(), waker.clone());

        // Viewer pages: one at a time, newest file only.
        {
            let (base, tx, wk, live) = (base_url.clone(), ev_tx.clone(), waker.clone(), Arc::clone(&ql_token));
            thread::spawn(move || {
                let agent = ureq::Agent::new_with_defaults();
                let notify = |ev: Event| {
                    let _ = tx.send(ev);
                    (wk)();
                };
                for cmd in ql_rx {
                    if let Cmd::FetchQuickLookPage { msg_id, att_idx, page, scale, token } = cmd {
                        if token == live.load(Ordering::Relaxed) {
                            fetch_ql_page(&agent, &base, &msg_id, att_idx, page, scale, &notify);
                        }
                    }
                }
            });
        }

        // Dedicated fast-lane worker for sub-5ms local contact autocomplete & profiles
        // (never queued behind Blitz HTML renders or sync!). Remote directory lookups run
        // on detached short-lived threads so they never block typing either.
        {
            let fast_base = base_url.clone();
            let fast_ev_tx = ev_tx.clone();
            let fast_waker = waker.clone();
            thread::spawn(move || {
                let agent = ureq::Agent::new_with_defaults();
                for cmd in fast_rx {
                    match cmd {
                        Cmd::SuggestContacts {
                            seq,
                            account_id,
                            query,
                            remote,
                        } => {
                            let url = format!(
                                "{fast_base}/api/contacts/suggest?account={}&q={}&limit=8&remote={}",
                                urlencoding::encode(&account_id),
                                urlencoding::encode(&query),
                                if remote { "true" } else { "false" }
                            );
                            if remote {
                                let tx = fast_ev_tx.clone();
                                let wk = fast_waker.clone();
                                thread::spawn(move || {
                                    let a = ureq::Agent::new_with_defaults();
                                    if let Ok(mut r) = a.get(&url).call() {
                                        if let Ok(resp) = r.body_mut().read_json::<ContactSuggestResponse>() {
                                            let _ = tx.send(Event::ContactSuggestions {
                                                seq,
                                                query: resp.query,
                                                account_id: resp.account_id,
                                                items: resp.items,
                                                remote_available: resp.remote_available,
                                                is_remote: true,
                                            });
                                            (wk)();
                                        }
                                    }
                                });
                            } else if let Ok(mut r) = agent.get(&url).call() {
                                if let Ok(resp) = r.body_mut().read_json::<ContactSuggestResponse>() {
                                    let _ = fast_ev_tx.send(Event::ContactSuggestions {
                                        seq,
                                        query: resp.query,
                                        account_id: resp.account_id,
                                        items: resp.items,
                                        remote_available: resp.remote_available,
                                        is_remote: false,
                                    });
                                    (fast_waker)();
                                }
                            }
                        }
                        Cmd::FetchContactProfile {
                            account_id,
                            email,
                            remote,
                        } => {
                            let url = format!(
                                "{fast_base}/api/contacts/profile?account={}&email={}&remote={}",
                                urlencoding::encode(&account_id),
                                urlencoding::encode(&email),
                                if remote { "true" } else { "false" }
                            );
                            if remote {
                                let tx = fast_ev_tx.clone();
                                let wk = fast_waker.clone();
                                let aid = account_id.clone();
                                thread::spawn(move || {
                                    let a = ureq::Agent::new_with_defaults();
                                    if let Ok(mut r) = a.get(&url).call() {
                                        if let Ok(profile) = r.body_mut().read_json::<ContactProfile>() {
                                            let _ = tx.send(Event::ContactProfile {
                                                account_id: aid,
                                                profile,
                                            });
                                            (wk)();
                                        }
                                    }
                                });
                            } else if let Ok(mut r) = agent.get(&url).call() {
                                if let Ok(profile) = r.body_mut().read_json::<ContactProfile>() {
                                    let _ = fast_ev_tx.send(Event::ContactProfile {
                                        account_id,
                                        profile,
                                    });
                                    (fast_waker)();
                                }
                            }
                        }
                        _ => {}
                    }
                }
            });
        }

        // Real-time SSE listener: wakes Rune immediately whenever postd receives an IMAP IDLE push
        {
            let sse_url = format!("{base_url}/api/events");
            let sse_tx = ev_tx.clone();
            let sse_waker = waker.clone();
            thread::spawn(move || {
                use std::io::{BufRead, BufReader};
                loop {
                    let agent = ureq::Agent::new_with_defaults();
                    if let Ok(resp) = agent.get(&sse_url).call() {
                        let reader = BufReader::new(resp.into_body().into_reader());
                        for line in reader.lines() {
                            match line {
                                Ok(l) if l.starts_with("data:") => {
                                    // a pressed notification asks for its thread; anything else means "look again"
                                    let data = l["data:".len()..].trim();
                                    let ev = match data.strip_prefix("open:") {
                                        Some(tid) if !tid.is_empty() => Event::OpenThread(tid.to_string()),
                                        // a message that did not leave must never fail quietly
                                        _ if data.starts_with("sendfailed:") => {
                                            Event::Error(format!("NOT SENT: \"{}\". See Drafts for why, and to send it again.", &data["sendfailed:".len()..]))
                                        }
                                        _ if data == "signin" => Event::SigninChanged,
                                        _ => Event::PushWake,
                                    };
                                    let _ = sse_tx.send(ev);
                                    (sse_waker)();
                                }
                                Ok(_) => {}
                                Err(_) => break,
                            }
                        }
                    }
                    thread::sleep(std::time::Duration::from_secs(3));
                }
            });
        }

        let main_ql_tx = ql_tx.clone();
        let (photo_tx, photo_waker) = (ev_tx.clone(), waker.clone());
        thread::spawn(move || {
            let agent = ureq::Agent::new_with_defaults();
            let notify = |ev: Event| {
                let _ = ev_tx.send(ev);
                (waker)();
            };

            for cmd in cmd_rx {
                match cmd {
                    Cmd::Refresh {
                        account,
                        mailbox,
                        split,
                        query,
                        offset,
                    } => {
                        if offset == 0 {
                            let acct_q = account
                                .as_deref()
                                .map(|a| format!("?account={}", urlencoding::encode(a)))
                                .unwrap_or_default();
                            match agent.get(&format!("{base_url}/api/status{acct_q}")).call() {
                                Ok(mut r) => {
                                    if let Ok(st) = r.body_mut().read_json::<StatusResponse>() {
                                        notify(Event::Status(st));
                                    }
                                }
                                Err(e) => notify(Event::Error(format!("daemon offline ({e})"))),
                            }
                        }

                        let mut qs = vec![
                            format!("mailbox={}", urlencoding::encode(&mailbox)),
                            "limit=2000".into(),
                            format!("offset={offset}"),
                        ];
                        if let Some(a) = &account {
                            qs.push(format!("account={}", urlencoding::encode(a)));
                        }
                        if let Some(sp) = &split {
                            qs.push(format!("split={}", urlencoding::encode(sp)));
                        }
                        if !query.trim().is_empty() {
                            qs.push(format!("q={}", urlencoding::encode(query.trim())));
                        }
                        let url = format!("{base_url}/api/threads?{}", qs.join("&"));
                        if let Ok(mut r) = agent.get(&url).call() {
                            if let Ok(list) = r.body_mut().read_json::<Vec<ThreadSummary>>() {
                                notify(Event::Threads {
                                    items: list,
                                    append: offset > 0,
                                });
                            }
                        }
                    }
                    Cmd::LoadAllInbox => {
                        if let Ok(mut r) = agent.get(&format!("{base_url}/api/status")).call() {
                            if let Ok(st) = r.body_mut().read_json::<StatusResponse>() {
                                notify(Event::Status(st));
                            }
                        }
                        if let Ok(mut r) = agent
                            .get(&format!("{base_url}/api/threads?mailbox=inbox&split=everything&limit=2500&offset=0"))
                            .call()
                        {
                            if let Ok(list) = r.body_mut().read_json::<Vec<ThreadSummary>>() {
                                notify(Event::AllInbox(list));
                            }
                        }
                    }
                    Cmd::LoadMoreInbox(offset) => {
                        let url = format!(
                            "{base_url}/api/threads?mailbox=inbox&split=everything&limit=2500&offset={offset}"
                        );
                        if let Ok(mut r) = agent.get(&url).call() {
                            if let Ok(list) = r.body_mut().read_json::<Vec<ThreadSummary>>() {
                                notify(Event::MoreInbox(list));
                            }
                        }
                    }
                    Cmd::SearchCmdPalette(q) => {
                        let trimmed = q.trim();
                        if trimmed.is_empty() {
                            notify(Event::CmdPaletteMail(String::new(), Vec::new()));
                        } else {
                            // Local FTS5 across ALL 61k+ emails first (instant <8ms), with remote fallback enabled
                            let url = format!(
                                "{base_url}/api/threads?mailbox=all&q={}&limit=12&offset=0",
                                urlencoding::encode(trimmed)
                            );
                            if let Ok(mut r) = agent.get(&url).call() {
                                if let Ok(list) = r.body_mut().read_json::<Vec<ThreadSummary>>() {
                                    notify(Event::CmdPaletteMail(trimmed.to_string(), list));
                                }
                            }
                        }
                    }
                    Cmd::FetchThread(tid) => {
                        let url = format!("{base_url}/api/threads/{}", urlencoding::encode(&tid));
                        if let Ok(mut r) = agent.get(&url).call() {
                            if let Ok(detail) = r.body_mut().read_json::<ThreadDetail>() {
                                notify(Event::Thread(detail));
                            }
                        }
                    }
                    Cmd::FetchPlate {
                        msg_id,
                        width,
                        scale,
                    } => {
                        let url = format!(
                            "{base_url}/api/messages/{}/plate?width={width}&scale={scale}",
                            urlencoding::encode(&msg_id)
                        );
                        match agent.get(&url).call() {
                            Ok(mut r) => {
                                let (width_px, height_px, logical_w, logical_h, bg_hex) =
                                    parse_plate_headers(r.headers(), width);
                                match r.body_mut().with_config().limit(96 * 1024 * 1024).read_to_vec() {
                                    Ok(rgba) if !rgba.is_empty() => {
                                        // Fetch cached character/link/image hit-map (<0.5ms from warm daemon cache)
                                        let layout_url = format!(
                                            "{base_url}/api/messages/{}/layout?width={width}&scale={scale}",
                                            urlencoding::encode(&msg_id)
                                        );
                                        let layout = agent
                                            .get(&layout_url)
                                            .call()
                                            .ok()
                                            .and_then(|mut lr| lr.body_mut().read_json::<PlateLayout>().ok())
                                            .unwrap_or_default();
                                        notify(Event::Plate(PlateData {
                                            msg_id,
                                            req_width: width,
                                            width_px,
                                            height_px,
                                            logical_w,
                                            logical_h,
                                            bg_hex,
                                            rgba,
                                            layout,
                                        }));
                                    }
                                    _ => notify(Event::PlateFailed(msg_id, width)),
                                }
                            }
                            Err(_) => notify(Event::PlateFailed(msg_id, width)),
                        }
                    }
                    Cmd::RenderPreview {
                        tag,
                        html,
                        width,
                        scale,
                    } => {
                        let url = format!("{base_url}/api/render_preview");
                        let body = serde_json::json!({ "html": html, "width": width, "scale": scale });
                        if let Ok(mut r) = agent.post(&url).send_json(&body) {
                            let (width_px, height_px, logical_w, logical_h, bg_hex) =
                                parse_plate_headers(r.headers(), width);
                            if let Ok(rgba) = r.body_mut().with_config().limit(32 * 1024 * 1024).read_to_vec() {
                                if !rgba.is_empty() {
                                    notify(Event::PreviewPlate(PreviewPlateData {
                                        tag,
                                        width_px,
                                        height_px,
                                        logical_w,
                                        logical_h,
                                        bg_hex,
                                        rgba,
                                    }));
                                }
                            }
                        }
                    }
                    Cmd::CopyImageAsset { url } => {
                        let api = format!("{base_url}/api/asset?url={}", urlencoding::encode(&url));
                        match agent.get(&api).call() {
                            Ok(mut r) => {
                                let mime = r
                                    .headers()
                                    .get("content-type")
                                    .and_then(|v| v.to_str().ok())
                                    .unwrap_or("image/png")
                                    .to_string();
                                match r.body_mut().with_config().limit(16 * 1024 * 1024).read_to_vec() {
                                    Ok(bytes) if !bytes.is_empty() => {
                                        if copy_bytes_to_clipboard(&bytes, &mime) {
                                            notify(Event::Toast("Copied image".into()));
                                        } else {
                                            notify(Event::Error("Could not copy image to clipboard".into()));
                                        }
                                    }
                                    _ => notify(Event::Error("Could not load image".into())),
                                }
                            }
                            Err(_) => notify(Event::Error("Could not fetch image".into())),
                        }
                    }
                    Cmd::SaveImageAsset { url, dest } => {
                        let api = format!("{base_url}/api/asset?url={}", urlencoding::encode(&url));
                        match agent.get(&api).call() {
                            Ok(mut r) => match r.body_mut().with_config().limit(16 * 1024 * 1024).read_to_vec() {
                                Ok(bytes) if !bytes.is_empty() => match std::fs::write(&dest, &bytes) {
                                    Ok(()) => {
                                        let name = dest
                                            .file_name()
                                            .and_then(|n| n.to_str())
                                            .unwrap_or("image");
                                        notify(Event::Toast(format!("Saved {name}")));
                                    }
                                    Err(e) => notify(Event::Error(format!("Save failed: {e}"))),
                                },
                                _ => notify(Event::Error("Could not load image".into())),
                            },
                            Err(_) => notify(Event::Error("Could not fetch image".into())),
                        }
                    }
                    Cmd::Triage { ids, op, until_ts, split } => {
                        let body = serde_json::json!({ "ids": ids, "op": op, "until_ts": until_ts, "split": split });
                        if let Err(e) = agent.post(&format!("{base_url}/api/triage")).send_json(&body) {
                            notify(Event::Error(format!("That did not go through: {e}")));
                        }
                        if let Ok(mut r) = agent.get(&format!("{base_url}/api/status")).call() {
                            if let Ok(st) = r.body_mut().read_json::<StatusResponse>() {
                                notify(Event::Status(st));
                            }
                        }
                    }
                    Cmd::AllRead { account, split } => {
                        let body = serde_json::json!({ "account": account, "split": split });
                        match agent.post(&format!("{base_url}/api/triage/all_read")).send_json(&body) {
                            Ok(mut r) => {
                                let ids = r
                                    .body_mut()
                                    .read_json::<serde_json::Value>()
                                    .ok()
                                    .and_then(|v| serde_json::from_value::<Vec<String>>(v["ids"].clone()).ok())
                                    .unwrap_or_default();
                                notify(Event::AllReadDone(ids));
                            }
                            Err(e) => notify(Event::Error(format!("Could not mark them read: {e}"))),
                        }
                        if let Ok(mut r) = agent.get(&format!("{base_url}/api/status")).call() {
                            if let Ok(st) = r.body_mut().read_json::<StatusResponse>() {
                                notify(Event::Status(st));
                            }
                        }
                    }
                    Cmd::Archive(tid) => {
                        let url = format!("{base_url}/api/threads/{}/archive", urlencoding::encode(&tid));
                        let _ = agent.post(&url).send_empty();
                    }
                    Cmd::MarkRead { thread_id, read } => {
                        let act = if read { "read" } else { "unread" };
                        let url = format!("{base_url}/api/threads/{}/{act}", urlencoding::encode(&thread_id));
                        let _ = agent.post(&url).send_empty();
                    }
                    Cmd::Unsubscribe(tid) => {
                        let url = format!("{base_url}/api/threads/{}/unsubscribe", urlencoding::encode(&tid));
                        match agent.post(&url).send_empty() {
                            Ok(mut r) => {
                                if let Ok(v) = r.body_mut().read_json::<serde_json::Value>() {
                                    if v["mode"].as_str() == Some("browser") {
                                        if let Some(u) = v["url"].as_str() {
                                            let _ = std::process::Command::new("xdg-open").arg(u).spawn();
                                        }
                                    }
                                    let msg = v["message"]
                                        .as_str()
                                        .unwrap_or("Unsubscribe processed")
                                        .to_string();
                                    notify(Event::Toast(msg));
                                    if v["ok"].as_bool() == Some(true) {
                                        notify(Event::PushWake);
                                    }
                                }
                            }
                            Err(e) => notify(Event::Error(format!("Unsubscribe failed: {e}"))),
                        }
                    }
                    Cmd::SetSenderRule { sender_email, action } => {
                        let url = format!("{base_url}/api/senders/rule");
                        let body = serde_json::json!({ "sender_email": sender_email, "action": action });
                        match agent.post(&url).send_json(&body) {
                            Ok(mut r) => {
                                let aff = r
                                    .body_mut()
                                    .read_json::<serde_json::Value>()
                                    .ok()
                                    .and_then(|v| v["affected"].as_u64())
                                    .unwrap_or(0);
                                let msg = match action.as_str() {
                                    "mute" => format!("Muted {sender_email} ({aff} archived)"),
                                    "feeds" => format!("Moved {sender_email} to Newsletters"),
                                    _ => format!("Unmuted {sender_email}"),
                                };
                                notify(Event::Toast(msg));
                                notify(Event::PushWake);
                            }
                            Err(e) => notify(Event::Error(format!("Rule failed: {e}"))),
                        }
                    }
                    Cmd::OpenQuickLook { msg_id, att_idx, scale, token } => {
                        let info_url = format!(
                            "{base_url}/api/messages/{}/attachments/{att_idx}/info",
                            urlencoding::encode(&msg_id)
                        );
                        match agent.get(&info_url).call() {
                            Ok(mut r) => match r.body_mut().read_json::<AttachmentInfo>() {
                                Ok(info) => {
                                    let first = if matches!(info.kind.as_str(), "pdf" | "image") { info.page_count.clamp(1, 4) } else { 0 };
                                    notify(Event::QuickLookInfo { msg_id: msg_id.clone(), att_idx, info });
                                    for page in 1..=first {
                                        let _ = main_ql_tx.send(Cmd::FetchQuickLookPage {
                                            msg_id: msg_id.clone(),
                                            att_idx,
                                            page,
                                            scale,
                                            token,
                                        });
                                    }
                                }
                                Err(e) => notify(Event::QuickLookError(format!("Attachment info error: {e}"))),
                            },
                            Err(e) => notify(Event::QuickLookError(format!("Could not load attachment: {e}"))),
                        }
                    }
                    Cmd::PrepForward(msg_id) => {
                        let url = format!("{base_url}/api/messages/{}/forward", urlencoding::encode(&msg_id));
                        let res = match agent.get(&url).call() {
                            Ok(mut r) => r.body_mut().read_json::<ForwardPrep>().map_err(|e| e.to_string()),
                            Err(e) => Err(e.to_string()),
                        };
                        notify(Event::ForwardReady(msg_id, res));
                    }
                    Cmd::FetchPicture { msg_id, att_idx } => {
                        let url = format!(
                            "{base_url}/api/messages/{}/attachments/{att_idx}/page?page=1&scale=1&max=1280",
                            urlencoding::encode(&msg_id)
                        );
                        if let Ok(mut r) = agent.get(&url).call() {
                            let dim = |r: &ureq::http::Response<ureq::Body>, k: &str| {
                                r.headers().get(k).and_then(|v| v.to_str().ok()).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0)
                            };
                            let (w, h) = (dim(&r, "x-ql-width-px"), dim(&r, "x-ql-height-px"));
                            if let Ok(rgba) = r.body_mut().with_config().limit(32 * 1024 * 1024).read_to_vec() {
                                if w > 0 && h > 0 && rgba.len() == (w * h * 4) as usize {
                                    notify(Event::Picture(QuickLookPageData { msg_id, att_idx, page: 1, width_px: w, height_px: h, rgba }));
                                }
                            }
                        }
                    }
                    Cmd::SuggestSignature(account) => {
                        let url = format!("{base_url}/api/signature/suggest?account={}", urlencoding::encode(&account));
                        let text = agent
                            .get(&url)
                            .call()
                            .ok()
                            .and_then(|mut r| r.body_mut().read_json::<serde_json::Value>().ok())
                            .and_then(|v| v["text"].as_str().map(str::to_string));
                        notify(Event::SignatureSuggestion(account, text));
                    }
                    Cmd::NotifyPreview => {
                        if let Ok(mut r) = agent.get(&format!("{base_url}/api/notify/preview")).call() {
                            if let Ok(v) = r.body_mut().read_json::<serde_json::Value>() {
                                notify(Event::NotifyPreview(v));
                            }
                        }
                    }
                    Cmd::NotifyTest => {
                        let _ = agent.post(&format!("{base_url}/api/notify/test")).send_empty();
                    }
                    Cmd::SigninStart(provider) => {
                        let body = serde_json::json!({ "provider": provider });
                        match agent.post(&format!("{base_url}/api/accounts/signin")).send_json(&body) {
                            Ok(mut r) => {
                                if let Ok(p) = r.body_mut().read_json::<SigninProgress>() {
                                    notify(Event::Signin(p));
                                }
                            }
                            Err(e) => notify(Event::Error(format!("Could not start signing in: {e}"))),
                        }
                    }
                    Cmd::SigninStatus => {
                        if let Ok(mut r) = agent.get(&format!("{base_url}/api/accounts/signin")).call() {
                            if let Ok(p) = r.body_mut().read_json::<SigninProgress>() {
                                notify(Event::Signin(p));
                            }
                        }
                    }
                    Cmd::HideContact { email, hidden } => {
                        let body = serde_json::json!({ "email": email, "hidden": hidden });
                        if let Ok(mut r) = agent.post(&format!("{base_url}/api/contacts/hidden")).send_json(&body) {
                            if let Ok(list) = r.body_mut().read_json::<Vec<String>>() {
                                notify(Event::HiddenContacts(list));
                            }
                        }
                    }
                    Cmd::LoadHiddenContacts => {
                        if let Ok(mut r) = agent.get(&format!("{base_url}/api/contacts/hidden")).call() {
                            if let Ok(list) = r.body_mut().read_json::<Vec<String>>() {
                                notify(Event::HiddenContacts(list));
                            }
                        }
                    }
                    Cmd::FetchContactPhoto { account_id, email } => {
                        // off the main line: a directory can take seconds to say "no picture"
                        let url = format!(
                            "{base_url}/api/contacts/photo?account={}&email={}",
                            urlencoding::encode(&account_id),
                            urlencoding::encode(&email)
                        );
                        let (tx, wk) = (photo_tx.clone(), photo_waker.clone());
                        thread::spawn(move || {
                            let a = ureq::Agent::new_with_defaults();
                            let rgba = a
                                .get(&url)
                                .call()
                                .ok()
                                .and_then(|mut r| r.body_mut().read_to_vec().ok())
                                .filter(|b| b.len() == 96 * 96 * 4);
                            let _ = tx.send(Event::ContactPhoto { email, rgba });
                            (wk)();
                        });
                    }
                    Cmd::RefreshFolder(which) => {
                        // off the main line: the servers can take a while, and the thread you
                        // are looking at should not wait behind them
                        let url = format!("{base_url}/api/folders/refresh?which={which}");
                        let (tx, wk) = (photo_tx.clone(), photo_waker.clone());
                        thread::spawn(move || {
                            let a = ureq::Agent::new_with_defaults();
                            let ev = match a.post(&url).send_empty() {
                                Ok(mut r) => {
                                    let not_read = r
                                        .body_mut()
                                        .read_json::<serde_json::Value>()
                                        .ok()
                                        .and_then(|v| serde_json::from_value::<Vec<String>>(v["not_read"].clone()).ok())
                                        .unwrap_or_default();
                                    Event::FolderRead(which, not_read)
                                }
                                Err(e) => Event::Error(format!("Could not read that folder: {e}")),
                            };
                            let _ = tx.send(ev);
                            (wk)();
                        });
                    }
                    Cmd::NsfwSender(thread_id, nsfw) => {
                        let body = serde_json::json!({ "thread_id": thread_id, "nsfw": nsfw });
                        if let Err(e) = agent.post(&format!("{base_url}/api/nsfw/sender")).send_json(&body) {
                            notify(Event::Error(format!("Could not save that: {e}")));
                        }
                    }
                    Cmd::RestoreThreads(ids) => {
                        let body = serde_json::json!({ "ids": ids });
                        if let Err(e) = agent.post(&format!("{base_url}/api/folders/restore")).send_json(&body) {
                            notify(Event::Error(format!("Could not move it back: {e}")));
                        }
                    }
                    Cmd::FetchSource(msg_id) => {
                        let url = format!("{base_url}/api/messages/{}/source", urlencoding::encode(&msg_id));
                        let res = match agent.get(&url).call() {
                            Ok(mut r) => r.body_mut().read_json::<crate::source_view::Source>().map_err(|e| e.to_string()),
                            Err(e) => Err(e.to_string()),
                        };
                        notify(Event::Source(msg_id, res));
                    }
                    Cmd::FetchQuickLookPage { .. } => {}
                    Cmd::SaveAttachments { items, dir } => {
                        let (mut saved, mut failed) = (0, 0);
                        for (msg_id, att_idx, name) in &items {
                            let raw_url = format!("{base_url}/api/messages/{}/attachments/{att_idx}/raw", urlencoding::encode(msg_id));
                            let bytes = agent
                                .get(&raw_url)
                                .call()
                                .ok()
                                .and_then(|mut r| r.body_mut().with_config().limit(64 * 1024 * 1024).read_to_vec().ok());
                            // Never write over a file that is already there: "name (2).pdf".
                            let safe: String = name.chars().map(|c| if c == '/' || c == '\0' { '_' } else { c }).collect();
                            let (stem, ext) = match safe.rsplit_once('.') {
                                Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
                                _ => (safe.clone(), String::new()),
                            };
                            let mut dest = dir.join(&safe);
                            let mut n = 2;
                            while dest.exists() {
                                dest = dir.join(format!("{stem} ({n}){ext}"));
                                n += 1;
                            }
                            match bytes.map(|b| std::fs::write(&dest, b)) {
                                Some(Ok(())) => saved += 1,
                                _ => failed += 1,
                            }
                        }
                        let place = dir.file_name().and_then(|n| n.to_str()).unwrap_or("the folder");
                        if failed == 0 {
                            notify(Event::Toast(format!("Saved {saved} files to {place}")));
                        } else {
                            notify(Event::Error(format!("Saved {saved} files to {place}; {failed} could not be saved")));
                        }
                    }
                    Cmd::SaveAttachment { msg_id, att_idx, dest } => {
                        let raw_url = format!(
                            "{base_url}/api/messages/{}/attachments/{att_idx}/raw",
                            urlencoding::encode(&msg_id)
                        );
                        match agent.get(&raw_url).call() {
                            Ok(mut r) => match r.body_mut().with_config().limit(32 * 1024 * 1024).read_to_vec() {
                                Ok(bytes) => match std::fs::write(&dest, &bytes) {
                                    Ok(()) => {
                                        let name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("file");
                                        notify(Event::Toast(format!("Saved {name}")));
                                    }
                                    Err(e) => notify(Event::Error(format!("Save failed: {e}"))),
                                },
                                Err(e) => notify(Event::Error(format!("Download failed: {e}"))),
                            },
                            Err(e) => notify(Event::Error(format!("Download failed: {e}"))),
                        }
                    }
                    Cmd::CopyAttachmentImage { msg_id, att_idx, mime_type } => {
                        let raw_url = format!(
                            "{base_url}/api/messages/{}/attachments/{att_idx}/raw",
                            urlencoding::encode(&msg_id)
                        );
                        if let Ok(mut r) = agent.get(&raw_url).call() {
                            if let Ok(bytes) = r.body_mut().with_config().limit(16 * 1024 * 1024).read_to_vec() {
                                if copy_bytes_to_clipboard(&bytes, &mime_type) {
                                    notify(Event::Toast("Copied image".into()));
                                }
                            }
                        }
                    }
                    Cmd::Rsvp { msg_id, status } => {
                        let url = format!("{base_url}/api/messages/{}/rsvp", urlencoding::encode(&msg_id));
                        match agent.post(&url).send_json(&serde_json::json!({ "status": status })) {
                            Ok(mut r) => {
                                let sent_reply = r
                                    .body_mut()
                                    .read_json::<serde_json::Value>()
                                    .ok()
                                    .and_then(|v| v["sent_reply"].as_bool())
                                    .unwrap_or(false);
                                notify(Event::RsvpSaved { msg_id, status, sent_reply });
                            }
                            Err(e) => notify(Event::Error(format!("RSVP failed: {e}"))),
                        }
                    }
                    Cmd::LoadDrafts => {
                        if let Ok(mut r) = agent.get(&format!("{base_url}/api/drafts")).call() {
                            if let Ok(list) = r.body_mut().read_json::<Vec<DraftItem>>() {
                                notify(Event::Drafts(list));
                            }
                        }
                    }
                    Cmd::SaveDraft(draft) => {
                        let _ = agent.post(&format!("{base_url}/api/drafts")).send_json(&draft);
                        if let Ok(mut r) = agent.get(&format!("{base_url}/api/drafts")).call() {
                            if let Ok(list) = r.body_mut().read_json::<Vec<DraftItem>>() {
                                notify(Event::Drafts(list));
                            }
                        }
                    }
                    Cmd::DeleteDraft(id) => {
                        let url = format!("{base_url}/api/drafts/{}", urlencoding::encode(&id));
                        let _ = agent.delete(&url).call();
                        if let Ok(mut r) = agent.get(&format!("{base_url}/api/drafts")).call() {
                            if let Ok(list) = r.body_mut().read_json::<Vec<DraftItem>>() {
                                notify(Event::Drafts(list));
                            }
                        }
                    }
                    Cmd::Send(req) => {
                        let url = format!("{base_url}/api/send");
                        match agent.post(&url).send_json(&req) {
                            Ok(mut r) => {
                                if let Ok(ob) = r.body_mut().read_json::<OutboxItem>() {
                                    notify(Event::SentQueued(ob));
                                }
                            }
                            Err(e) => notify(Event::Error(format!("send failed: {e}"))),
                        }
                    }
                    Cmd::RetryOutbox(id) => {
                        let url = format!("{base_url}/api/outbox/{}/retry", urlencoding::encode(&id));
                        if let Err(e) = agent.post(&url).send_empty() {
                            notify(Event::Error(format!("Could not try again: {e}")));
                        }
                        notify(Event::PushWake);
                    }
                    Cmd::CancelOutbox(id) => {
                        let url = format!("{base_url}/api/outbox/{}/cancel", urlencoding::encode(&id));
                        if agent.post(&url).send_empty().is_ok() {
                            notify(Event::OutboxCancelled(()));
                        }
                    }
                    Cmd::SyncNow { quiet } => {
                        // on its own thread: a sync takes seconds, and nothing else should queue behind it
                        let (tx, wk, url) = (ev_tx.clone(), waker.clone(), format!("{base_url}/api/sync"));
                        thread::spawn(move || {
                            let ok = ureq::Agent::new_with_defaults().post(&url).send_empty().is_ok();
                            let _ = tx.send(Event::SyncDone { ok, quiet });
                            (wk)();
                        });
                    }
                    Cmd::SuggestContacts { .. } | Cmd::FetchContactProfile { .. } => {}
                }
            }
        });

        Self { tx: cmd_tx, fast_tx, ql_tx, ql_token, ev_tx: handle_ev_tx, waker: handle_waker, rx: ev_rx }
    }

    pub fn ql_handle(&self) -> QlHandle {
        QlHandle { ql_tx: self.ql_tx.clone(), ev_tx: self.ev_tx.clone(), waker: self.waker.clone() }
    }

    /// The file the viewer shows now. Pages asked for under an older token are not rendered.
    pub fn set_ql_token(&self, token: u64) {
        self.ql_token.store(token, Ordering::Relaxed);
    }

    pub fn send(&self, cmd: Cmd) {
        match cmd {
            Cmd::FetchQuickLookPage { .. } => {
                let _ = self.ql_tx.send(cmd);
            }
            Cmd::SuggestContacts { .. } | Cmd::FetchContactProfile { .. } => {
                let _ = self.fast_tx.send(cmd);
            }
            other => {
                let _ = self.tx.send(other);
            }
        }
    }

    pub fn drain(&self) -> Vec<Event> {
        let mut out = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            out.push(ev);
        }
        out
    }
}

fn fetch_ql_page(
    agent: &ureq::Agent,
    base_url: &str,
    msg_id: &str,
    att_idx: usize,
    page: u32,
    scale: f32,
    notify: &impl Fn(Event),
) {
    let url = format!(
        "{base_url}/api/messages/{}/attachments/{att_idx}/page?page={page}&scale={scale}",
        urlencoding::encode(msg_id)
    );
    match agent.get(&url).call() {
        Ok(mut r) => {
            let w_px = r
                .headers()
                .get("x-ql-width-px")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse().ok())
                .unwrap_or(800);
            let h_px = r
                .headers()
                .get("x-ql-height-px")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse().ok())
                .unwrap_or(1000);
            match r.body_mut().with_config().limit(48 * 1024 * 1024).read_to_vec() {
                Ok(rgba) if !rgba.is_empty() => notify(Event::QuickLookPage(QuickLookPageData {
                    msg_id: msg_id.to_string(),
                    att_idx,
                    page,
                    width_px: w_px,
                    height_px: h_px,
                    rgba,
                })),
                _ => notify(Event::QuickLookError("Could not render attachment page".into())),
            }
        }
        Err(e) => notify(Event::QuickLookError(format!("Render failed: {e}"))),
    }
}

fn parse_plate_headers(headers: &ureq::http::HeaderMap, width: u32) -> (u32, u32, f32, f32, String) {
    let h_u32 = |name: &str, d: u32| -> u32 {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse().ok())
            .unwrap_or(d)
    };
    let h_f32 = |name: &str, d: f32| -> f32 {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse().ok())
            .unwrap_or(d)
    };
    let width_px = h_u32("x-plate-width-px", width * 2);
    let height_px = h_u32("x-plate-height-px", 800);
    let logical_w = h_f32("x-plate-logical-w", width as f32);
    let logical_h = h_f32("x-plate-logical-h", 400.0);
    let bg_hex = headers
        .get("x-plate-bg")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("#ffffff")
        .to_string();
    (width_px, height_px, logical_w, logical_h, bg_hex)
}

fn copy_bytes_to_clipboard(bytes: &[u8], mime: &str) -> bool {
    use std::io::Write;
    use std::process::{Command, Stdio};
    if let Ok(mut child) = Command::new("wl-copy")
        .arg("--type")
        .arg(mime)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(bytes);
        }
        return true;
    }
    if let Ok(mut child) = Command::new("xclip")
        .args(["-selection", "clipboard", "-t", mime])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(bytes);
        }
        return true;
    }
    false
}

/// Synchronous initial snapshot loader (used in headless `--snap` or instant first paint).
pub fn fetch_initial_sync(
    base_url: &str,
) -> Option<(StatusResponse, Vec<ThreadSummary>, Option<ThreadDetail>)> {
    let agent = ureq::Agent::new_with_defaults();
    let status: StatusResponse = agent.get(&format!("{base_url}/api/status")).call().ok()?.body_mut().read_json().ok()?;
    let threads: Vec<ThreadSummary> = agent
        .get(&format!("{base_url}/api/threads?mailbox=inbox&split=everything&limit=2500&offset=0"))
        .call()
        .ok()?
        .body_mut()
        .read_json()
        .ok()?;
    let first = threads.first().and_then(|t| {
        agent
            .get(&format!("{base_url}/api/threads/{}", urlencoding::encode(&t.id)))
            .call()
            .ok()?
            .body_mut()
            .read_json::<ThreadDetail>()
            .ok()
    });
    Some((status, threads, first))
}
