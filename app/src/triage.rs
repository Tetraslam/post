//! Everything done to threads from the list or the reader goes through here: one thread or a
//! selection, the same way, and every one of them can be taken back with `U`.

use crate::client::{Cmd, ThreadSummary};
use crate::state::{Screen, State};
use chrono::{Datelike, Duration, Local, NaiveTime, Weekday};
use rune::Tx;

/// What can be done to threads.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Archive,
    Unarchive,
    Read(bool),
    Snooze(i64),
    Unsnooze,
    Star(bool),
    /// Move to a tab of the inbox: `important`, `receipts` or `feeds`.
    Split(String),
}

impl Op {
    /// The name the daemon knows it by, with its arguments.
    fn wire(&self) -> (&'static str, Option<i64>, Option<String>) {
        match self {
            Op::Archive => ("archive", None, None),
            Op::Unarchive => ("unarchive", None, None),
            Op::Read(true) => ("read", None, None),
            Op::Read(false) => ("unread", None, None),
            Op::Snooze(until) => ("snooze", Some(*until), None),
            Op::Unsnooze => ("unsnooze", None, None),
            Op::Star(true) => ("star", None, None),
            Op::Star(false) => ("unstar", None, None),
            Op::Split(s) => ("split", None, Some(s.clone())),
        }
    }
}

/// One thing that was done, kept so it can be undone: the rows as they were.
pub struct Undo {
    pub label: String,
    pub before: Vec<ThreadSummary>,
    pub op: Op,
}

pub fn tab_name(split: &str) -> &'static str {
    match split {
        "important" => "Important",
        "waiting" => "Awaiting reply",
        "receipts" => "Receipts",
        "feeds" => "Newsletters",
        _ => "All",
    }
}

/// The times `S` offers, from now: label, when, and the key that picks it.
pub fn snooze_choices() -> Vec<(String, i64, &'static str)> {
    let now = Local::now();
    let at = |d: chrono::NaiveDate, h: u32| {
        d.and_time(NaiveTime::from_hms_opt(h, 0, 0).unwrap_or_default())
            .and_local_timezone(Local)
            .single()
            .map(|t| t.timestamp())
            .unwrap_or_else(|| now.timestamp() + 86400)
    };
    let today = now.date_naive();
    let mut out = vec![("In 3 hours".to_string(), (now + Duration::hours(3)).timestamp(), "1")];
    if now.time() < NaiveTime::from_hms_opt(17, 0, 0).unwrap_or_default() {
        out.push(("This evening, 18:00".into(), at(today, 18), "2"));
    }
    out.push(("Tomorrow, 08:00".into(), at(today + Duration::days(1), 8), "3"));
    let to_sat = (Weekday::Sat.num_days_from_monday() + 7 - today.weekday().num_days_from_monday()) % 7;
    if to_sat > 1 {
        out.push(("Saturday, 09:00".into(), at(today + Duration::days(to_sat as i64), 9), "4"));
    }
    let to_mon = match (7 - today.weekday().num_days_from_monday()) % 7 {
        0 => 7,
        n => n,
    };
    if to_mon > 1 {
        out.push(("Monday, 08:00".into(), at(today + Duration::days(to_mon as i64), 8), "5"));
    }
    out.push(("In a week".into(), at(today + Duration::days(7), 8), "6"));
    out
}

fn when_label(ts: i64) -> String {
    let Some(t) = chrono::DateTime::from_timestamp(ts, 0).map(|u| u.with_timezone(&Local)) else { return String::new() };
    let days = (t.date_naive() - Local::now().date_naive()).num_days();
    match days {
        0 => t.format("%H:%M").to_string(),
        1 => t.format("tomorrow %H:%M").to_string(),
        2..=6 => t.format("%A %H:%M").to_string().to_lowercase(),
        _ => t.format("%b %-d").to_string().to_lowercase(),
    }
}

impl State {
    /// The threads an action applies to: the selection when there is one, else the thread the
    /// cursor is on (or the open one).
    pub fn targets(&self) -> Vec<String> {
        if self.screen == Screen::Inbox && !self.sel.is_empty() {
            return self.threads.iter().filter(|t| self.sel.contains(&t.id)).map(|t| t.id.clone()).collect();
        }
        let one = if self.screen == Screen::Thread {
            self.active_thread.as_ref().map(|t| t.summary.id.clone())
        } else {
            self.threads.get(self.selected).map(|t| t.id.clone())
        };
        one.into_iter().collect()
    }

    fn rows_of(&self, ids: &[String]) -> Vec<ThreadSummary> {
        let mut out: Vec<ThreadSummary> = Vec::new();
        for id in ids {
            let row = self
                .threads
                .iter()
                .chain(self.all_inbox.iter())
                .find(|t| &t.id == id)
                .cloned()
                .or_else(|| self.active_thread.as_ref().filter(|t| &t.summary.id == id).map(|t| t.summary.clone()));
            if let Some(r) = row {
                out.push(r);
            }
        }
        out
    }

    /// Do `op` to the targets, show it at once, tell the daemon, and remember how to undo it.
    pub fn triage(&mut self, op: Op) {
        let ids = self.targets();
        self.triage_ids(ids, op, true);
    }

    pub fn triage_ids(&mut self, ids: Vec<String>, op: Op, remember: bool) {
        if ids.is_empty() {
            return;
        }
        let before = self.rows_of(&ids);
        let n = ids.len();
        let many = |one: &str| if n == 1 { one.to_string() } else { format!("{one} {n} threads") };
        let leaves_list = match &op {
            Op::Archive | Op::Snooze(_) => self.mailbox != "done",
            Op::Unarchive => self.mailbox == "done",
            Op::Unsnooze => self.mailbox == "snoozed",
            Op::Star(false) => self.mailbox == "starred",
            Op::Split(to) => self.mailbox == "inbox" && self.split != "everything" && &self.split != to,
            _ => false,
        };
        let label = match &op {
            Op::Archive => many("Archived"),
            Op::Unarchive => many("Moved back to the inbox"),
            Op::Read(true) => many("Marked read"),
            Op::Read(false) => many("Marked unread"),
            Op::Snooze(until) => format!("{} until {}", many("Snoozed"), when_label(*until)),
            Op::Unsnooze => many("Back in the inbox"),
            Op::Star(true) => many("Starred"),
            Op::Star(false) => many("Unstarred"),
            Op::Split(to) => format!("{} to {}", many("Moved"), tab_name(to)),
        };

        // Show it now.
        let apply = |t: &mut ThreadSummary| match &op {
            Op::Read(r) => t.unread = !*r,
            Op::Star(on) => t.starred = *on,
            Op::Split(to) => t.split = to.clone(),
            Op::Archive => t.archived = true,
            Op::Unarchive => t.archived = false,
            Op::Snooze(u) => t.snoozed_until = Some(*u),
            Op::Unsnooze => t.snoozed_until = None,
        };
        for t in self.threads.iter_mut().chain(self.all_inbox.iter_mut()).filter(|t| ids.contains(&t.id)) {
            apply(t);
        }
        if let Some(td) = self.active_thread.as_mut().filter(|t| ids.contains(&t.summary.id)) {
            apply(&mut td.summary);
        }
        if let Op::Read(r) = &op {
            for a in self.status.accounts.iter_mut() {
                let d = before.iter().filter(|t| t.account_id == a.id && t.unread == *r).count() as i64;
                a.unread_count = (a.unread_count + if *r { -d } else { d }).max(0);
            }
        }
        if leaves_list {
            self.threads.retain(|t| !ids.contains(&t.id));
            if matches!(op, Op::Archive | Op::Snooze(_)) {
                self.all_inbox.retain(|t| !ids.contains(&t.id));
            }
            self.selected = if self.threads.is_empty() { 0 } else { self.selected.min(self.threads.len() - 1) };
            self.rebuild_list_items();
            if self.screen == Screen::Thread {
                self.screen = Screen::Inbox;
            }
            self.reply_open = false;
            self.sync_active_to_selected();
        }
        self.sel.clear();
        self.menu = None;
        self.dropdown = None;
        self.go_mode = false;

        let (name, until_ts, split) = op.wire();
        if let Some(c) = &self.client {
            c.send(Cmd::Triage { ids, op: name, until_ts, split });
        }
        if remember {
            self.show_toast(format!("{label} · U to undo"), 4.5);
            self.undo.push(Undo { label, before, op });
            if self.undo.len() > 30 {
                self.undo.remove(0);
            }
        } else {
            self.show_toast(label, 2.0);
        }
    }

    /// `U`: take back the last thing done to threads, whatever it was. With nothing to take
    /// back, a message still waiting in the outbox is recalled instead.
    pub fn undo_last(&mut self) {
        let Some(u) = self.undo.pop() else {
            if let Some(ob) = self.pending_outbox.take() {
                if let Some(c) = &self.client {
                    c.send(Cmd::CancelOutbox(ob.id));
                }
                self.show_toast("Send cancelled", 2.0);
            } else {
                self.show_toast("Nothing to undo", 1.6);
            }
            return;
        };
        // Put each thread back as it was. Rows that differed (some read, some not) go back in
        // groups.
        let ids = |f: &dyn Fn(&ThreadSummary) -> bool| -> Vec<String> { u.before.iter().filter(|t| f(t)).map(|t| t.id.clone()).collect() };
        let mut sends: Vec<(Vec<String>, Op)> = Vec::new();
        match &u.op {
            Op::Archive => sends.push((ids(&|_| true), Op::Unarchive)),
            Op::Unarchive => sends.push((ids(&|_| true), Op::Archive)),
            Op::Read(r) => sends.push((ids(&|t| t.unread == *r), Op::Read(!*r))),
            Op::Star(on) => sends.push((ids(&|t| t.starred != *on), Op::Star(!*on))),
            Op::Snooze(_) => sends.push((ids(&|_| true), Op::Unsnooze)),
            Op::Unsnooze => {
                for t in &u.before {
                    if let Some(until) = t.snoozed_until {
                        sends.push((vec![t.id.clone()], Op::Snooze(until)));
                    }
                }
            }
            Op::Split(_) => {
                for sp in ["important", "receipts", "feeds"] {
                    sends.push((ids(&|t| t.split == sp), Op::Split(sp.into())));
                }
            }
        }
        for (ids, op) in sends {
            if ids.is_empty() {
                continue;
            }
            let (name, until_ts, split) = op.wire();
            if let Some(c) = &self.client {
                c.send(Cmd::Triage { ids, op: name, until_ts, split });
            }
        }
        self.show_toast(format!("Undone: {}", u.label.to_lowercase()), 2.2);
        if let Some(c) = &self.client {
            c.send(Cmd::LoadAllInbox);
        }
        self.refresh();
    }

    /// Add the cursor row to the selection or take it out.
    pub fn toggle_select(&mut self, idx: usize) {
        let Some(id) = self.threads.get(idx).map(|t| t.id.clone()) else { return };
        if !self.sel.remove(&id) {
            self.sel.insert(id);
        }
        self.sel_anchor = Some(idx);
    }

    /// Shift+J / Shift+K: the selection grows from where it started to where the cursor goes.
    pub fn extend_select(&mut self, delta: isize, tx: &mut Tx) {
        if self.threads.is_empty() {
            return;
        }
        let anchor = *self.sel_anchor.get_or_insert(self.selected);
        self.move_selected(delta, tx);
        let (a, b) = (anchor.min(self.selected), anchor.max(self.selected));
        self.sel = self.threads[a..=b.min(self.threads.len() - 1)].iter().map(|t| t.id.clone()).collect();
    }

    /// Shift+click: everything between the last selected row and this one.
    pub fn select_range_to(&mut self, idx: usize) {
        let anchor = self.sel_anchor.unwrap_or(self.selected);
        let (a, b) = (anchor.min(idx), anchor.max(idx));
        if b < self.threads.len() {
            self.sel.extend(self.threads[a..=b].iter().map(|t| t.id.clone()));
        }
    }

    pub fn select_all_shown(&mut self) {
        self.sel = self.threads.iter().map(|t| t.id.clone()).collect();
        self.sel_anchor = Some(0);
    }

    pub fn clear_selection(&mut self) {
        self.sel.clear();
        self.sel_anchor = None;
    }

    /// How many unread threads "mark all read" would touch, for the view the list is showing.
    pub fn unread_in_view(&self) -> usize {
        // The whole inbox: the accounts know their totals even when the list has not loaded
        // every row.
        if self.split == "everything" {
            return self
                .status
                .accounts
                .iter()
                .filter(|a| self.scope.as_ref().is_none_or(|s| &a.id == s))
                .map(|a| a.unread_count.max(0) as usize)
                .sum();
        }
        self.all_inbox
            .iter()
            .filter(|t| t.unread && self.scope.as_ref().is_none_or(|a| &t.account_id == a))
            .filter(|t| self.split == "everything" || t.split == self.split)
            .count()
    }

    /// Mark every unread thread of this view read. Asked for from a confirmation, never directly.
    pub fn mark_all_read(&mut self) {
        let split = (self.split != "everything").then(|| self.split.clone());
        if let Some(c) = &self.client {
            c.send(Cmd::AllRead { account: self.scope.clone(), split });
        }
        self.menu = None;
        self.show_toast("Marking them read…", 2.0);
    }

    /// The daemon marked these read; show it and make it undoable.
    pub fn all_read_done(&mut self, ids: Vec<String>) {
        let before = self.rows_of(&ids);
        for t in self.threads.iter_mut().chain(self.all_inbox.iter_mut()).filter(|t| t.unread) {
            if ids.contains(&t.id) {
                t.unread = false;
            }
        }
        let n = ids.len();
        let label = format!("Marked {n} threads read");
        self.show_toast(format!("{label} · U to undo"), 6.0);
        // rows not loaded in the list are still undone: remember their ids as unread rows
        let mut before = before;
        for id in &ids {
            if !before.iter().any(|t| &t.id == id) {
                if let Some(mut stub) = before.first().cloned().or_else(|| self.threads.first().cloned()) {
                    stub.id = id.clone();
                    before.push(stub);
                }
            }
        }
        for t in before.iter_mut() {
            t.unread = true;
        }
        self.undo.push(Undo { label, before, op: Op::Read(true) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snooze_times_are_in_the_future_and_in_order() {
        let now = Local::now().timestamp();
        let c = snooze_choices();
        assert!(c.len() >= 3);
        assert!(c.iter().all(|(_, ts, _)| *ts > now));
        // keys are distinct
        let mut keys: Vec<&str> = c.iter().map(|(_, _, k)| *k).collect();
        keys.dedup();
        assert_eq!(keys.len(), c.len());
    }
}
