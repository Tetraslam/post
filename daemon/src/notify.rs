//! Which new mail is worth interrupting for, and saying so on the desktop.
//!
//! Most mail is not. Measured over two weeks of this mailbox, about 67 messages arrive a day and
//! about two of them are from someone you have written to. So the default speaks up for exactly
//! that: a person you have written to before, a reply in a thread you took part in, and sign-in
//! codes (which are only useful in the next minute). Lists, receipts, and strangers stay quiet.

use crate::db::MailDb;
use crate::model::RawMessage;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Off,
    /// People you have written to, and replies in threads you took part in.
    People,
    /// Also anyone who writes to you by name and is not a list or a robot.
    Direct,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NotifyPrefs {
    pub level: Level,
    /// Sign-in and verification codes, whoever sends them.
    pub codes: bool,
    /// Accounts that never notify.
    pub accounts_off: Vec<String>,
}

impl Default for NotifyPrefs {
    fn default() -> Self {
        Self { level: Level::People, codes: true, accounts_off: Vec::new() }
    }
}

/// The app keeps its preferences in one file; the `notify` part of it is ours.
pub fn load_prefs() -> NotifyPrefs {
    let path = crate::auth::config_dir().join("prefs.json");
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| serde_json::from_value(v.get("notify")?.clone()).ok())
        .unwrap_or_default()
}

/// Why a message is worth a notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    Code(String),
    WrittenTo,
    YourThread,
    Direct,
}

/// A sender that is a program, not a person.
fn robot(from: &str, list_unsubscribe: bool) -> bool {
    let local = from.split('@').next().unwrap_or("");
    list_unsubscribe
        || [
            "noreply", "no-reply", "no_reply", "donotreply", "do-not-reply", "notifications", "notification", "mailer",
            "news", "newsletter", "info", "hello", "team", "support", "billing", "receipts", "orders", "marketing",
            "updates", "alerts", "security", "account", "accounts", "bounce", "postmaster",
        ]
        .iter()
        .any(|p| local == *p || local.starts_with(&format!("{p}-")) || local.starts_with(&format!("{p}+")))
}

/// The facts about one message the decision rests on. Gathered from the database once.
pub struct Facts {
    /// You have sent mail to this address before.
    pub written_to: bool,
    /// The thread holds a message of yours.
    pub your_thread: bool,
    /// Your address is on the To line.
    pub to_you: bool,
    pub code: Option<String>,
    pub split: String,
}

/// The decision, kept free of the database so it can be tested and reused for the preview.
pub fn decide(prefs: &NotifyPrefs, account_id: &str, from: &str, list_unsubscribe: bool, f: &Facts) -> Option<Why> {
    if prefs.accounts_off.iter().any(|a| a == account_id) {
        return None;
    }
    if prefs.codes {
        if let Some(c) = &f.code {
            return Some(Why::Code(c.clone()));
        }
    }
    if prefs.level == Level::Off {
        return None;
    }
    let robot = robot(from, list_unsubscribe);
    if f.written_to && !robot {
        return Some(Why::WrittenTo);
    }
    if f.your_thread && !robot {
        return Some(Why::YourThread);
    }
    if prefs.level == Level::Direct && f.to_you && !robot && f.split == "important" {
        return Some(Why::Direct);
    }
    None
}

/// Decide for a message that has just arrived.
pub fn decide_new(db: &MailDb, prefs: &NotifyPrefs, account_email: &str, m: &RawMessage) -> Option<Why> {
    let now = chrono::Utc::now().timestamp();
    // only mail that is new now: unread, in the inbox, not yours, and not an old message turning up late
    if m.is_sent || !m.is_unread || !m.in_inbox || m.ts < now - 20 * 60 {
        return None;
    }
    let from = m.from_email.to_ascii_lowercase();
    let me = account_email.to_ascii_lowercase();
    if from == me || db.is_own_address(&from).unwrap_or(false) || db.is_muted_sender(&from).unwrap_or(false) {
        return None;
    }
    let facts = Facts {
        written_to: db.has_written_to(&from).unwrap_or(false),
        your_thread: db.thread_has_sent(&m.thread_id).unwrap_or(false),
        to_you: m.to_addrs.iter().any(|a| a.to_ascii_lowercase().contains(&me)),
        code: crate::otp::extract_otp_code(&m.subject, &m.body_text).map(|(c, _, _)| c),
        split: db.thread_split(&m.thread_id).unwrap_or_default(),
    };
    decide(prefs, &m.account_id, &from, m.list_unsubscribe, &facts)
}

/// Whether post's own window is the one in front. New mail is already on screen there, so the
/// desktop stays quiet. Asked of Hyprland; anywhere else the answer is no and notifications show.
pub fn app_in_front() -> bool {
    let Ok(out) = std::process::Command::new("hyprctl").args(["activewindow", "-j"]).output() else { return false };
    // The window carries no class, so it is known by the program that owns it.
    serde_json::from_slice::<serde_json::Value>(&out.stdout)
        .ok()
        .and_then(|w| w["pid"].as_i64())
        .and_then(|pid| std::fs::read_to_string(format!("/proc/{pid}/comm")).ok())
        .is_some_and(|comm| comm.trim() == "post")
}

/// Put a notification on the desktop. Pressing it asks the app (if it is running) to open the
/// thread. Runs on its own thread because waiting for the press blocks.
pub fn show(events: tokio::sync::broadcast::Sender<String>, thread_id: String, title: String, body: String) {
    std::thread::spawn(move || {
        let out = std::process::Command::new("notify-send")
            .args(["--app-name=post", "--icon=mail-unread", "--category=email.arrived", "--expire-time=12000"])
            .args(["--action=default=Open", "--wait"])
            .arg(&title)
            .arg(&body)
            .output();
        if let Ok(o) = out {
            if String::from_utf8_lossy(&o.stdout).trim() == "default" {
                let _ = events.send(format!("open:{thread_id}"));
            }
        }
    });
}

/// A message did not leave. Stays on screen until dismissed.
pub fn send_failed(subject: &str, why: &str) {
    let why: String = why.chars().take(220).collect();
    let _ = std::process::Command::new("notify-send")
        .args(["--app-name=post", "--icon=dialog-error", "--urgency=critical"])
        .arg(format!("Not sent: {subject}"))
        .arg(why)
        .spawn();
}

/// Title and body for a notification.
pub fn wording(m: &RawMessage, why: &Why, account_label: &str) -> (String, String) {
    let who = if m.from_name.trim().is_empty() { m.from_email.clone() } else { m.from_name.clone() };
    match why {
        Why::Code(code) => (format!("{code}  ·  code from {who}"), format!("{} · {account_label}", m.subject)),
        _ => {
            let first: String = m.snippet.chars().take(140).collect();
            (who, format!("{}\n{first}", m.subject))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(written_to: bool, your_thread: bool, to_you: bool, code: Option<&str>) -> Facts {
        Facts { written_to, your_thread, to_you, code: code.map(String::from), split: "important".into() }
    }

    #[test]
    fn the_default_speaks_for_people_you_know_and_for_codes_only() {
        let p = NotifyPrefs::default();
        assert_eq!(decide(&p, "a", "ada@example.org", false, &facts(true, false, true, None)), Some(Why::WrittenTo));
        assert_eq!(decide(&p, "a", "grace@example.org", false, &facts(false, true, false, None)), Some(Why::YourThread));
        // a stranger writing to you directly is quiet by default
        assert_eq!(decide(&p, "a", "sales@example.org", false, &facts(false, false, true, None)), None);
        // a company you once wrote to, now sending its newsletter, is quiet
        assert_eq!(decide(&p, "a", "ada@example.org", true, &facts(true, false, true, None)), None);
        assert_eq!(decide(&p, "a", "noreply@example.org", false, &facts(true, true, true, None)), None);
        // a code always gets through
        assert_eq!(
            decide(&p, "a", "noreply@example.org", true, &facts(false, false, true, Some("123456"))),
            Some(Why::Code("123456".into()))
        );
    }

    #[test]
    fn levels_and_switches() {
        let direct = NotifyPrefs { level: Level::Direct, ..Default::default() };
        assert_eq!(decide(&direct, "a", "stranger@example.org", false, &facts(false, false, true, None)), Some(Why::Direct));
        let off = NotifyPrefs { level: Level::Off, codes: false, ..Default::default() };
        assert_eq!(decide(&off, "a", "ada@example.org", false, &facts(true, true, true, Some("1234"))), None);
        let muted = NotifyPrefs { accounts_off: vec!["a".into()], ..Default::default() };
        assert_eq!(decide(&muted, "a", "ada@example.org", false, &facts(true, false, true, None)), None);
        assert!(decide(&muted, "b", "ada@example.org", false, &facts(true, false, true, None)).is_some());
    }
}
