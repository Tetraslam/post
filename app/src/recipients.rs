//! Recipient fields (To / Cc / Bcc), instant local + debounced directory autocomplete,
//! and quiet typographic contact profile details — shared across full Compose and docked Reply.

use crate::client::{Cmd, ContactProfile, ContactSuggestion};
use crate::ico;
use crate::state::{Screen, State};
use crate::theme::{Th, icon, sans, serif, serif_i};
use rune::{El, Key, KeyEvent, TextEdit, Tx, col, el, row, text, text_input};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recipient {
    pub name: String,
    pub email: String,
}

impl Recipient {
    pub fn new(name: impl Into<String>, email: impl Into<String>) -> Self {
        let email = email.into().trim().to_ascii_lowercase();
        let raw_name = name.into();
        let clean_name = raw_name
            .trim()
            .trim_matches(|c| c == '"' || c == '\'' || c == '<' || c == '>' || c == ',')
            .to_string();
        let name = if clean_name.eq_ignore_ascii_case(&email) {
            String::new()
        } else {
            clean_name
        };
        Self { name, email }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim().trim_matches(|c| c == ',' || c == ';').trim();
        if s.is_empty() {
            return None;
        }
        if let (Some(a), Some(b)) = (s.find('<'), s.rfind('>')) {
            if b > a {
                let name = s[..a].trim();
                let email = s[a + 1..b].trim();
                if !email.is_empty() {
                    return Some(Self::new(name, email));
                }
            }
        }
        Some(Self::new("", s))
    }

    /// Whether this could be delivered to: something, an at sign, a host with a dot in it.
    pub fn is_valid(&self) -> bool {
        let Some((local, host)) = self.email.rsplit_once('@') else { return false };
        !local.is_empty()
            && !local.contains(char::is_whitespace)
            && host.contains('.')
            && !host.starts_with('.')
            && !host.ends_with('.')
            && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    }

    pub fn display_label(&self) -> &str {
        if self.name.is_empty() {
            &self.email
        } else {
            &self.name
        }
    }

    pub fn to_header_string(&self) -> String {
        if self.name.is_empty() || self.name.eq_ignore_ascii_case(&self.email) {
            self.email.clone()
        } else {
            format!("{} <{}>", self.name, self.email)
        }
    }
}

#[derive(Clone, Debug)]
pub struct RecipientField {
    pub items: Vec<Recipient>,
    pub input: TextEdit,
}

impl Default for RecipientField {
    fn default() -> Self {
        Self::new()
    }
}

impl RecipientField {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            input: TextEdit::new(""),
        }
    }

    pub fn from_addrs(addrs: &[String]) -> Self {
        let mut f = Self::new();
        for a in addrs {
            if let Some(r) = Recipient::parse(a) {
                f.add_unique(r);
            }
        }
        f
    }

    pub fn has_any(&self) -> bool {
        !self.items.is_empty() || !self.input.text.trim().is_empty()
    }

    pub fn add_unique(&mut self, r: Recipient) -> bool {
        if r.email.is_empty() {
            return false;
        }
        if self.items.iter().any(|x| x.email.eq_ignore_ascii_case(&r.email)) {
            return false;
        }
        self.items.push(r);
        true
    }

    pub fn commit_typed(&mut self) -> bool {
        let raw = self.input.text.clone();
        let mut committed = false;
        for part in raw.split([',', ';']) {
            if let Some(r) = Recipient::parse(part) {
                if self.add_unique(r) {
                    committed = true;
                } else {
                    committed = true;
                }
            }
        }
        if committed || !raw.trim().is_empty() {
            self.input = TextEdit::new("");
        }
        committed
    }

    pub fn to_send_addrs(&self) -> Vec<String> {
        let mut out: Vec<String> = self.items.iter().map(Recipient::to_header_string).collect();
        for part in self.input.text.split([',', ';']) {
            if let Some(r) = Recipient::parse(part) {
                if !self.items.iter().any(|x| x.email.eq_ignore_ascii_case(&r.email)) {
                    out.push(r.to_header_string());
                }
            }
        }
        out
    }

    /// Chips that are not addresses, as typed.
    pub fn bad(&self) -> Vec<String> {
        self.items.iter().filter(|r| !r.is_valid()).map(|r| r.email.clone()).collect()
    }

    /// Turn chip `idx` back into text in the input, selected, so it can be corrected or typed
    /// over. Whatever was in the input is committed first.
    pub fn edit_chip(&mut self, idx: usize) {
        if idx >= self.items.len() {
            return;
        }
        if !self.input.text.trim().is_empty() {
            self.commit_typed();
        }
        let r = self.items.remove(idx);
        let text = r.to_header_string();
        let len = text.len();
        self.input = TextEdit::new(text);
        self.input.set_selection(0, len);
    }

    pub fn contains_email(&self, email: &str) -> bool {
        self.items.iter().any(|x| x.email.eq_ignore_ascii_case(email))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RecipientTarget {
    ComposeTo,
    ComposeCc,
    ComposeBcc,
    ReplyTo,
    ReplyCc,
    ReplyBcc,
}

impl RecipientTarget {
    pub fn idx(self) -> usize {
        match self {
            Self::ComposeTo => 0,
            Self::ComposeCc => 1,
            Self::ComposeBcc => 2,
            Self::ReplyTo => 3,
            Self::ReplyCc => 4,
            Self::ReplyBcc => 5,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::ComposeTo => "compose-to",
            Self::ComposeCc => "compose-cc",
            Self::ComposeBcc => "compose-bcc",
            Self::ReplyTo => "reply-to",
            Self::ReplyCc => "reply-cc",
            Self::ReplyBcc => "reply-bcc",
        }
    }

    pub fn is_reply(self) -> bool {
        matches!(self, Self::ReplyTo | Self::ReplyCc | Self::ReplyBcc)
    }

    pub fn next_focus_key(self, st: &State) -> &'static str {
        match self {
            Self::ComposeTo => {
                if st.compose_draft.show_cc || st.compose_draft.cc.has_any() {
                    "compose-cc"
                } else if st.compose_draft.show_bcc || st.compose_draft.bcc.has_any() {
                    "compose-bcc"
                } else {
                    "compose-subject"
                }
            }
            Self::ComposeCc => {
                if st.compose_draft.show_bcc || st.compose_draft.bcc.has_any() {
                    "compose-bcc"
                } else {
                    "compose-subject"
                }
            }
            Self::ComposeBcc => "compose-subject",
            Self::ReplyTo => {
                if st.reply_draft.show_cc || st.reply_draft.cc.has_any() {
                    "reply-cc"
                } else if st.reply_draft.show_bcc || st.reply_draft.bcc.has_any() {
                    "reply-bcc"
                } else {
                    "reply-input"
                }
            }
            Self::ReplyCc => {
                if st.reply_draft.show_bcc || st.reply_draft.bcc.has_any() {
                    "reply-bcc"
                } else {
                    "reply-input"
                }
            }
            Self::ReplyBcc => "reply-input",
        }
    }

    pub fn prev_focus_key(self, st: &State) -> Option<&'static str> {
        match self {
            Self::ComposeTo | Self::ReplyTo => None,
            Self::ComposeCc => Some("compose-to"),
            Self::ComposeBcc => {
                if st.compose_draft.show_cc || st.compose_draft.cc.has_any() {
                    Some("compose-cc")
                } else {
                    Some("compose-to")
                }
            }
            Self::ReplyCc => Some("reply-to"),
            Self::ReplyBcc => {
                if st.reply_draft.show_cc || st.reply_draft.cc.has_any() {
                    Some("reply-cc")
                } else {
                    Some("reply-to")
                }
            }
        }
    }
}

pub struct AutocompleteState {
    pub open: bool,
    pub target: Option<RecipientTarget>,
    pub seq: u64,
    pub query: String,
    pub account_id: String,
    pub items: Vec<ContactSuggestion>,
    pub selected: usize,
    pub remote_available: bool,
    pub remote_loading: bool,
    pub remote_due: Option<(Instant, u64, String, String)>,
    pub anchor_rect: [f32; 4],
}

impl Default for AutocompleteState {
    fn default() -> Self {
        Self {
            open: false,
            target: None,
            seq: 0,
            query: String::new(),
            account_id: String::new(),
            items: Vec::new(),
            selected: 0,
            remote_available: false,
            remote_loading: false,
            remote_due: None,
            anchor_rect: [0.0; 4],
        }
    }
}

impl AutocompleteState {
    pub fn has_selectable_for(&self, target: RecipientTarget) -> bool {
        self.open && self.target == Some(target) && !self.items.is_empty()
    }

    pub fn close(&mut self) {
        self.open = false;
        self.target = None;
        self.items.clear();
        self.selected = 0;
        self.remote_loading = false;
        self.remote_due = None;
    }
}

#[derive(Clone, Debug)]
pub struct OpenProfilePopover {
    pub target: RecipientTarget,
    pub email: String,
    pub name: String,
    pub anchor_rect: [f32; 4],
}

pub fn field_ref(st: &State, target: RecipientTarget) -> &RecipientField {
    match target {
        RecipientTarget::ComposeTo => &st.compose_draft.to,
        RecipientTarget::ComposeCc => &st.compose_draft.cc,
        RecipientTarget::ComposeBcc => &st.compose_draft.bcc,
        RecipientTarget::ReplyTo => &st.reply_draft.to,
        RecipientTarget::ReplyCc => &st.reply_draft.cc,
        RecipientTarget::ReplyBcc => &st.reply_draft.bcc,
    }
}

pub fn field_mut(st: &mut State, target: RecipientTarget) -> &mut RecipientField {
    match target {
        RecipientTarget::ComposeTo => &mut st.compose_draft.to,
        RecipientTarget::ComposeCc => &mut st.compose_draft.cc,
        RecipientTarget::ComposeBcc => &mut st.compose_draft.bcc,
        RecipientTarget::ReplyTo => &mut st.reply_draft.to,
        RecipientTarget::ReplyCc => &mut st.reply_draft.cc,
        RecipientTarget::ReplyBcc => &mut st.reply_draft.bcc,
    }
}

pub fn profile_cache_key(account_id: &str, email: &str) -> String {
    format!("{}\0{}", account_id.to_ascii_lowercase(), email.to_ascii_lowercase())
}

pub fn on_recipient_text_changed(st: &mut State, target: RecipientTarget, tx: &mut Tx) {
    st.recipient_profile_open = None;

    // Handle pasted or typed comma/semicolon text cleanly
    let raw = field_ref(st, target).input.text.clone();
    if raw.contains(',') || raw.contains(';') {
        let ends_delim = raw.ends_with(',') || raw.ends_with(';');
        let parts: Vec<&str> = raw.split([',', ';']).collect();
        let (to_commit, tail) = if ends_delim {
            (&parts[..], "")
        } else {
            (&parts[..parts.len().saturating_sub(1)], *parts.last().unwrap_or(&""))
        };
        let f = field_mut(st, target);
        for p in to_commit {
            if let Some(r) = Recipient::parse(p) {
                f.add_unique(r);
            }
        }
        f.input = TextEdit::new(tail.trim_start());
        tx.focus(target.key(), false);
    }

    let query = field_ref(st, target).input.text.trim().to_string();
    trigger_autocomplete_query(st, target, query, tx);
}

pub fn trigger_autocomplete_query(st: &mut State, target: RecipientTarget, query: String, tx: &mut Tx) {
    if query.is_empty() {
        st.close_autocomplete();
        return;
    }
    let account_id = st
        .active_sending_account()
        .map(|a| a.id.clone())
        .unwrap_or_default();

    st.autocomplete.seq = st.autocomplete.seq.wrapping_add(1);
    let seq = st.autocomplete.seq;
    st.autocomplete.open = true;
    st.autocomplete.target = Some(target);
    st.autocomplete.query = query.clone();
    st.autocomplete.account_id = account_id.clone();
    st.autocomplete.selected = 0;
    st.autocomplete.remote_loading = false;
    if let Some(rect) = st.recipient_rects[target.idx()] {
        st.autocomplete.anchor_rect = rect;
    }

    if let Some(c) = &st.client {
        c.send(Cmd::SuggestContacts {
            seq,
            account_id: account_id.clone(),
            query: query.clone(),
            remote: false,
        });
    }

    if query.chars().count() >= 2 {
        let delay = Duration::from_millis(220);
        st.autocomplete.remote_due = Some((Instant::now() + delay, seq, account_id, query));
        tx.wake_after(delay);
    } else {
        st.autocomplete.remote_due = None;
    }
}

pub fn accept_suggestion(st: &mut State, target: RecipientTarget, idx: usize, tx: &mut Tx) {
    let Some(sugg) = st.autocomplete.items.get(idx).cloned() else {
        return;
    };
    let rec = Recipient::new(sugg.name, sugg.email);
    let f = field_mut(st, target);
    f.add_unique(rec);
    f.input = TextEdit::new("");
    st.close_autocomplete();
    st.recipient_profile_open = None;
    tx.focus(target.key(), false);
}

fn handle_recipient_key(st: &mut State, target: RecipientTarget, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let is_ctrl_n = ev.key == Key::Command('n')
        || (ev.mods.ctrl && matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("n")));
    let is_ctrl_p = ev.key == Key::Command('p')
        || (ev.mods.ctrl && matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("p")));

    if ev.mods.cmd && ev.key == Key::Enter {
        field_mut(st, target).commit_typed();
        st.close_autocomplete();
        st.recipient_profile_open = None;
        if ev.mods.shift {
            if target.is_reply() {
                st.reply_draft.schedule_open = !st.reply_draft.schedule_open;
                if st.reply_draft.schedule_open {
                    tx.focus_when_shown("reply-sched-input", false);
                }
            } else {
                st.compose_draft.schedule_open = !st.compose_draft.schedule_open;
                if st.compose_draft.schedule_open {
                    tx.focus_when_shown("compose-sched-input", false);
                }
            }
        } else if target.is_reply() {
            st.send_reply();
            tx.blur();
        } else {
            st.send_compose();
            tx.blur();
        }
        return true;
    }

    // The composer's own shortcuts (Cc, Bcc, full height) work from the address lines too.
    if ev.mods.cmd && ev.mods.shift && crate::state::handle_rich_editor_shortcut(st, target.is_reply(), ev, tx) {
        return true;
    }

    if ev.key == Key::Down || is_ctrl_n {
        if st.autocomplete.has_selectable_for(target) {
            let len = st.autocomplete.items.len();
            st.autocomplete.selected = (st.autocomplete.selected + 1) % len;
            st.request_highlighted_contact_profile();
            return true;
        }
        return false;
    }

    if ev.key == Key::Up || is_ctrl_p {
        if st.autocomplete.has_selectable_for(target) {
            let len = st.autocomplete.items.len();
            st.autocomplete.selected = (st.autocomplete.selected + len - 1) % len;
            st.request_highlighted_contact_profile();
            return true;
        }
        return false;
    }

    // Shift+Delete on a suggestion: never offer that address again
    if ev.key == Key::Delete && ev.mods.shift && st.autocomplete.has_selectable_for(target) {
        let sel = st.autocomplete.selected.min(st.autocomplete.items.len() - 1);
        st.forget_suggestion(sel);
        return true;
    }

    if ev.key == Key::Escape {
        if st.autocomplete.open && st.autocomplete.target == Some(target) {
            st.close_autocomplete();
            return true;
        }
        if st.recipient_profile_open.is_some() {
            st.recipient_profile_open = None;
            return true;
        }
        if target.is_reply() {
            st.save_draft_if_nonempty(true);
            st.reply_open = false;
            tx.blur();
        } else {
            st.save_draft_if_nonempty(false);
            st.screen = Screen::Inbox;
            tx.blur();
        }
        return true;
    }

    if let Key::Text(t) = &ev.key {
        if (t == "," || t == ";") && !ev.mods.cmd && !ev.mods.alt {
            field_mut(st, target).commit_typed();
            st.close_autocomplete();
            tx.focus(target.key(), false);
            return true;
        }
    }

    if ev.key == Key::Backspace && !ev.mods.cmd && !ev.mods.alt {
        let f = field_mut(st, target);
        if f.input.text.is_empty() && !f.items.is_empty() {
            // The last chip becomes text again, selected: type to correct it, Backspace once
            // more to delete it.
            let last = f.items.len() - 1;
            f.edit_chip(last);
            st.recipient_profile_open = None;
            st.close_autocomplete();
            tx.focus(target.key(), false);
            return true;
        }
        return false;
    }

    if ev.key == Key::Enter {
        if st.autocomplete.has_selectable_for(target) {
            let sel = st.autocomplete.selected.min(st.autocomplete.items.len() - 1);
            accept_suggestion(st, target, sel, tx);
            return true;
        }
        if !field_ref(st, target).input.text.trim().is_empty() {
            field_mut(st, target).commit_typed();
            st.close_autocomplete();
            tx.focus(target.key(), false);
            return true;
        }
        st.close_autocomplete();
        st.recipient_profile_open = None;
        tx.focus(target.next_focus_key(st), false);
        return true;
    }

    if ev.key == Key::Tab {
        if ev.mods.shift {
            st.close_autocomplete();
            st.recipient_profile_open = None;
            if let Some(prev) = target.prev_focus_key(st) {
                tx.focus(prev, false);
            }
            return true;
        }
        if st.autocomplete.has_selectable_for(target) {
            let sel = st.autocomplete.selected.min(st.autocomplete.items.len() - 1);
            accept_suggestion(st, target, sel, tx);
            return true;
        }
        if !field_ref(st, target).input.text.trim().is_empty() {
            field_mut(st, target).commit_typed();
            st.close_autocomplete();
            tx.focus(target.key(), false);
            return true;
        }
        st.close_autocomplete();
        st.recipient_profile_open = None;
        tx.focus(target.next_focus_key(st), false);
        return true;
    }

    false
}

/// Editable recipient line (`To`, `Cc`, or `Bcc`) with quiet accepted tokens and live autocomplete input.
pub fn recipient_field_row(
    s: &State,
    target: RecipientTarget,
    label: &'static str,
    label_w: f32,
    px_h: f32,
    placeholder: &'static str,
    th: Th,
    trailing: Option<El>,
) -> El {
    let f = field_ref(s, target);
    let ph = if f.items.is_empty() { placeholder } else { "" };

    let mut content = row().grow(1.0).min_w(0.0).gap(5.0).items_center().wrap();

    for (idx, rec) in f.items.iter().enumerate() {
        let is_open = s
            .recipient_profile_open
            .as_ref()
            .is_some_and(|p| p.target == target && p.email.eq_ignore_ascii_case(&rec.email));
        let bg = if is_open {
            th.ink.alpha(if th.dark { 0.14 } else { 0.09 })
        } else {
            th.ink.alpha(if th.dark { 0.065 } else { 0.045 })
        };
        let rec_email = rec.email.clone();
        let rec_name = rec.name.clone();
        let label_str = rec.display_label().to_string();

        // Something that cannot be an address is said to be one as soon as it becomes a chip:
        // outlined instead of filled, with the reason beside it.
        let valid = rec.is_valid();
        let mut words = row()
            .h(23.0)
            .gap(6.0)
            .items_center()
            .on_press(move |st: &mut State| {
                st.toggle_recipient_profile(target, rec_email.clone(), rec_name.clone());
            })
            .on_double_press_tx(move |st: &mut State, tx| {
                field_mut(st, target).edit_chip(idx);
                st.recipient_profile_open = None;
                tx.focus(target.key(), false);
            })
            .child(
                text(label_str)
                    .font(sans(12.5, if is_open { 600.0 } else { 500.0 }, 16.0))
                    .color(if valid { th.ink } else { th.ink2 })
                    .max_w(220.0)
                    .truncate(),
            );
        if !valid {
            words = words.child(text("not an address").font(crate::theme::serif_i(12.0, 400.0, 16.0)).color(th.ink).nowrap());
        }
        let token = row()
            .h(23.0)
            .pl(7.0)
            .pr(4.0)
            .gap(4.0)
            .radius(6.0)
            .items_center()
            .fill(if valid { bg } else { rune::Color::TRANSPARENT })
            .border(1.0, if valid { rune::Color::TRANSPARENT } else { th.ink.alpha(0.55) })
            .hover_fill(th.ink.alpha(if th.dark { 0.11 } else { 0.075 }))
            .child(words)
            .child(
                row()
                    .size(16.0, 16.0)
                    .radius(4.0)
                    .items_center()
                    .justify_center()
                    .hover_fill(th.wash)
                    .on_press(move |st: &mut State| {
                        let fld = field_mut(st, target);
                        if idx < fld.items.len() {
                            let removed = fld.items.remove(idx);
                            if st
                                .recipient_profile_open
                                .as_ref()
                                .is_some_and(|p| p.email.eq_ignore_ascii_case(&removed.email))
                            {
                                st.recipient_profile_open = None;
                            }
                        }
                    })
                    .child(icon(ico!("x"), 9.5, th.ink4)),
            );
        content = content.child(token);
    }

    let input_font = if target.is_reply() {
        sans(12.5, 450.0, 18.0)
    } else {
        sans(13.0, 450.0, 18.0)
    };

    content = content.child(
        text_input(&f.input, input_font)
            .key(target.key())
            .placeholder(ph, th.ink3)
            .color(th.ink)
            .grow(1.0)
            .min_w(130.0)
            .on_edit(move |st: &mut State| &mut field_mut(st, target).input)
            .on_input_change(move |st: &mut State, tx| on_recipient_text_changed(st, target, tx))
            .on_input_key(move |st: &mut State, ev, tx| handle_recipient_key(st, target, ev, tx))
            .on_focus_change(move |st: &mut State, focused, _| {
                if focused {
                    if st.autocomplete.target != Some(target) {
                        st.close_autocomplete();
                    }
                    if st.recipient_profile_open.as_ref().is_some_and(|p| p.target != target) {
                        st.recipient_profile_open = None;
                    }
                }
            }),
    );

    let mut line = row()
        .min_h(if target.is_reply() { 34.0 } else { 40.0 })
        .px(px_h)
        .py(6.0)
        .gap(if target.is_reply() { 8.0 } else { 10.0 })
        .items_center()
        .on_layout(move |st: &mut State, rect: [f32; 4]| {
            st.recipient_rects[target.idx()] = Some(rect);
            if st.autocomplete.target == Some(target) {
                st.autocomplete.anchor_rect = rect;
            }
            if let Some(pop) = &mut st.recipient_profile_open {
                if pop.target == target {
                    pop.anchor_rect = rect;
                }
            }
        })
        .child(
            text(label)
                .font(sans(if target.is_reply() { 12.0 } else { 12.5 }, 400.0, 16.0))
                .color(th.ink3)
                .w(label_w),
        )
        .child(content);

    if let Some(tr) = trailing {
        line = line.child(tr);
    }
    line
}

// ───────────────────────────────────────────────────────────── Quiet floating suggestion sheet + profile detail

pub fn view_autocomplete_overlay(s: &State, th: Th) -> Option<El> {
    let ac = &s.autocomplete;
    if !ac.open {
        return None;
    }
    let target = ac.target?;
    // Ensure the owning composer is actually visible
    if target.is_reply() {
        if s.screen != Screen::Thread || !s.reply_open {
            return None;
        }
    } else if s.screen != Screen::Compose {
        return None;
    }
    if ac.items.is_empty() && !ac.remote_loading {
        return None;
    }

    let [ax, ay, aw, ah] = ac.anchor_rect;
    let fallback_x = (s.rail_width() + 40.0).min(s.win_w - 360.0).max(16.0);
    let anchor_x = if aw > 20.0 { ax } else { fallback_x };
    let anchor_y = if aw > 20.0 { ay } else if target.is_reply() { s.win_h - 240.0 } else { 180.0 };
    let anchor_h = if ah > 0.0 { ah } else { 38.0 };

    let show_detail = !ac.items.is_empty() && (s.win_w - anchor_x) >= 500.0;
    let list_w: f32 = if show_detail { 316.0 } else { aw.clamp(300.0, 420.0) };
    let detail_w: f32 = if show_detail { 232.0 } else { 0.0 };
    let total_w = (list_w + detail_w + if show_detail { 1.0 } else { 0.0 }).min(s.win_w - 24.0);
    let popup_x = anchor_x.clamp(12.0, (s.win_w - total_w - 12.0).max(12.0));

    let visible_rows = ac.items.len().min(7).max(1);
    let est_h = (visible_rows as f32) * 42.0 + 44.0;
    let popup_y = if anchor_y + anchor_h + est_h + 10.0 <= s.win_h {
        anchor_y + anchor_h + 4.0
    } else {
        // above the field; in the docked reply, above the whole reply box so its header stays readable
        (anchor_y - est_h - if target.is_reply() { 52.0 } else { 4.0 }).max(12.0)
    };

    let sel = ac.selected.min(ac.items.len().saturating_sub(1));

    let mut list = col().w(list_w).padding(6.0).gap(2.0);
    if ac.items.is_empty() {
        list = list.child(
            row()
                .h(42.0)
                .px(10.0)
                .items_center()
                .child(
                    text("Searching directory…")
                        .font(serif_i(13.0, 400.0, 18.0))
                        .color(th.ink3),
                ),
        );
    } else {
        for (idx, item) in ac.items.iter().take(7).enumerate() {
            let active = idx == sel;
            let primary = if item.name.is_empty() {
                item.email.clone()
            } else {
                item.name.clone()
            };
            let secondary = if item.name.is_empty() {
                item.department
                    .clone()
                    .or_else(|| item.job_title.clone())
                    .unwrap_or_default()
            } else {
                item.email.clone()
            };
            let source_hint = if item.source == "directory" {
                "directory"
            } else {
                ""
            };

            let mut top_line = row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(
                    text(primary)
                        .font(sans(13.0, if active { 600.0 } else { 500.0 }, 16.0))
                        .color(th.ink)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .truncate(),
                );
            if !source_hint.is_empty() {
                top_line = top_line.child(
                    text(source_hint)
                        .font(sans(10.5, 400.0, 14.0))
                        .color(th.ink4),
                );
            }

            let mut col_text = col().grow(1.0).min_w(0.0).gap(1.0).child(top_line);
            if !secondary.is_empty() {
                col_text = col_text.child(
                    text(secondary)
                        .font(sans(11.5, 400.0, 14.0))
                        .color(th.ink3)
                        .truncate(),
                );
            }

            let mut r = row()
                .key(format!("ac-row-{idx}"))
                .w_full()
                .h(40.0)
                .px(9.0)
                .radius(7.0)
                .items_center()
                .hover_fill(th.wash)
                .on_press_tx(move |st: &mut State, tx| accept_suggestion(st, target, idx, tx))
                .child(col_text);
            if active {
                r = r.fill(th.ink.alpha(if th.dark { 0.13 } else { 0.08 }));
            }
            list = list.child(r);
        }
    }

    let mut body = row().w_full().items_stretch().child(list);

    if show_detail {
        if let Some(active_item) = ac.items.get(sel) {
            let pkey = profile_cache_key(&ac.account_id, &active_item.email);
            let prof = s.contact_profiles.get(&pkey);
            body = body
                .child(el().w(1.0).fill(th.line))
                .child(contact_detail_column(
                    active_item,
                    prof,
                    s.contact_photos.get(&active_item.email.to_ascii_lowercase()).and_then(|p| p.as_ref()),
                    detail_w,
                    th,
                ));
        }
    }

    let left_status = if ac.remote_loading {
        let acct_lbl = s
            .find_account(&ac.account_id)
            .map(|a| format!("searching {} directory…", a.label.to_ascii_lowercase()))
            .unwrap_or_else(|| "searching directory…".into());
        text(acct_lbl).font(serif_i(11.5, 400.0, 14.0)).color(th.ink3)
    } else if ac.remote_available {
        let acct_lbl = s
            .find_account(&ac.account_id)
            .map(|a| format!("{} directory", a.label.to_ascii_lowercase()))
            .unwrap_or_else(|| "directory".into());
        text(acct_lbl).font(sans(10.5, 400.0, 14.0)).color(th.ink4)
    } else {
        text("contacts").font(sans(10.5, 400.0, 14.0)).color(th.ink4)
    };

    let footer = row()
        .w_full()
        .h(26.0)
        .px(12.0)
        .items_center()
        .justify_between()
        .border_sides([1.0, 0.0, 0.0, 0.0], th.line)
        .child(left_status)
        .child(
            text("↑↓ move · ↵ accept · ⇧del never suggest · esc close")
                .font(sans(10.5, 400.0, 14.0))
                .color(th.ink4),
        );

    Some(
        col()
            .key("recipient-autocomplete-sheet")
            .absolute(popup_x, popup_y)
            .w(total_w)
            .radius(12.0)
            .fill(th.sheet)
            .border(1.0, th.edge)
            .shadow(4.0, 18.0, th.shadow.alpha(if th.dark { 0.55 } else { 0.14 }))
            .child(body)
            .child(footer),
    )
}

/// Quiet profile sheet shown when clicking an accepted recipient token.
pub fn view_recipient_profile_overlay(s: &State, th: Th) -> Option<El> {
    if s.autocomplete.open {
        return None;
    }
    let pop = s.recipient_profile_open.as_ref()?;
    if pop.target.is_reply() {
        if s.screen != Screen::Thread || !s.reply_open {
            return None;
        }
    } else if s.screen != Screen::Compose {
        return None;
    }

    let acct_id = s
        .active_sending_account()
        .map(|a| a.id.as_str())
        .unwrap_or("");
    let pkey = profile_cache_key(acct_id, &pop.email);
    let prof = s.contact_profiles.get(&pkey);

    let stub = ContactSuggestion {
        email: pop.email.clone(),
        name: pop.name.clone(),
        source: prof.map(|p| p.source.clone()).unwrap_or_else(|| "mail".into()),
        sent_count: prof.map(|p| p.sent_count).unwrap_or(0),
        recv_count: prof.map(|p| p.recv_count).unwrap_or(0),
        last_ts: prof.and_then(|p| p.last_ts),
        job_title: prof.and_then(|p| p.job_title.clone()),
        department: prof.and_then(|p| p.department.clone()),
        office_location: prof.and_then(|p| p.office_location.clone()),
        company: prof.and_then(|p| p.company.clone()),
        same_account: true,
    };

    let [ax, ay, aw, ah] = pop.anchor_rect;
    let w: f32 = 284.0;
    let est_h: f32 = 176.0;
    let popup_x = (if aw > 20.0 { ax + 48.0 } else { s.rail_width() + 80.0 })
        .clamp(12.0, (s.win_w - w - 12.0).max(12.0));
    let anchor_y = if aw > 20.0 { ay } else { 180.0 };
    let anchor_h = if ah > 0.0 { ah } else { 38.0 };
    let popup_y = if anchor_y + anchor_h + est_h + 10.0 <= s.win_h {
        anchor_y + anchor_h + 4.0
    } else {
        (anchor_y - est_h - 4.0).max(12.0)
    };

    let target = pop.target;
    let remove_email = pop.email.clone();

    let footer = row()
        .w_full()
        .h(30.0)
        .px(12.0)
        .items_center()
        .justify_between()
        .border_sides([1.0, 0.0, 0.0, 0.0], th.line)
        .child(
            row()
                .h(22.0)
                .px(6.0)
                .radius(5.0)
                .items_center()
                .hover_fill(th.wash)
                .on_press(move |st: &mut State| {
                    field_mut(st, target)
                        .items
                        .retain(|r| !r.email.eq_ignore_ascii_case(&remove_email));
                    st.recipient_profile_open = None;
                })
                .child(text("Remove").font(sans(11.5, 500.0, 14.0)).color(th.ink3)),
        )
        .child(
            row()
                .h(22.0)
                .px(6.0)
                .radius(5.0)
                .items_center()
                .hover_fill(th.wash)
                .on_press(|st: &mut State| st.recipient_profile_open = None)
                .child(text("Close").font(sans(11.5, 450.0, 14.0)).color(th.ink3)),
        );

    Some(
        el()
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .on_press(|st: &mut State| st.recipient_profile_open = None)
            .child(
                col()
                    .key("recipient-profile-popover")
                    .absolute(popup_x, popup_y)
                    .w(w)
                    .radius(12.0)
                    .fill(th.sheet)
                    .border(1.0, th.edge)
                    .shadow(4.0, 18.0, th.shadow.alpha(if th.dark { 0.55 } else { 0.14 }))
                    .on_press(|_: &mut State| {})
                    .child(contact_detail_column(&stub, prof, s.contact_photos.get(&stub.email.to_ascii_lowercase()).and_then(|p| p.as_ref()), w, th))
                    .child(footer),
            ),
    )
}

fn contact_detail_column(
    sugg: &ContactSuggestion,
    prof: Option<&ContactProfile>,
    photo: Option<&rune::Pixels>,
    width: f32,
    th: Th,
) -> El {
    let name = prof
        .map(|p| p.name.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(if sugg.name.is_empty() { &sugg.email } else { &sugg.name })
        .to_string();
    let email = sugg.email.clone();
    let email_host = email.split('@').nth(1).unwrap_or("").to_string();
    let name_is_email = name.eq_ignore_ascii_case(&email);
    let title = prof
        .and_then(|p| p.job_title.as_deref())
        .or(sugg.job_title.as_deref())
        .filter(|s| !s.trim().is_empty())
        .map(String::from);
    let dept = prof
        .and_then(|p| p.department.as_deref())
        .or(sugg.department.as_deref())
        .filter(|s| !s.trim().is_empty())
        .map(String::from);
    let office = prof
        .and_then(|p| p.office_location.as_deref())
        .or(sugg.office_location.as_deref())
        .filter(|s| !s.trim().is_empty())
        .map(String::from);
    let company = prof
        .and_then(|p| p.company.as_deref())
        .or(sugg.company.as_deref())
        .filter(|s| !s.trim().is_empty())
        .map(String::from);

    let mut c = col().w(width).px(14.0).py(12.0).gap(4.0);
    // Their picture, when a directory or your contacts hold one. Square, like a stamp.
    if let Some(px) = photo {
        c = c.child(el().size(52.0, 52.0).radius(6.0).mb(6.0).pixels(px));
    }
    c = c.child(text(name).font(serif(16.0, 500.0, 20.0)).color(th.ink).wrap());
    // A contact known only by address has that address as its heading already.
    if !name_is_email {
        c = c.child(
            text(email)
                .font(sans(11.5, 400.0, 15.0))
                .color(th.ink3)
                .truncate(),
        );
    }

    let has_org = title.is_some() || dept.is_some() || office.is_some() || company.is_some();
    if has_org {
        c = c.child(el().w_full().h(1.0).my(6.0).fill(th.line));
        if let Some(t) = title {
            c = c.child(text(t).font(sans(12.0, 500.0, 16.0)).color(th.ink2).wrap());
        }
        if let Some(d) = dept {
            c = c.child(text(d).font(sans(12.0, 400.0, 16.0)).color(th.ink3).wrap());
        } else if let Some(co) = company {
            c = c.child(text(co).font(sans(12.0, 400.0, 16.0)).color(th.ink3).wrap());
        }
        if let Some(o) = office {
            c = c.child(
                text(format!("Office · {o}"))
                    .font(sans(11.5, 400.0, 15.0))
                    .color(th.ink3)
                    .wrap(),
            );
        }
    }

    let history_line = if let Some(p) = prof {
        format_history_aside(p.thread_count, p.last_ts)
    } else if let Some(ts) = sugg.last_ts {
        format!("last {}", format_relative_date(ts))
    } else if sugg.source == "directory" {
        "no prior threads".into()
    } else {
        "loading history…".into()
    };

    // What your own mail says about them: this is all there is for most people, so it is
    // written out and not left as an empty column.
    if let Some(p) = prof {
        let host = email_host.as_str();
        let mut facts: Vec<String> = Vec::new();
        if p.sent_count > 0 || p.recv_count > 0 {
            facts.push(format!("you wrote {} · they wrote {}", p.sent_count, p.recv_count));
        }
        if let Some(first) = p.first_ts {
            facts.push(format!("in touch since {}", format_relative_date(first)));
        }
        if !has_org && !host.is_empty() {
            facts.push(host.to_string());
        }
        if !facts.is_empty() {
            c = c.child(el().w_full().h(1.0).my(6.0).fill(th.line));
            for f in facts {
                c = c.child(text(f).font(sans(11.5, 400.0, 15.0)).color(th.ink3).wrap());
            }
        }
        if !p.recent.is_empty() {
            c = c.child(text("lately").font(serif_i(12.0, 400.0, 16.0)).color(th.ink3).pt(6.0));
            for (subject, ts) in p.recent.iter().take(4) {
                c = c.child(
                    row()
                        .gap(6.0)
                        .items_center()
                        .child(text(subject.clone()).font(sans(11.5, 450.0, 15.0)).color(th.ink2).grow(1.0).shrink().min_w(0.0).truncate())
                        .child(text(crate::theme::fmt_time_short(*ts)).font(crate::theme::num(10.5, 400.0, 14.0)).color(th.ink4).nowrap()),
                );
            }
        }
    }

    c.child(el().grow(1.0).min_h(8.0)).child(
        text(history_line)
            .font(serif_i(12.5, 400.0, 17.0))
            .color(th.ink3)
            .wrap(),
    )
}

fn format_history_aside(threads: i64, last_ts: Option<i64>) -> String {
    if threads <= 0 {
        return "no prior threads".into();
    }
    let noun = if threads == 1 { "thread" } else { "threads" };
    match last_ts {
        Some(ts) => format!("{threads} {noun} · last {}", format_relative_date(ts)),
        None => format!("{threads} {noun}"),
    }
}

fn format_relative_date(ts: i64) -> String {
    use chrono::{Datelike, Local, TimeZone};
    let now = Local::now();
    let Some(dt) = Local.timestamp_opt(ts, 0).single() else {
        return String::new();
    };
    let days = (now.date_naive() - dt.date_naive()).num_days();
    if days <= 0 {
        "today".into()
    } else if days == 1 {
        "yesterday".into()
    } else if days < 7 {
        dt.format("%A").to_string().to_ascii_lowercase()
    } else if dt.year() == now.year() {
        dt.format("%b %-d").to_string()
    } else {
        dt.format("%b %-d, %Y").to_string()
    }
}
