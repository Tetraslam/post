//! One menu for everything you can do to a thing. The same list drives the keys, the `.` menu,
//! right-click and the command bar, so a key and its menu line can never disagree.

use crate::state::{PLATE_W, Screen, State};
use crate::theme::{Th, hint, keycap, sans, serif, serif_i};
use rune::{El, Key, KeyEvent, Span, Tx, col, el, rich, row, text};

/// Something that can be done to the target message.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    /// Always hide the thread's sender as NSFW (`true`), or never (`false`).
    NsfwSender(bool),
    Reply,
    ReplyAll,
    Forward,
    Fold,
    AsSent,
    Recipients,
    Files,
    /// Show or hide what the message quoted.
    Quoted,
    /// Open the list of the message's links.
    Links,
    /// Open link number `.0` of the target message.
    OpenLink(usize),
    /// The message as the server holds it.
    Source,
    // ── threads: the one under the cursor, or the selection ──
    OpenThread,
    Archive,
    ReadToggle,
    /// Open the list of times to snooze until.
    SnoozeMenu,
    SnoozeUntil(i64),
    Unsnooze,
    StarToggle,
    /// Open the list of tabs to move to.
    MoveMenu,
    MoveTo(&'static str),
    /// File everything from this sender under a tab, now and later.
    SenderTo(&'static str),
    Mute,
    Unsubscribe,
    SelectAll,
    /// Ask before marking every unread thread in the view read.
    AllReadAsk,
    AllReadGo,
    /// Send although something looked off. `.0` is whether it is the reply box; `.1` a scheduled time.
    SendAnyway(bool, Option<i64>),
    /// Go back to writing.
    BackToDraft(bool),
    DiscardGo(bool),
    // ── whatever `State::menu_about` names ──
    FileLook,
    FileSave,
    FileOpen,
    AccountOnly,
    AccountSync,
    AccountSignIn,
    AccountSettings,
    DraftOpen,
    DraftDelete,
    Cancel,
}

/// The thing a right-click menu was opened on, when it is not a thread or a message.
#[derive(Clone, Default)]
pub enum About {
    #[default]
    None,
    /// One file of a message: the message, its files, and which one.
    File(String, Vec<crate::client::AttachmentMeta>, usize),
    Account(String),
    Draft(crate::client::DraftItem),
}

pub struct MenuItem {
    pub act: Act,
    pub label: String,
    /// The key that does this without the menu, as written on its keycap.
    pub key: &'static str,
    /// A hairline above this line.
    pub rule: bool,
    /// A second, quieter line under the label (a link's real address).
    pub sub: Option<String>,
    /// Set before `sub` in the app's italic: "says x, goes to".
    pub warn: Option<String>,
}

pub struct Menu {
    pub x: f32,
    pub y: f32,
    pub items: Vec<MenuItem>,
    pub selected: usize,
    pub width: f32,
    /// What `Y` copies for the selected line, one per item, when the menu offers copying.
    pub copy: Vec<String>,
    pub title: Option<String>,
}

const MENU_W: f32 = 232.0;

/// What applies to the target message of the open thread, in menu order.
pub fn msg_actions(s: &State) -> Vec<MenuItem> {
    let Some(td) = &s.active_thread else { return Vec::new() };
    let idx = s.target_idx();
    let Some(m) = td.messages.get(idx) else { return Vec::new() };
    let n = td.messages.len();
    let item = |act, label: &str, key, rule| MenuItem { act, label: label.to_string(), key, rule, sub: None, warn: None };
    let mut out = vec![item(Act::Reply, "Reply", "R", false)];
    if !crate::audience::reply_targets(td, idx, true).1.is_empty() {
        out.push(item(Act::ReplyAll, "Reply to all", "A", false));
    }
    out.push(item(Act::Forward, "Forward", "W", false));
    let mut rule = true;
    let mut push = |out: &mut Vec<MenuItem>, act, label: &str, key| {
        out.push(item(act, label, key, rule));
        rule = false;
    };
    if n > 1 {
        let folded = s.collapsed_msgs.contains(&m.id);
        push(&mut out, Act::Fold, if folded { "Unfold" } else { "Fold" }, "Enter");
    }
    if m.has_html && n > 1 {
        let on = s.inline_html_msgs.contains(&m.id);
        push(&mut out, Act::AsSent, if on { "Show as text" } else { "Show as sent" }, "P");
    }
    let open = s.recipients_open.contains(&m.id);
    push(&mut out, Act::Recipients, if open { "Hide recipients" } else { "Show recipients" }, "I");
    if m.quoted_text.is_some() {
        let on = s.quoted_open.contains(&m.id);
        push(&mut out, Act::Quoted, if on { "Hide quoted" } else { "Show quoted" }, "D");
    }
    if !m.links.is_empty() {
        push(&mut out, Act::Links, &format!("Links ({})", m.links.len()), "L");
    }
    if !m.attachments.is_empty() {
        push(&mut out, Act::Files, &format!("Look at files ({})", m.attachments.len()), "Q");
    }
    push(&mut out, Act::Source, "View source", "Shift S");
    out
}

/// What applies to the thread under the cursor, or to the selection.
pub fn thread_actions(s: &State) -> Vec<MenuItem> {
    let ids = s.targets();
    if ids.is_empty() {
        return Vec::new();
    }
    let rows: Vec<&crate::client::ThreadSummary> = s.threads.iter().filter(|t| ids.contains(&t.id)).collect();
    let one = ids.len() == 1;
    let item = |act, label: &str, key, rule| MenuItem { act, label: label.to_string(), key, rule, sub: None, warn: None };
    let any_unread = rows.iter().any(|t| t.unread);
    let all_starred = !rows.is_empty() && rows.iter().all(|t| t.starred);
    let mut out = Vec::new();
    if one && s.screen == Screen::Inbox {
        out.push(item(Act::OpenThread, "Open", "Enter", false));
        out.push(item(Act::Reply, "Reply", "R", false));
        out.push(item(Act::ReplyAll, "Reply to all", "A", false));
        out.push(item(Act::Forward, "Forward", "W", false));
    }
    let first_rule = !out.is_empty();
    if matches!(s.mailbox.as_str(), "spam" | "trash") {
        // nothing is deleted from here; a thread can only be taken back out
        out.push(item(Act::Archive, "Move back to the inbox", "E", first_rule));
        return out;
    }
    out.push(item(Act::Archive, if s.mailbox == "done" { "Move back to the inbox" } else { "Archive" }, "E", first_rule));
    out.push(item(Act::ReadToggle, if any_unread { "Mark read" } else { "Mark unread" }, "M", false));
    if s.mailbox == "snoozed" {
        out.push(item(Act::Unsnooze, "Back to the inbox now", "S", false));
    } else {
        out.push(item(Act::SnoozeMenu, "Snooze until…", "S", false));
    }
    out.push(item(Act::StarToggle, if all_starred { "Remove star" } else { "Star" }, "*", false));
    out.push(item(Act::MoveMenu, "Move to a tab…", "Shift T", false));
    if one {
        out.push(item(Act::Unsubscribe, "Unsubscribe and archive", "X", true));
        out.push(item(Act::Mute, "Mute this sender", "Shift X", false));
        // only while hiding is switched on in Settings; the model misses senders whose words
        // give nothing away, and this is how you tell it
        if s.prefs.hide_nsfw {
            let hidden = rows.first().is_some_and(|t| t.nsfw);
            out.push(item(Act::NsfwSender(!hidden), if hidden { "Never hide this sender" } else { "Hide this sender (NSFW)" }, "", false));
        }
    }
    if s.screen == Screen::Inbox {
        out.push(item(Act::SelectAll, "Select everything shown", "Ctrl A", true));
        let unread = s.unread_in_view();
        if unread > 0 && s.mailbox == "inbox" {
            out.push(item(Act::AllReadAsk, &format!("Mark all {unread} unread as read…"), "", false));
        }
    }
    out
}

/// Do it, to the target message.
pub fn run(s: &mut State, act: Act, tx: &mut Tx) {
    use crate::triage::Op;
    s.menu = None;
    // Thread actions first: they do not need an open message.
    match act {
        Act::OpenThread => return s.open_selected(),
        Act::Archive if matches!(s.mailbox.as_str(), "spam" | "trash") => return s.restore_to_inbox(),
        Act::Archive => return s.triage(if s.mailbox == "done" { Op::Unarchive } else { Op::Archive }),
        Act::ReadToggle => return s.toggle_read_current(),
        Act::SnoozeMenu => return s.open_snooze_menu(),
        Act::SnoozeUntil(ts) => return s.triage(Op::Snooze(ts)),
        Act::Unsnooze => return s.triage(Op::Unsnooze),
        Act::StarToggle => {
            let ids = s.targets();
            let all = s.threads.iter().filter(|t| ids.contains(&t.id)).all(|t| t.starred)
                && s.active_thread.as_ref().is_none_or(|t| !ids.contains(&t.summary.id) || t.summary.starred);
            return s.triage(Op::Star(!all));
        }
        Act::MoveMenu => return s.open_move_menu(),
        Act::MoveTo(tab) => return s.triage(Op::Split(tab.to_string())),
        Act::SenderTo(tab) => return s.file_sender(tab),
        Act::NsfwSender(nsfw) => return s.mark_sender_nsfw(nsfw),
        Act::Mute => {
            s.mute_sender_current();
            tx.blur();
            return;
        }
        Act::Unsubscribe => {
            s.unsubscribe_current();
            tx.blur();
            return;
        }
        Act::SelectAll => return s.select_all_shown(),
        Act::AllReadAsk => return s.open_all_read_confirm(),
        Act::AllReadGo => return s.mark_all_read(),
        Act::SendAnyway(is_reply, at) => {
            s.send_confirmed = true;
            if is_reply { s.send_reply_at(at) } else { s.send_compose_at(at) }
            return;
        }
        Act::BackToDraft(is_reply) => {
            tx.focus(if is_reply { "reply-input" } else { "compose-body" }, false);
            return;
        }
        Act::DiscardGo(is_reply) => return s.discard_draft(is_reply),
        Act::FileLook | Act::FileSave | Act::FileOpen => {
            let About::File(mid, files, i) = std::mem::take(&mut s.menu_about) else { return };
            match act {
                Act::FileLook => s.open_quicklook(mid, files, i),
                Act::FileOpen => {
                    // the viewer fetches the file; once it is here it can be handed to its own app
                    s.open_quicklook(mid, files, i);
                    s.show_toast("Press O once it has loaded to open it in its own app", 3.0);
                }
                _ => {
                    let name = files.get(i).map(|f| f.filename.clone()).unwrap_or_default();
                    let opts = rune::FileDialogOptions { title: "Save attachment".into(), file_name: Some(name), ..Default::default() };
                    tx.save_file(opts, move |st: &mut State, res, _| {
                        if let Ok(Some(dest)) = res {
                            if let Some(c) = &st.client {
                                c.send(crate::client::Cmd::SaveAttachment { msg_id: mid.clone(), att_idx: i, dest });
                            }
                        }
                    });
                }
            }
            return;
        }
        Act::AccountOnly | Act::AccountSync | Act::AccountSignIn | Act::AccountSettings => {
            let About::Account(id) = std::mem::take(&mut s.menu_about) else { return };
            match act {
                Act::AccountOnly => {
                    let same = s.scope.as_deref() == Some(id.as_str());
                    s.set_scope(if same { None } else { Some(id) });
                }
                Act::AccountSync => s.sync_now(false),
                Act::AccountSignIn => {
                    if let Some(p) = s.find_account(&id).map(|a| a.provider.clone()) {
                        s.settings_tab = crate::state::SettingsTab::Accounts;
                        s.screen = Screen::Settings;
                        s.start_signin(&p);
                    }
                }
                _ => {
                    s.settings_tab = crate::state::SettingsTab::Accounts;
                    s.settings_row = 0;
                    s.screen = Screen::Settings;
                }
            }
            return;
        }
        Act::DraftOpen | Act::DraftDelete => {
            let About::Draft(d) = std::mem::take(&mut s.menu_about) else { return };
            if act == Act::DraftOpen {
                s.open_saved_draft(d, tx);
            } else {
                if let Some(c) = &s.client {
                    c.send(crate::client::Cmd::DeleteDraft(d.id.clone()));
                }
                s.drafts.retain(|x| x.id != d.id);
                s.show_toast("Draft deleted", 1.5);
            }
            return;
        }
        Act::Cancel => return,
        Act::Reply | Act::ReplyAll | Act::Forward if s.screen == Screen::Inbox => {
            s.open_selected();
        }
        _ => {}
    }
    let idx = s.target_idx();
    let Some(m) = s.active_thread.as_ref().and_then(|td| td.messages.get(idx)).cloned() else { return };
    match act {
        Act::Reply => s.open_reply(false, tx),
        Act::ReplyAll => s.open_reply(true, tx),
        Act::Forward => s.open_forward(tx),
        Act::Fold => {
            if s.collapsed_msgs.remove(&m.id) {
                s.expanded_msgs.insert(m.id.clone());
            } else {
                s.expanded_msgs.remove(&m.id);
                s.collapsed_msgs.insert(m.id.clone());
            }
            s.focused_msg_idx = Some(idx);
        }
        Act::AsSent => {
            if !m.has_html {
                s.show_toast("This message has no designed version", 1.8);
            } else if !s.inline_html_msgs.remove(&m.id) {
                s.inline_html_msgs.insert(m.id.clone());
                s.request_plate(&m.id, PLATE_W);
            }
        }
        Act::Recipients => s.toggle_recipients(tx),
        // handled above
        Act::OpenThread
        | Act::Archive
        | Act::ReadToggle
        | Act::SnoozeMenu
        | Act::SnoozeUntil(_)
        | Act::Unsnooze
        | Act::StarToggle
        | Act::MoveMenu
        | Act::MoveTo(_)
        | Act::SenderTo(_)
        | Act::NsfwSender(_)
        | Act::Mute
        | Act::Unsubscribe
        | Act::SelectAll
        | Act::AllReadAsk
        | Act::AllReadGo
        | Act::SendAnyway(..)
        | Act::BackToDraft(_)
        | Act::DiscardGo(_)
        | Act::FileLook
        | Act::FileSave
        | Act::FileOpen
        | Act::AccountOnly
        | Act::AccountSync
        | Act::AccountSignIn
        | Act::AccountSettings
        | Act::DraftOpen
        | Act::DraftDelete
        | Act::Cancel => {}
        Act::Quoted => {
            if m.quoted_text.is_none() {
                s.show_toast("This message quoted nothing", 1.8);
            } else if !s.quoted_open.remove(&m.id) {
                s.quoted_open.insert(m.id.clone());
                s.collapsed_msgs.remove(&m.id);
            }
        }
        Act::Links => s.open_links_menu(None),
        Act::Source => {
            let who = crate::thread_cards::short_name(&m.from_name, m.is_from_me).to_lowercase();
            s.source_view = Some(crate::source_view::SourceView {
                msg_id: m.id.clone(),
                what: format!("{who}, {}", crate::theme::fmt_time_short(m.ts).to_lowercase()),
                source: None,
                scroll_y: 0.0,
            });
            if let Some(c) = &s.client {
                c.send(crate::client::Cmd::FetchSource(m.id.clone()));
            }
        }
        Act::OpenLink(i) => {
            if let Some(l) = m.links.get(i) {
                let url = l.url.clone();
                s.open_link(&url, tx);
            }
        }
        Act::Files => {
            if m.attachments.is_empty() {
                if !s.open_quicklook_active() {
                    s.show_toast("No attachments on this thread", 1.8);
                }
            } else {
                s.open_quicklook(m.id.clone(), m.attachments.clone(), 0);
            }
        }
    }
}

impl State {
    /// Open the menu for message `idx`. From the keyboard it drops from the message's handle;
    /// from the pointer, where the pointer is.
    pub fn open_msg_menu(&mut self, idx: usize, at: Option<(f32, f32)>) {
        if self.screen != Screen::Thread {
            return;
        }
        self.focused_msg_idx = Some(idx);
        let items = msg_actions(self);
        if items.is_empty() {
            return;
        }
        let (x, y) = at.unwrap_or_else(|| {
            let [hx, hy, _, hh] = self.handle_rect.get();
            if hy > 0.0 { (hx, hy + hh + 4.0) } else { (self.rail_width() + 120.0, 150.0) }
        });
        let h = items.len() as f32 * 31.0 + 20.0;
        self.dropdown = None;
        self.menu = Some(Menu {
            x: x.clamp(12.0, (self.win_w - MENU_W - 12.0).max(12.0)),
            y: y.clamp(12.0, (self.win_h - h - 12.0).max(12.0)),
            items,
            selected: 0,
            width: MENU_W,
            copy: Vec::new(),
            title: None,
        });
    }

    /// Put a menu on screen: at the pointer when there is one, else in the upper middle of the
    /// window where the eye already is.
    pub fn show_menu(&mut self, items: Vec<MenuItem>, title: Option<String>, at: Option<(f32, f32)>, width: f32) {
        if items.is_empty() {
            return;
        }
        let h = items.iter().map(|i| if i.sub.is_some() { 45.0 } else { 31.0 }).sum::<f32>() + if title.is_some() { 50.0 } else { 20.0 };
        let (x, y) = at.unwrap_or(((self.win_w - width) * 0.5, (self.win_h - h) * 0.3));
        self.dropdown = None;
        self.menu = Some(Menu {
            x: x.clamp(12.0, (self.win_w - width - 12.0).max(12.0)),
            y: y.clamp(12.0, (self.win_h - h - 12.0).max(12.0)),
            items,
            selected: 0,
            width,
            copy: Vec::new(),
            title,
        });
    }

    /// Right-click on a file, an account in the rail, or a saved draft.
    pub fn open_about_menu(&mut self, about: About, at: (f32, f32)) {
        let item = |act, label: &str, key| MenuItem { act, label: label.to_string(), key, rule: false, sub: None, warn: None };
        let items = match &about {
            About::File(..) => vec![
                item(Act::FileLook, "Look at it", "Q"),
                item(Act::FileSave, "Save it…", "S"),
                item(Act::FileOpen, "Open in its own app", "O"),
            ],
            About::Account(id) => {
                let only = self.scope.as_deref() == Some(id.as_str());
                vec![
                    item(Act::AccountOnly, if only { "Show all inboxes" } else { "Show only this account" }, "Enter"),
                    item(Act::AccountSync, "Check for new mail", "N"),
                    item(Act::AccountSignIn, "Sign in again", "I"),
                    item(Act::AccountSettings, "Account settings", ","),
                ]
            }
            About::Draft(_) => vec![item(Act::DraftOpen, "Keep writing", "Enter"), item(Act::DraftDelete, "Delete draft", "D")],
            About::None => return,
        };
        self.menu_about = about;
        self.show_menu(items, None, Some(at), MENU_W);
    }

    /// `.` or right-click on a row: everything that can be done to it (or to the selection).
    pub fn open_thread_menu(&mut self, at: Option<(f32, f32)>) {
        let n = self.targets().len();
        let title = (n > 1).then(|| format!("{n} threads selected"));
        let items = thread_actions(self);
        self.show_menu(items, title, at, MENU_W + 28.0);
    }

    /// `S`: when to bring the thread back. A number picks a time.
    pub fn open_snooze_menu(&mut self) {
        if self.mailbox == "snoozed" && self.screen == Screen::Inbox {
            self.triage(crate::triage::Op::Unsnooze);
            return;
        }
        if self.targets().is_empty() {
            return;
        }
        let items = crate::triage::snooze_choices()
            .into_iter()
            .map(|(label, ts, key)| MenuItem { act: Act::SnoozeUntil(ts), label, key, rule: false, sub: None, warn: None })
            .collect();
        self.show_menu(items, Some("snooze until".into()), None, MENU_W + 28.0);
    }

    /// `Shift T`: move to another tab. Each tab says what lands in it by itself, so the sorting
    /// is not a mystery, and a sender can be filed for good.
    pub fn open_move_menu(&mut self) {
        let ids = self.targets();
        if ids.is_empty() {
            return;
        }
        let sender = match ids.as_slice() {
            [one] => self
                .threads
                .iter()
                .find(|t| &t.id == one)
                .map(|t| t.sender_email.clone())
                .or_else(|| self.active_thread.as_ref().map(|t| t.summary.sender_email.clone()))
                .filter(|e| !e.is_empty()),
            _ => None,
        };
        let tabs: [(&'static str, &'static str, &'static str, &'static str); 3] = [
            ("important", "Important", "I", "people, and anything the two below do not claim"),
            ("receipts", "Receipts", "R", "orders, invoices, payments, bookings and travel"),
            ("feeds", "Newsletters", "N", "mailing lists and senders that take no reply"),
        ];
        let mut items: Vec<MenuItem> = tabs
            .iter()
            .map(|(tab, name, key, what)| MenuItem {
                act: Act::MoveTo(tab),
                label: (*name).to_string(),
                key,
                rule: false,
                sub: Some((*what).to_string()),
                warn: None,
            })
            .collect();
        if let Some(sender) = sender {
            for (i, (tab, name, _, _)) in tabs.iter().enumerate() {
                items.push(MenuItem {
                    act: Act::SenderTo(tab),
                    label: format!("Always file {sender} under {name}"),
                    key: ["Shift I", "Shift R", "Shift N"][i],
                    rule: i == 0,
                    sub: None,
                    warn: None,
                });
            }
        }
        let title = "move to (awaiting reply fills itself: threads where you wrote last)".to_string();
        self.show_menu(items, Some(title), None, 520.0_f32.min(self.win_w - 40.0));
    }

    /// The one question asked before thousands of threads change.
    pub fn open_all_read_confirm(&mut self) {
        let n = self.unread_in_view();
        if n == 0 {
            self.show_toast("Nothing unread here", 1.6);
            return;
        }
        let scope = match (&self.scope, self.split.as_str()) {
            (None, "everything") => "every account".to_string(),
            (None, sp) => format!("{} in every account", crate::triage::tab_name(sp)),
            (Some(a), sp) => {
                let name = self.find_account(a).map(|a| a.label.clone()).unwrap_or_default();
                if sp == "everything" { name } else { format!("{} in {name}", crate::triage::tab_name(sp)) }
            }
        };
        let items = vec![
            MenuItem { act: Act::AllReadGo, label: format!("Mark {n} threads read"), key: "Enter", rule: false, sub: None, warn: None },
            MenuItem { act: Act::Cancel, label: "Leave them".into(), key: "Esc", rule: false, sub: None, warn: None },
        ];
        self.show_menu(items, Some(format!("mark all unread as read · {scope} · U undoes it")), None, 460.0_f32.min(self.win_w - 40.0));
    }

    /// Asked before a message leaves with something that looks forgotten.
    pub fn open_send_question(&mut self, what: String, is_reply: bool, send_at: Option<i64>) {
        let items = vec![
            MenuItem { act: Act::BackToDraft(is_reply), label: "Go back and fix it".into(), key: "Enter", rule: false, sub: None, warn: None },
            MenuItem { act: Act::SendAnyway(is_reply, send_at), label: "Send it as it is".into(), key: "S", rule: false, sub: None, warn: None },
        ];
        self.blur_pending = true;
        self.show_menu(items, Some(what), None, 460.0_f32.min(self.win_w - 40.0));
    }

    /// Asked before a draft with something in it is thrown away.
    pub fn open_discard_question(&mut self, what: String, is_reply: bool) {
        let items = vec![
            MenuItem { act: Act::BackToDraft(is_reply), label: "Keep writing".into(), key: "Enter", rule: false, sub: None, warn: None },
            MenuItem { act: Act::DiscardGo(is_reply), label: "Discard it".into(), key: "D", rule: false, sub: None, warn: None },
        ];
        self.blur_pending = true;
        self.show_menu(items, Some(format!("discard this draft? · {what}")), None, 400.0_f32.min(self.win_w - 40.0));
    }

    /// File a sender under a tab for good.
    pub fn file_sender(&mut self, tab: &'static str) {
        let ids = self.targets();
        let sender = self
            .threads
            .iter()
            .find(|t| ids.contains(&t.id))
            .map(|t| t.sender_email.clone())
            .or_else(|| self.active_thread.as_ref().map(|t| t.summary.sender_email.clone()))
            .filter(|e| !e.is_empty());
        let Some(sender) = sender else { return };
        let low = sender.to_ascii_lowercase();
        for t in self.threads.iter_mut().chain(self.all_inbox.iter_mut()) {
            if t.sender_email.to_ascii_lowercase() == low && t.split != "waiting" {
                t.split = tab.to_string();
            }
        }
        if let Some(c) = &self.client {
            c.send(crate::client::Cmd::SetSenderRule { sender_email: sender.clone(), action: tab.to_string() });
        }
        self.show_toast(format!("{sender} goes to {} from now on · change it in Settings", crate::triage::tab_name(tab)), 4.0);
        self.apply_local_filter();
    }

    /// `L`: the links of the target message, each with the address it really goes to. Enter or
    /// a number opens one, Y copies its address.
    pub fn open_links_menu(&mut self, select: Option<usize>) {
        let idx = self.target_idx();
        let Some(m) = self.active_thread.as_ref().and_then(|td| td.messages.get(idx)) else { return };
        if m.links.is_empty() {
            self.show_toast("No links in this message", 1.8);
            return;
        }
        const KEYS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];
        let mut items = Vec::new();
        let mut copy = Vec::new();
        for (i, l) in m.links.iter().enumerate() {
            let label = m.clean_body[l.start..l.end].to_string();
            let shown = l.url.trim_start_matches("https://").trim_start_matches("http://").trim_start_matches("mailto:");
            items.push(MenuItem {
                act: Act::OpenLink(i),
                warn: l.claims(&label).map(|said| format!("says {said}, goes to")),
                label,
                key: KEYS.get(i).copied().unwrap_or(""),
                rule: false,
                sub: Some(shown.to_string()),
            });
            copy.push(l.url.clone());
        }
        let w = 560.0_f32.min(self.win_w - 40.0);
        let h = (items.len() as f32 * 45.0 + 44.0).min(self.win_h - 80.0);
        self.dropdown = None;
        self.menu = Some(Menu {
            x: ((self.win_w - w) * 0.5).max(12.0),
            y: ((self.win_h - h) * 0.33).max(40.0),
            selected: select.unwrap_or(0).min(items.len() - 1),
            items,
            width: w,
            copy,
            title: Some("links in this message".into()),
        });
    }
}

/// Keys while a menu is open. j/k and the arrows move, Enter does the line, Esc closes, and any
/// line's own key does that line. Everything else closes the menu and is swallowed.
pub fn menu_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(menu) = &mut s.menu else { return false };
    let n = menu.items.len().max(1);
    let typed = match &ev.key {
        Key::Text(t) => Some(t.clone()),
        _ => None,
    };
    match (&ev.key, typed.as_deref()) {
        (Key::Down, _) | (_, Some("j")) => menu.selected = (menu.selected + 1) % n,
        (Key::Up, _) | (_, Some("k")) => menu.selected = (menu.selected + n - 1) % n,
        (Key::Enter, _) => {
            // Enter is also the Fold key; in the menu it always means "this line".
            if let Some(act) = menu.items.get(menu.selected).map(|i| i.act) {
                run(s, act, tx);
            }
        }
        (_, Some("y")) if !menu.copy.is_empty() => {
            if let Some(url) = menu.copy.get(menu.selected).cloned() {
                tx.copy(url);
                s.menu = None;
                s.show_toast("Copied the address", 1.6);
            }
        }
        (_, Some(t)) => {
            // "Shift S" is the capital letter; plain keys match either case.
            let hit = menu
                .items
                .iter()
                .find(|i| match i.key.strip_prefix("Shift ") {
                    Some(k) => k == t,
                    None => !i.key.is_empty() && i.key.to_lowercase() == t,
                })
                .map(|i| i.act);
            match hit {
                Some(act) => run(s, act, tx),
                None => s.menu = None,
            }
        }
        _ => s.menu = None,
    }
    true
}

pub fn view_menu(s: &State, th: Th) -> Option<El> {
    let menu = s.menu.as_ref()?;
    let mut items = col()
        .absolute(menu.x, menu.y)
        .w(menu.width)
        .max_h(s.win_h - menu.y - 20.0)
        .padding(4.0)
        .gap(1.0)
        .radius(10.0)
        .fill(th.sheet)
        .border(1.0, th.edge)
        .shadow(6.0, 24.0, th.shadow.alpha(if th.dark { 0.55 } else { 0.16 }));
    if let Some(title) = &menu.title {
        let mut head = row()
            .h(30.0)
            .px(8.0)
            .gap(12.0)
            .items_center()
            .child(text(title.clone()).font(serif_i(13.5, 400.0, 18.0)).color(th.ink3).grow(1.0));
        if !menu.copy.is_empty() {
            head = head.child(hint("Y", "copy address", th));
        }
        items = items.child(head.child(hint("Enter", if menu.copy.is_empty() { "choose" } else { "open" }, th)));
    }
    for (i, it) in menu.items.iter().enumerate() {
        if it.rule {
            items = items.child(el().h(1.0).mx(6.0).my(3.0).fill(th.line));
        }
        let act = it.act;
        let label = text(it.label.clone());
        let words = match &it.sub {
            // A link: its words as the letter sets them, and under them where it goes.
            Some(sub) => {
                let host_len = sub.find(['/', '?', '#']).unwrap_or(sub.len());
                let mut under = row().gap(5.0).items_center().min_w(0.0);
                if let Some(w) = &it.warn {
                    under = under.child(text(w.clone()).font(serif_i(12.5, 400.0, 16.0)).color(th.ink2).nowrap());
                }
                let host_len = if menu.copy.is_empty() { 0 } else { host_len };
                under = under.child(
                    rich(sub.clone(), vec![Span::new(0, host_len).weight(600.0).color(th.ink)])
                        .font(sans(12.0, 400.0, 16.0))
                        .color(th.ink3)
                        .truncate_middle()
                        .shrink()
                        .min_w(0.0),
                );
                // a link's words are set as the letter sets them; a tab's name as the app's own
                let label = if menu.copy.is_empty() {
                    label.font(sans(12.5, 500.0, 16.0))
                } else {
                    label.font(serif(14.5, 400.0, 20.0))
                };
                col().grow(1.0).shrink().min_w(0.0).child(label.color(th.ink).truncate()).child(under)
            }
            None => col().grow(1.0).child(label.font(sans(12.5, 500.0, 16.0)).color(th.ink)),
        };
        let mut r = row()
            .h(if it.sub.is_some() { 44.0 } else { 30.0 })
            .px(8.0)
            .gap(10.0)
            .radius(7.0)
            .items_center()
            .hover_fill(th.wash)
            .on_press_tx(move |st: &mut State, tx| run(st, act, tx))
            .child(words);
        if !it.key.is_empty() {
            r = r.child(keycap(it.key, th));
        }
        if menu.selected == i {
            r = r.fill(th.ink.alpha(if th.dark { 0.13 } else { 0.08 }));
        }
        items = items.child(r);
    }
    Some(el().absolute(0.0, 0.0).w_full().h_full().on_press(|st: &mut State| st.menu = None).child(items))
}
