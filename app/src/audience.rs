//! Who a message went to, how that differs from the message before it, and who a reply would
//! go to. One place works these out so the reader, the reply bar and the reply itself agree.

use crate::client::{MessageView, ThreadDetail};
use crate::recipients::Recipient;
use crate::thread_cards::short_name;
use std::collections::HashMap;

/// One person on a message, named the way the thread reader names people.
#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    pub label: String,
    pub email: String,
    pub is_me: bool,
}

/// The address lines of one message and what changed since the message before it.
#[derive(Clone, Debug, Default)]
pub struct Audience {
    pub to: Vec<Person>,
    pub cc: Vec<Person>,
    /// On this message but not on the previous one. Never the sender, never you.
    pub added: Vec<Person>,
    /// On the previous message (as sender or recipient) but not on this one. Never you.
    pub dropped: Vec<Person>,
}

/// Names for every address in a thread, taken from wherever the thread spells one out.
pub struct People {
    names: HashMap<String, String>,
    me: Vec<String>,
    /// Short labels that more than one address in the thread would get.
    shared: Vec<String>,
}

impl People {
    pub fn of(td: &ThreadDetail) -> Self {
        let mut names: HashMap<String, String> = HashMap::new();
        let mut me = vec![td.summary.account_email.trim().to_ascii_lowercase()];
        // A sender's own From name is the best one; a name someone else typed comes second.
        for m in &td.messages {
            let email = m.from_email.trim().to_ascii_lowercase();
            if m.is_from_me && !email.is_empty() && !me.contains(&email) {
                me.push(email.clone());
            }
            let r = Recipient::new(m.from_name.clone(), email);
            if !r.name.is_empty() && !r.email.is_empty() {
                names.entry(r.email).or_insert(r.name);
            }
        }
        for m in &td.messages {
            for raw in m.to_addrs.iter().chain(m.cc_addrs.iter()) {
                if let Some(r) = Recipient::parse(raw) {
                    if !r.name.is_empty() {
                        names.entry(r.email).or_insert(r.name);
                    }
                }
            }
        }
        me.retain(|e| !e.is_empty());
        let mut people = People { names, me, shared: Vec::new() };
        let mut emails: Vec<String> = Vec::new();
        for m in &td.messages {
            for e in everyone(m) {
                if !emails.contains(&e) {
                    emails.push(e);
                }
            }
        }
        let labels: Vec<String> = emails.iter().map(|e| people.person(e).label).collect();
        for (i, l) in labels.iter().enumerate() {
            if labels[..i].contains(l) && !people.shared.contains(l) {
                people.shared.push(l.clone());
            }
        }
        people
    }

    pub fn is_me(&self, email: &str) -> bool {
        self.me.iter().any(|m| m.eq_ignore_ascii_case(email.trim()))
    }

    pub fn person(&self, email: &str) -> Person {
        let email = email.trim().to_ascii_lowercase();
        let is_me = self.is_me(&email);
        let name = self.names.get(&email).cloned().unwrap_or_else(|| email.clone());
        let mut label = short_name(&name, is_me);
        // Two people with one name: the address is the only thing that tells them apart.
        if !is_me && self.shared.contains(&label) {
            label = email.clone();
        }
        Person { label, email, is_me }
    }

    /// The same address as something a reply can be sent to, with its best name.
    pub fn recipient(&self, email: &str) -> Recipient {
        let email = email.trim().to_ascii_lowercase();
        Recipient::new(self.names.get(&email).cloned().unwrap_or_default(), email)
    }

    fn line(&self, raws: &[String], skip: &mut Vec<String>) -> Vec<Person> {
        let mut out = Vec::new();
        for raw in raws {
            let Some(r) = Recipient::parse(raw) else { continue };
            if r.email.is_empty() || skip.contains(&r.email) {
                continue;
            }
            skip.push(r.email.clone());
            out.push(self.person(&r.email));
        }
        out
    }
}

/// Everyone on a message: the sender first, then To, then Cc. Lowercased, no repeats.
fn everyone(m: &MessageView) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let from = m.from_email.trim().to_ascii_lowercase();
    if !from.is_empty() {
        out.push(from);
    }
    for raw in m.to_addrs.iter().chain(m.cc_addrs.iter()) {
        if let Some(r) = Recipient::parse(raw) {
            if !r.email.is_empty() && !out.contains(&r.email) {
                out.push(r.email);
            }
        }
    }
    out
}

/// One line of the thread's list of people.
pub struct RosterLine {
    pub person: Person,
    /// How many messages they wrote.
    pub wrote: usize,
    /// The last message they were on, as sender or recipient.
    pub last_on: usize,
}

/// Everyone on the thread: you first, then in order of first appearance.
pub fn roster(td: &ThreadDetail) -> Vec<RosterLine> {
    let people = People::of(td);
    let mut out: Vec<RosterLine> = Vec::new();
    for (i, m) in td.messages.iter().enumerate() {
        let from = m.from_email.trim().to_ascii_lowercase();
        for e in everyone(m) {
            let pos = match out.iter().position(|l| l.person.email == e) {
                Some(p) => p,
                None => {
                    out.push(RosterLine { person: people.person(&e), wrote: 0, last_on: i });
                    out.len() - 1
                }
            };
            out[pos].last_on = i;
            if e == from {
                out[pos].wrote += 1;
            }
        }
    }
    out.sort_by_key(|l| !l.person.is_me);
    out
}

/// The address lines of every message in the thread, in order.
pub fn audiences(td: &ThreadDetail) -> Vec<Audience> {
    let people = People::of(td);
    let mut out = Vec::with_capacity(td.messages.len());
    let mut prev: Option<Vec<String>> = None;
    for m in &td.messages {
        let mut seen = Vec::new();
        let to = people.line(&m.to_addrs, &mut seen);
        let cc = people.line(&m.cc_addrs, &mut seen);
        let now = everyone(m);
        let from = m.from_email.trim().to_ascii_lowercase();
        let (mut added, mut dropped) = (Vec::new(), Vec::new());
        if let Some(prev) = &prev {
            for e in &now {
                if !prev.contains(e) && *e != from && !people.is_me(e) {
                    added.push(people.person(e));
                }
            }
            for e in prev {
                if !now.contains(e) && !people.is_me(e) {
                    dropped.push(people.person(e));
                }
            }
        }
        prev = Some(now);
        out.push(Audience { to, cc, added, dropped });
    }
    out
}

/// The reply bar's two lines: who R writes to, and who A copies as well.
pub fn reply_people(td: &ThreadDetail, idx: usize) -> (Vec<Person>, Vec<Person>) {
    let people = People::of(td);
    let (to, cc) = reply_targets(td, idx, true);
    let named = |l: Vec<Recipient>| l.iter().map(|r| people.person(&r.email)).collect();
    (named(to), named(cc))
}

/// Who a reply to message `idx` goes to: `(to, cc)`. Plain reply answers that message's sender
/// (or, when the message is yours, the people you wrote to). Reply all keeps that To and copies
/// everyone else who was on it. You are never on your own reply.
pub fn reply_targets(td: &ThreadDetail, idx: usize, all: bool) -> (Vec<Recipient>, Vec<Recipient>) {
    let Some(last) = td.messages.get(idx).or(td.messages.last()) else { return (Vec::new(), Vec::new()) };
    let people = People::of(td);
    let from = last.from_email.trim().to_ascii_lowercase();
    let mut to: Vec<Recipient> = Vec::new();
    let push = |list: &mut Vec<Recipient>, email: &str| {
        if !email.is_empty() && !list.iter().any(|r| r.email == email) {
            list.push(people.recipient(email));
        }
    };
    if !last.is_from_me && !people.is_me(&from) {
        push(&mut to, &from);
    } else {
        for raw in &last.to_addrs {
            if let Some(r) = Recipient::parse(raw) {
                if !people.is_me(&r.email) {
                    push(&mut to, &r.email);
                }
            }
        }
        // A note to yourself: the reply goes to you too.
        if to.is_empty() {
            push(&mut to, &from);
        }
    }
    let mut cc: Vec<Recipient> = Vec::new();
    if all {
        for raw in last.to_addrs.iter().chain(last.cc_addrs.iter()) {
            if let Some(r) = Recipient::parse(raw) {
                if !people.is_me(&r.email) && !to.iter().any(|t| t.email == r.email) {
                    push(&mut cc, &r.email);
                }
            }
        }
    }
    (to, cc)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "you@example.org";

    fn msg(from: &str, to: &[&str], cc: &[&str]) -> serde_json::Value {
        let r = Recipient::parse(from).unwrap();
        serde_json::json!({
            "id": format!("m-{from}-{}", to.len() + cc.len()), "thread_id": "t", "account_id": "a",
            "rfc_message_id": "<x@example.org>", "from_name": r.name, "from_email": r.email,
            "to_addrs": to, "cc_addrs": cc, "subject": "s", "ts": 0, "is_unread": false,
            "is_from_me": r.email == ME, "clean_body": "", "first_sentence": "",
            "quoted_snippet": null, "has_html": false, "is_html_plate": false, "attachments": [],
        })
    }

    fn thread(messages: Vec<serde_json::Value>) -> ThreadDetail {
        serde_json::from_value(serde_json::json!({
            "summary": {
                "id": "t", "account_id": "a", "account_label": "Personal", "account_email": ME,
                "subject": "s", "sender_name": "", "sender_email": "", "snippet": "", "last_ts": 0,
                "unread": false, "starred": false, "archived": false, "snoozed_until": null,
                "split": "important", "message_count": messages.len(), "has_attachments": false,
                "has_html_plate": false,
            },
            "messages": messages, "participants": [], "first_unread_idx": null,
        }))
        .unwrap()
    }

    fn labels(p: &[Person]) -> Vec<&str> {
        p.iter().map(|p| p.label.as_str()).collect()
    }

    fn emails(r: &[Recipient]) -> Vec<&str> {
        r.iter().map(|r| r.email.as_str()).collect()
    }

    /// The shape of the thread this was built for: an office, three housemates, and one reply
    /// from the office that went to you alone.
    fn swap() -> ThreadDetail {
        thread(vec![
            msg(ME, &["office@example.org"], &["ada@example.org", "grace@example.org", "nathan@example.org"]),
            msg("Leasing Office <office@example.org>", &["You <you@example.org>"], &["ada@example.org", "grace@example.org", "nathan@example.org"]),
            msg("Grace Hopper <grace@example.org>", &["Leasing Office <office@example.org>"], &["you@example.org", "ada@example.org", "nathan@example.org"]),
            msg("Leasing Office <office@example.org>", &["Grace Hopper <grace@example.org>", "ada@example.org"], &["you@example.org", "nathan@example.org"]),
            msg("Leasing Office <office@example.org>", &["you@example.org"], &[]),
            msg("Nathan Shaw <nathan@example.org>", &["Ada <ada@example.org>"], &["office@example.org", "grace@example.org", "YOU@example.org"]),
            msg(ME, &["Nathan Shaw <nathan@example.org>"], &["Ada <ada@example.org>", "office@example.org", "grace@example.org"]),
        ])
    }

    #[test]
    fn names_come_from_anywhere_in_the_thread() {
        let a = audiences(&swap());
        // Message 1 only has bare addresses; the names turn up later in the thread.
        assert_eq!(labels(&a[0].to), ["Leasing Office"]);
        assert_eq!(labels(&a[0].cc), ["Ada", "Grace Hopper", "Nathan Shaw"]);
        assert_eq!(labels(&a[1].to), ["You"]);
        assert!(a[1].to[0].is_me);
    }

    #[test]
    fn moving_between_to_and_cc_is_not_a_change() {
        let a = audiences(&swap());
        for i in 0..4 {
            assert!(a[i].added.is_empty() && a[i].dropped.is_empty(), "message {i}");
        }
    }

    #[test]
    fn drops_and_returns_are_marked() {
        let a = audiences(&swap());
        assert_eq!(labels(&a[4].dropped), ["Grace Hopper", "Ada", "Nathan Shaw"]);
        assert!(a[4].added.is_empty());
        // Nathan writes next: he is the sender, so only the other two count as back.
        assert_eq!(labels(&a[5].added), ["Ada", "Grace Hopper"]);
        assert!(a[5].dropped.is_empty());
        assert!(a[6].added.is_empty() && a[6].dropped.is_empty());
    }

    #[test]
    fn reply_to_your_own_last_message_goes_where_it_went() {
        let td = swap();
        let (to, cc) = reply_targets(&td, td.messages.len() - 1, false);
        assert_eq!(emails(&to), ["nathan@example.org"]);
        assert!(cc.is_empty());
        let (to, cc) = reply_targets(&td, td.messages.len() - 1, true);
        assert_eq!(emails(&to), ["nathan@example.org"]);
        assert_eq!(emails(&cc), ["ada@example.org", "office@example.org", "grace@example.org"]);
        assert_eq!(cc[0].name, "Ada");
    }

    #[test]
    fn reply_to_someone_else_answers_the_sender() {
        let mut td = swap();
        td.messages.truncate(4);
        let (to, cc) = reply_targets(&td, td.messages.len() - 1, true);
        assert_eq!(emails(&to), ["office@example.org"]);
        assert_eq!(emails(&cc), ["grace@example.org", "ada@example.org", "nathan@example.org"]);
        assert_eq!(emails(&reply_targets(&td, td.messages.len() - 1, false).1), [] as [&str; 0]);
    }

    #[test]
    fn a_note_to_yourself_replies_to_you() {
        let td = thread(vec![msg(ME, &[ME], &[])]);
        assert_eq!(emails(&reply_targets(&td, td.messages.len() - 1, false).0), [ME]);
    }
}

#[cfg(test)]
mod target_tests {
    use super::*;

    #[test]
    fn answering_an_earlier_message_uses_its_people() {
        let td: ThreadDetail = serde_json::from_value(serde_json::json!({
            "summary": {
                "id": "t", "account_id": "a", "account_label": "P", "account_email": "you@example.org",
                "subject": "s", "sender_name": "", "sender_email": "", "snippet": "", "last_ts": 0,
                "unread": false, "starred": false, "archived": false, "snoozed_until": null,
                "split": "important", "message_count": 2, "has_attachments": false, "has_html_plate": false,
            },
            "messages": [
                {"id": "1", "thread_id": "t", "account_id": "a", "rfc_message_id": "<1@example.org>",
                 "from_name": "Ada", "from_email": "ada@example.org", "to_addrs": ["you@example.org"],
                 "cc_addrs": ["grace@example.org"], "subject": "s", "ts": 0, "is_unread": false,
                 "is_from_me": false, "clean_body": "", "first_sentence": "", "quoted_snippet": null,
                 "has_html": false, "is_html_plate": false, "attachments": []},
                {"id": "2", "thread_id": "t", "account_id": "a", "rfc_message_id": "<2@example.org>",
                 "from_name": "Nathan", "from_email": "nathan@example.org", "to_addrs": ["you@example.org"],
                 "cc_addrs": [], "subject": "s", "ts": 0, "is_unread": false,
                 "is_from_me": false, "clean_body": "", "first_sentence": "", "quoted_snippet": null,
                 "has_html": false, "is_html_plate": false, "attachments": []},
            ],
            "participants": [], "first_unread_idx": null,
        }))
        .unwrap();
        let (to, cc) = reply_targets(&td, 0, true);
        assert_eq!(to[0].email, "ada@example.org");
        assert_eq!(cc[0].email, "grace@example.org");
        let (to, cc) = reply_targets(&td, 1, true);
        assert_eq!(to[0].email, "nathan@example.org");
        assert!(cc.is_empty());
    }
}
