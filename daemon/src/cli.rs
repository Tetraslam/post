//! `postd query` and `postd show`: read the local mail store from a terminal or a script.
//!
//! Both read only what is already on disk. Nothing is fetched, nothing is marked read, and no
//! mail server is contacted, so they are safe to run while `postd serve` is up and safe to hand
//! to an agent. `--json` prints the same shapes the HTTP API returns.

use crate::db::MailDb;
use crate::model::{Account, MessageView, ThreadDetail, ThreadSummary};
use anyhow::{bail, Result};
use chrono::{Local, TimeZone};
use serde::Serialize;

/// The places a thread can be listed from, as the app names them.
pub const MAILBOXES: &[&str] = &[
    "inbox", "needs", "waiting", "snoozed", "starred", "sent", "done", "all", "spam", "trash",
];

#[derive(Serialize)]
struct QueryRow<'a> {
    #[serde(flatten)]
    thread: &'a ThreadSummary,
    /// `last_ts` as a local RFC 3339 time, so a reader need not convert it.
    last_at: String,
}

pub struct QueryArgs<'a> {
    pub query: Option<&'a str>,
    pub mailbox: &'a str,
    pub account: Option<&'a str>,
    pub split: Option<&'a str>,
    pub limit: i64,
    pub json: bool,
}

/// List threads. With words, searches all mail (same operators as `/` in the app); without,
/// lists one mailbox.
pub fn query(db: &MailDb, args: &QueryArgs) -> Result<String> {
    if !MAILBOXES.contains(&args.mailbox) {
        bail!(
            "unknown mailbox `{}`; use one of: {}",
            args.mailbox,
            MAILBOXES.join(", ")
        );
    }
    let account_id = match args.account {
        Some(a) => Some(resolve_account(&db.list_accounts()?, a)?),
        None => None,
    };
    let query = args.query.map(str::trim).filter(|q| !q.is_empty());
    let mut threads = db.list_threads(
        account_id.as_deref(),
        args.mailbox,
        args.split,
        query,
        args.limit,
    )?;
    // Hidden mail stays hidden here too.
    threads.retain(|t| !t.nsfw);

    if args.json {
        let rows: Vec<QueryRow> = threads
            .iter()
            .map(|t| QueryRow {
                thread: t,
                last_at: local_time(t.last_ts).to_rfc3339(),
            })
            .collect();
        return Ok(serde_json::to_string_pretty(&rows)? + "\n");
    }
    Ok(threads_table(&threads))
}

/// Print one thread, oldest message first.
pub fn show(db: &MailDb, thread_id: &str, json: bool, quoted: bool) -> Result<String> {
    let Some(detail) = db.get_thread(thread_id)? else {
        bail!("no thread `{thread_id}` in the local store (ids come from `postd query`)");
    };
    if detail.summary.nsfw {
        bail!("thread `{thread_id}` is hidden as NSFW; show hidden mail in post to read it");
    }
    if json {
        return Ok(serde_json::to_string_pretty(&detail)? + "\n");
    }
    Ok(thread_text(&detail, quoted))
}

/// An account named by its id, its address, or its label, ignoring case.
fn resolve_account(accounts: &[Account], name: &str) -> Result<String> {
    let want = name.trim();
    let hit = accounts.iter().find(|a| {
        a.id.eq_ignore_ascii_case(want)
            || a.email.eq_ignore_ascii_case(want)
            || a.label.eq_ignore_ascii_case(want)
    });
    match hit {
        Some(a) => Ok(a.id.clone()),
        None if accounts.is_empty() => bail!("no accounts in the local store"),
        None => bail!(
            "no account `{want}`; known: {}",
            accounts
                .iter()
                .map(|a| format!("{} ({})", a.label, a.email))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn local_time(ts: i64) -> chrono::DateTime<Local> {
    Local
        .timestamp_opt(ts, 0)
        .single()
        .unwrap_or_else(Local::now)
}

fn threads_table(threads: &[ThreadSummary]) -> String {
    if threads.is_empty() {
        return String::new();
    }
    let id_w = threads
        .iter()
        .map(|t| t.id.chars().count())
        .max()
        .unwrap_or(0);
    let acct_w = threads
        .iter()
        .map(|t| t.account_label.chars().count())
        .max()
        .unwrap_or(0)
        .min(14);
    let mut out = String::new();
    for t in threads {
        let flags = format!(
            "{}{}{}",
            if t.unread { 'u' } else { '.' },
            if t.starred { '*' } else { '.' },
            if t.has_attachments { '@' } else { '.' },
        );
        let sender = if t.sender_name.trim().is_empty() {
            &t.sender_email
        } else {
            &t.sender_name
        };
        let count = if t.message_count > 1 {
            format!("  [{}]", t.message_count)
        } else {
            String::new()
        };
        out.push_str(&format!(
            "{:<id_w$}  {}  {:<acct_w$}  {}  {:<22}  {}{}\n",
            t.id,
            local_time(t.last_ts).format("%Y-%m-%d %H:%M"),
            clip(&t.account_label, acct_w),
            flags,
            clip(sender, 22),
            one_line(&t.subject),
            count,
        ));
    }
    out
}

fn thread_text(d: &ThreadDetail, quoted: bool) -> String {
    let s = &d.summary;
    let n = d.messages.len();
    let place = if s.archived {
        "done"
    } else if s.snoozed_until.is_some() {
        "snoozed"
    } else {
        "inbox"
    };
    let mut out = format!(
        "{}\n{} <{}> · {} message{} · {} · {}\n",
        one_line(&s.subject),
        s.account_label,
        s.account_email,
        n,
        if n == 1 { "" } else { "s" },
        place,
        s.split,
    );
    if !d.participants.is_empty() {
        let people: Vec<String> = d
            .participants
            .iter()
            .map(|p| person(&p.name, &p.email))
            .collect();
        out.push_str(&format!("people: {}\n", people.join(", ")));
    }
    for (i, m) in d.messages.iter().enumerate() {
        out.push('\n');
        out.push_str(&message_text(m, i + 1, n, quoted));
    }
    out
}

fn message_text(m: &MessageView, i: usize, n: usize, quoted: bool) -> String {
    let mut out = format!(
        "--- {i}/{n} · {} · {}{}\n",
        person(&m.from_name, &m.from_email),
        local_time(m.ts).format("%Y-%m-%d %H:%M"),
        if m.is_unread { " · unread" } else { "" },
    );
    if !m.to_addrs.is_empty() {
        out.push_str(&format!("to: {}\n", m.to_addrs.join(", ")));
    }
    if !m.cc_addrs.is_empty() {
        out.push_str(&format!("cc: {}\n", m.cc_addrs.join(", ")));
    }
    if let Some(ev) = &m.calendar_event {
        out.push_str(&format!("event: {} · {}\n", ev.summary, ev.time_range));
    }
    if let Some(code) = &m.otp_code {
        out.push_str(&format!("code: {code}\n"));
    }
    for a in &m.attachments {
        out.push_str(&format!(
            "attached: {} ({}, {})\n",
            a.filename,
            a.mime_type,
            size(a.size_bytes)
        ));
    }
    out.push('\n');
    let body = m.clean_body.trim_end();
    if body.is_empty() {
        out.push_str(
            "(no text stored for this message yet; open the thread in post to download it)\n",
        );
    } else {
        out.push_str(body);
        out.push('\n');
    }
    // The body shows a link's words; list where each one goes.
    let mut seen = Vec::new();
    for l in &m.links {
        if seen.contains(&&l.url) {
            continue;
        }
        seen.push(&l.url);
        let label = m
            .clean_body
            .get(l.start..l.end)
            .map(one_line)
            .unwrap_or_default();
        if label.is_empty() || label == l.url {
            out.push_str(&format!("  -> {}\n", l.url));
        } else {
            out.push_str(&format!("  -> {}: {}\n", label, l.url));
        }
    }
    if let Some(q) = m.quoted_text.as_deref().filter(|q| !q.trim().is_empty()) {
        if quoted {
            out.push('\n');
            for line in q.trim_end().lines() {
                out.push_str("> ");
                out.push_str(line);
                out.push('\n');
            }
        } else {
            out.push_str(&format!(
                "({} quoted lines; --quoted shows them)\n",
                m.quoted_lines.max(1)
            ));
        }
    }
    out
}

fn person(name: &str, email: &str) -> String {
    match (name.trim(), email.trim()) {
        ("", e) => e.to_string(),
        (n, "") => n.to_string(),
        (n, e) if n.eq_ignore_ascii_case(e) => e.to_string(),
        (n, e) => format!("{n} <{e}>"),
    }
}

fn size(bytes: i64) -> String {
    match bytes {
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b if b >= 1 << 10 => format!("{} KB", b >> 10),
        b => format!("{b} B"),
    }
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip(s: &str, width: usize) -> String {
    let s = one_line(s);
    if s.chars().count() <= width {
        return s;
    }
    let mut cut: String = s.chars().take(width.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    fn demo() -> MailDb {
        let mut db = MailDb::open_memory().unwrap();
        db.seed_demo().unwrap();
        db
    }

    fn args(query: Option<&str>) -> QueryArgs<'_> {
        QueryArgs {
            query,
            mailbox: "inbox",
            account: None,
            split: None,
            limit: 50,
            json: false,
        }
    }

    #[test]
    fn query_lists_the_inbox_one_thread_per_line() {
        let db = demo();
        let out = query(&db, &args(None)).unwrap();
        let inbox = db.list_threads(None, "inbox", None, None, 50).unwrap();
        assert_eq!(out.lines().count(), inbox.len());
        assert!(out.lines().next().unwrap().starts_with(&inbox[0].id));
    }

    #[test]
    fn query_searches_with_operators_and_scopes_by_label_or_address() {
        let db = demo();
        let out = query(&db, &args(Some("rollout"))).unwrap();
        assert_eq!(out.lines().count(), 1);

        let mut a = args(None);
        a.account = Some("work");
        let by_label = query(&db, &a).unwrap();
        a.account = Some("MAYA@HARBORWORKS.IO");
        assert_eq!(by_label, query(&db, &a).unwrap());
        assert!(!by_label.is_empty());

        a.account = Some("nobody");
        let err = query(&db, &a).unwrap_err().to_string();
        assert!(err.contains("Work (maya@harborworks.io)"), "{err}");

        let unread = query(&db, &args(Some("is:unread"))).unwrap();
        assert!(unread.lines().all(|l| l.contains(" u")), "{unread}");
    }

    #[test]
    fn query_json_round_trips_the_api_shape() {
        let db = demo();
        let mut a = args(Some("rollout"));
        a.json = true;
        let v: serde_json::Value = serde_json::from_str(&query(&db, &a).unwrap()).unwrap();
        let rows = v.as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["account_id"], "maya@harborworks.io");
        assert!(rows[0]["id"].is_string() && rows[0]["subject"].is_string());
        assert!(chrono::DateTime::parse_from_rfc3339(rows[0]["last_at"].as_str().unwrap()).is_ok());
    }

    #[test]
    fn query_rejects_an_unknown_mailbox() {
        let db = demo();
        let mut a = args(None);
        a.mailbox = "later";
        assert!(query(&db, &a).unwrap_err().to_string().contains("needs"));
    }

    #[test]
    fn show_prints_every_message_and_reads_nothing() {
        let db = demo();
        let before = db.get_thread("demo-t-trail").unwrap().unwrap();
        let out = show(&db, "demo-t-trail", false, false).unwrap();
        assert_eq!(out.matches("\n--- ").count(), 3, "{out}");
        assert!(out.contains("--- 3/3"));
        assert!(out.contains("unread"));
        let after = db.get_thread("demo-t-trail").unwrap().unwrap();
        assert_eq!(before.summary.unread, after.summary.unread);

        let json: ThreadDetail =
            serde_json::from_str(&show(&db, "demo-t-trail", true, false).unwrap()).unwrap();
        assert_eq!(json.messages.len(), 3);

        assert!(show(&db, "no-such-thread", false, false).is_err());
    }

    #[test]
    fn clip_and_size_read_plainly() {
        assert_eq!(clip("Ada  Lovelace", 20), "Ada Lovelace");
        assert_eq!(
            clip("Augusta Ada King, Countess of Lovelace", 10),
            "Augusta A…"
        );
        assert_eq!(size(512), "512 B");
        assert_eq!(size(4096), "4 KB");
        assert_eq!(size(3 << 20), "3.0 MB");
    }
}
