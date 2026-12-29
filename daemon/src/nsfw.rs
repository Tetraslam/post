//! Hiding NSFW mail. Off unless `hide_nsfw` is true in prefs.json and the decisions model is
//! set up (see `decider`).
//!
//! Two judgements, both from the same model, and one override:
//! - a thread, from its sender, subject and newest text;
//! - a sender, from its name and its recent subjects. This is the one that matters: an adult
//!   creator's posts mostly read innocently ("new set :D") while the pictures do not, so once a
//!   sender is known every thread from them is hidden, and so is a platform's mail that names
//!   them in its subject;
//! - what you say about a sender (`manual`) beats both, either way.
//!
//! A sender is its name and its site, not its address: "Ada", "Ada (via Patreon)" and the three
//! addresses a platform sends her posts from are one sender.
//!
//! Words are not enough for a creator whose posts read "new set :D", so a sender the words
//! leave in doubt gets its pictures looked at: the two largest in its newest message go to the
//! same model. Only those senders, because fetching a picture tells its host the mail was
//! opened, exactly as showing a message "as sent" does.
//!
//! Tested on 500 threads and 370 senders from the owner's mail (2026-12-06): nothing chosen at
//! random scored 0.3 or more on either question. What it misses is a creator whose words give
//! nothing away; that is what the override is for.

use crate::api::AppState;
use crate::model::ThreadSummary;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A thread at or above this is hidden.
pub const THREAD_AT: f64 = 0.5;
/// A thread this sure also marks its sender.
pub const THREAD_MARKS_SENDER_AT: f64 = 0.9;
/// A sender at or above this is hidden. Higher than a thread's bar because it hides everything
/// they ever sent: on the first full run, the senders between 0.5 and 0.6 were mostly wrong
/// (a person sharing a document, a concert promoter), and those above mostly right.
pub const SENDER_AT: f64 = 0.6;

/// A sender scoring at least this on words, but under the bar, has its pictures looked at.
pub const LOOK_FROM: f64 = 0.05;
/// Pictures this sure mark the sender.
pub const PICTURES_MARK_SENDER_AT: f64 = 0.75;

pub fn enabled() -> bool {
    let on = std::fs::read_to_string(crate::auth::config_dir().join("prefs.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("hide_nsfw")?.as_bool())
        .unwrap_or(false);
    on && crate::decider::is_on()
}

/// Who a sender is, whatever address or suffix their mail arrives with.
pub fn sender_key(name: &str, email: &str) -> String {
    let mut n = name.trim().to_lowercase();
    // "Ada (via Patreon)" is Ada
    if let Some(i) = n.find(" (via ") {
        n.truncate(i);
    }
    let n = n.trim_matches(|c: char| !c.is_alphanumeric()).to_string();
    let domain = email.rsplit('@').next().unwrap_or("").to_ascii_lowercase();
    let labels: Vec<&str> = domain.split('.').collect();
    let site = if labels.len() >= 2 { labels[labels.len() - 2..].join(".") } else { domain.clone() };
    format!("{n}|{site}")
}

/// What is hidden, read once per list.
#[derive(Default)]
pub struct Index {
    pub threads: HashSet<String>,
    pub senders: HashSet<String>,
    /// Senders you said are fine: nothing of theirs is hidden.
    pub never: HashSet<String>,
    /// Names of hidden senders, lowercase, long enough to look for in a subject.
    pub names: Vec<String>,
}

impl Index {
    pub fn hides(&self, t: &ThreadSummary) -> bool {
        let key = sender_key(&t.sender_name, &t.sender_email);
        if self.never.contains(&key) {
            return false;
        }
        if self.senders.contains(&key) || self.threads.contains(&t.id) {
            return true;
        }
        // "Patreon: Ada just shared 4 new images"
        let subject = t.subject.to_lowercase();
        self.names.iter().any(|n| subject.contains(n.as_str()))
    }

    pub fn mark(&self, list: &mut [ThreadSummary]) {
        for t in list {
            t.nsfw = self.hides(t);
        }
    }
}

fn thread_question() -> Value {
    json!({"nsfw": {
        "type": "noul",
        "instructions": "Is this email not safe for work: would its sender, subject or text be embarrassing if seen on a screen shared with colleagues because it is sexual or adult?",
        "criteria": {
            "true": "Sexual or erotic content or art, nudity, adult creators or adult platforms (including account, login, billing or security notices from them), pornography, fetish or kink, escort, sugar-dating or hookup sites, sex toys, or an 18+ marking.",
            "false": "Everything else, including ordinary dating and matchmaking apps and their notices, personal mail between people, health and sexual-health information, swimwear or fashion retail, violence in games or news, profanity, jokes and innuendo in marketing, and mail that merely mentions age limits."
        }
    }})
}

fn sender_question() -> Value {
    json!({"nsfw_sender": {
        "type": "noul",
        "instructions": "Judging by this sender's name and recent emails, is this an adult or NSFW sender whose mail should be hidden on a screen shared with colleagues?",
        "criteria": {
            "true": "An adult content creator or artist (erotic or lewd art, doujinshi, lingerie or nude cosplay, 18+ posts), an adult platform, pornography, fetish or kink, an escort, sugar-dating or hookup site, or a sex shop. The emails may read innocently while the pictures they announce are not.",
            "false": "Any other sender: individual people, companies, schools, newsletters (health and wellness ones included), ordinary dating and matchmaking apps, all-ages artists and creators, and platforms that host many kinds of creators writing on their own behalf (receipts, log-in notices, promotions)."
        }
    }})
}

/// A thread waiting for its judgement.
pub struct PendingThread {
    pub thread_id: String,
    pub msg_id: String,
    pub sender_name: String,
    pub sender_email: String,
    pub subject: String,
    pub body: String,
}

/// A sender waiting for theirs.
pub struct PendingSender {
    pub key: String,
    pub name: String,
    pub email: String,
    /// Newest first: subject and the start of the text.
    pub recent: Vec<(String, String)>,
}

/// A sender whose pictures are to be looked at.
pub struct LookAt {
    pub key: String,
    pub name: String,
    pub email: String,
    /// Their newest thread, fetched in full if none of their mail has its HTML yet.
    pub thread_id: String,
    pub subject: String,
    pub html: Option<String>,
}

fn picture_question() -> Value {
    json!({"nsfw": {
        "type": "noul",
        "instructions": "Is this email not safe for work: would it be embarrassing if seen on a screen shared with colleagues because its pictures or text are sexual or adult?",
        "criteria": {
            "true": "Nudity or partial nudity, sexual or erotic art or photos, lingerie or fetish shots, pornography, or an adult platform.",
            "false": "Everything else, including fully clothed people, all-ages art and game art, swimwear in ordinary retail, logos, screenshots, products and scenery."
        }
    }})
}

/// Addresses of the pictures in a message that could be its content: not ones the HTML itself
/// sizes as icons or tracking dots.
pub fn picture_urls(html: &str) -> Vec<String> {
    let doc = scraper::Html::parse_document(html);
    let Ok(sel) = scraper::Selector::parse("img") else { return Vec::new() };
    let mut out: Vec<String> = Vec::new();
    for img in doc.select(&sel) {
        let el = img.value();
        let small = |a: &str| el.attr(a).and_then(|v| v.trim_end_matches("px").parse::<u32>().ok()).is_some_and(|n| n < 120);
        let Some(src) = el.attr("src") else { continue };
        if !src.starts_with("https://") || small("width") || small("height") || out.iter().any(|u| u == src) {
            continue;
        }
        out.push(src.to_string());
    }
    out
}

/// A fetched picture made small enough to send: None for anything that is not a real picture
/// (an icon, a spacer, something that does not decode).
pub fn shrink(bytes: &[u8]) -> Option<Vec<u8>> {
    let img = image::load_from_memory(bytes).ok()?;
    if img.width() < 200 || img.height() < 200 {
        return None;
    }
    let img = if img.width() > 768 || img.height() > 768 { img.resize(768, 768, image::imageops::FilterType::Triangle) } else { img };
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img.to_rgb8()).write_to(&mut out, image::ImageFormat::Jpeg).ok()?;
    Some(out.into_inner())
}

/// Look at one sender's pictures. `None` when there was nothing to look at or the model did
/// not answer; the sender is asked about again next time.
async fn look(st: &Arc<AppState>, l: &LookAt) -> Option<f64> {
    use base64::Engine;
    let (subject, html) = match &l.html {
        Some(h) => (l.subject.clone(), h.clone()),
        None => {
            // none of their mail has its body yet: fetch their newest thread, as opening it would
            let _ = crate::api::get_thread(State(Arc::clone(st)), axum::extract::Path(l.thread_id.clone())).await;
            match st.db.lock().ok()?.nsfw_newest_html(&l.name, &l.email).ok()? {
                Some(found) => found,
                // nothing of theirs has pictures: that is an answer, and not one to ask for again
                None => return Some(0.0),
            }
        }
    };
    let mut parts = vec![json!(format!("From: {}\nSubject: {}", l.name, subject))];
    for url in picture_urls(&html).into_iter().take(8) {
        // Asked for the way a mail program showing the message would: image hosts refuse a
        // request that does not say what is asking.
        let fetched = st
            .http
            .get(&url)
            .header(reqwest::header::USER_AGENT, "Mozilla/5.0 (X11; Linux x86_64) post-mail")
            .timeout(std::time::Duration::from_secs(8))
            .send()
            .await;
        let Ok(resp) = fetched else { continue };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(bytes) = resp.bytes().await else { continue };
        if bytes.len() > 12 * 1024 * 1024 {
            continue;
        }
        // decoding and resizing a large picture takes long enough to hold up everything else
        // the daemon is answering, so it happens off the request threads
        let jpeg = tokio::task::spawn_blocking(move || shrink(&bytes)).await.ok().flatten();
        if let Some(jpeg) = jpeg {
            let b64 = base64::engine::general_purpose::STANDARD.encode(jpeg);
            parts.push(json!({"type": "image_url", "image_url": {"url": format!("data:image/jpeg;base64,{b64}")}}));
            if parts.len() == 3 {
                break;
            }
        }
    }
    tracing::debug!("nsfw: {} has {} picture addresses, {} usable", l.key, picture_urls(&html).len(), parts.len() - 1);
    if parts.len() == 1 {
        // no pictures worth the name: that is an answer too, and not one to ask for again
        return Some(0.0);
    }
    let n = parts.len() - 1;
    tracing::debug!("nsfw: looking at {n} pictures from {}", l.key);
    match crate::decider::decide(&st.http, picture_question(), Value::Array(parts)).await {
        Ok(v) => v["answers"]["nsfw"]["noul"].as_f64(),
        Err(e) => {
            tracing::warn!("nsfw: the model would not look at {n} pictures: {e}");
            None
        }
    }
}

static RUNNING: AtomicBool = AtomicBool::new(false);

/// Judge what has not been judged: senders first (few, and each decides many threads), then
/// threads, newest first. One run at a time; anything that fails is asked again next time.
pub async fn score_pending(st: Arc<AppState>) {
    if !enabled() || RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    use futures_util::StreamExt;
    let (mut senders_done, mut threads_done) = (0usize, 0usize);
    let mut asked_senders: HashSet<String> = HashSet::new();
    loop {
        let batch: Vec<PendingSender> = st
            .db
            .lock()
            .ok()
            .and_then(|db| db.nsfw_pending_senders(400).ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|p| asked_senders.insert(p.key.clone()))
            .collect();
        if batch.is_empty() {
            break;
        }
        let before = senders_done;
        let http = st.http.clone();
        let mut answers = futures_util::stream::iter(batch)
            .map(|p| {
                let http = http.clone();
                async move {
                    let state = json!({
                        "sender": format!("{} <{}>", p.name, p.email),
                        "recent_emails": p.recent.iter().map(|(s, b)| json!({"subject": s, "preview": b})).collect::<Vec<_>>(),
                    });
                    let res = crate::decider::decide(&http, sender_question(), state).await;
                    (p, res)
                }
            })
            .buffer_unordered(8);
        while let Some((p, res)) = answers.next().await {
            if let Some(score) = res.ok().and_then(|v| v["answers"]["nsfw_sender"]["noul"].as_f64()) {
                if let Ok(db) = st.db.lock() {
                    if db.nsfw_save_sender(&p.key, &p.name, score).is_ok() {
                        senders_done += 1;
                    }
                }
            }
        }
        if senders_done == before {
            break;
        }
    }
    // Nothing is asked about twice in one run, whatever the queue says: a thread that will not
    // stay judged must not become a loop of paid questions.
    let mut asked: HashSet<String> = HashSet::new();
    loop {
        let batch: Vec<PendingThread> = st
            .db
            .lock()
            .ok()
            .and_then(|db| db.nsfw_pending_threads(400).ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|p| asked.insert(p.thread_id.clone()))
            .collect();
        if batch.is_empty() {
            break;
        }
        let before = threads_done;
        let http = st.http.clone();
        let mut answers = futures_util::stream::iter(batch)
            .map(|p| {
                let http = http.clone();
                async move {
                    let state = json!({
                        "from": format!("{} <{}>", p.sender_name, p.sender_email),
                        "subject": p.subject,
                        "body": p.body.chars().take(1500).collect::<String>(),
                    });
                    let res = crate::decider::decide(&http, thread_question(), state).await;
                    (p, res)
                }
            })
            .buffer_unordered(8);
        while let Some((p, res)) = answers.next().await {
            if let Some(score) = res.ok().and_then(|v| v["answers"]["nsfw"]["noul"].as_f64()) {
                if let Ok(db) = st.db.lock() {
                    if db.nsfw_save_thread(&p.thread_id, &p.msg_id, score).is_ok() {
                        threads_done += 1;
                    }
                    if score >= THREAD_MARKS_SENDER_AT {
                        let _ = db.nsfw_raise_sender(&sender_key(&p.sender_name, &p.sender_email), &p.sender_name, score);
                    }
                }
            }
        }
        if threads_done == before {
            break;
        }
        // let the lists catch up as a long first run goes
        let _ = st.events_tx.send("triage".into());
    }
    // last, the pictures of senders the words left in doubt
    let mut looked = 0usize;
    let doubt = st.db.lock().ok().and_then(|db| db.nsfw_senders_to_look_at(400).ok()).unwrap_or_default();
    {
        let st2 = &st;
        let mut answers = futures_util::stream::iter(doubt)
            .map(|l| async move {
                let p = look(st2, &l).await;
                (l, p)
            })
            // two at a time: this is background work and must not be felt in the app
            .buffer_unordered(2);
        while let Some((l, p)) = answers.next().await {
            if let Some(p) = p {
                if let Ok(db) = st.db.lock() {
                    if db.nsfw_save_look(&l.key, p).is_ok() {
                        looked += 1;
                    }
                }
            }
        }
    }
    if looked > 0 {
        tracing::info!("nsfw: looked at the pictures of {looked} senders");
        let _ = st.events_tx.send("triage".into());
    }
    RUNNING.store(false, Ordering::SeqCst);
    if senders_done + threads_done > 0 {
        tracing::info!("nsfw: judged {senders_done} senders and {threads_done} threads");
        let _ = st.events_tx.send("triage".into());
    }
}

#[derive(Deserialize)]
pub struct SenderReq {
    thread_id: String,
    /// `true` always hide this sender, `false` never, absent to go back to the model's view.
    nsfw: Option<bool>,
}

/// Say what a thread's sender is.
pub async fn set_sender(State(st): State<Arc<AppState>>, Json(req): Json<SenderReq>) -> Result<Json<Value>, (StatusCode, String)> {
    let err = |e: anyhow::Error| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    let db = st.db.lock().map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let Some(detail) = db.get_thread(&req.thread_id).map_err(err)? else {
        return Err((StatusCode::NOT_FOUND, "no such thread".into()));
    };
    let (name, email) = (detail.summary.sender_name, detail.summary.sender_email);
    db.nsfw_set_manual(&sender_key(&name, &email), &name, req.nsfw).map_err(err)?;
    let _ = st.events_tx.send("triage".into());
    Ok(Json(json!({ "ok": true, "sender": name })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(id: &str, name: &str, email: &str, subject: &str) -> ThreadSummary {
        ThreadSummary {
            id: id.into(),
            account_id: "a".into(),
            account_label: "A".into(),
            account_email: "me@example.org".into(),
            subject: subject.into(),
            sender_name: name.into(),
            sender_email: email.into(),
            snippet: String::new(),
            last_ts: 0,
            unread: false,
            starred: false,
            archived: false,
            snoozed_until: None,
            split: "feeds".into(),
            message_count: 1,
            has_attachments: false,
            has_html_plate: false,
            nsfw: false,
        }
    }

    #[test]
    fn content_pictures_are_picked_and_dots_and_icons_are_not() {
        let html = r#"<img src="https://example.org/post.jpg"><img src="https://example.org/dot.gif" width="1" height="1">
            <img src="https://example.org/avatar.png" width="75"><img src="http://example.org/plain.jpg"><img src="https://example.org/post.jpg">
            <img src="https://example.org/wide.jpg" width="600">"#;
        assert_eq!(picture_urls(html), ["https://example.org/post.jpg", "https://example.org/wide.jpg"]);
        // a 1x1 dot is not a picture; a real one comes back as a JPEG no larger than 768 a side
        let mut dot = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(1, 1).write_to(&mut dot, image::ImageFormat::Png).unwrap();
        assert!(shrink(dot.get_ref()).is_none());
        let mut big = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(1600, 900).write_to(&mut big, image::ImageFormat::Png).unwrap();
        let small = image::load_from_memory(&shrink(big.get_ref()).unwrap()).unwrap();
        assert_eq!((small.width(), small.height()), (768, 432));
    }

    #[test]
    fn one_sender_under_every_address_and_suffix() {
        let k = sender_key("Ada", "ada@creator.example.org");
        assert_eq!(k, "ada|example.org");
        assert_eq!(sender_key("Ada (via Example)", "bingo@info.example.org"), k);
        assert_eq!(sender_key("♥ Ada ♥", "no-reply@example.org"), k);
        assert_ne!(sender_key("Grace", "ada@creator.example.org"), k);
    }

    #[test]
    fn a_known_sender_hides_their_threads_and_mail_that_names_them() {
        let mut ix = Index::default();
        ix.senders.insert(sender_key("Ada Lovelace", "ada@creator.example.org"));
        ix.names.push("ada lovelace".into());
        ix.threads.insert("t9".into());
        assert!(ix.hides(&thread("t1", "Ada Lovelace (via Example)", "x@info.example.org", "new set")));
        assert!(ix.hides(&thread("t2", "Example", "no-reply@example.org", "Ada Lovelace just shared 4 images")));
        assert!(ix.hides(&thread("t9", "Somebody", "s@example.net", "hello")));
        assert!(!ix.hides(&thread("t3", "Grace", "grace@example.org", "lunch")));
        // what you say wins
        ix.never.insert(sender_key("Somebody", "s@example.net"));
        assert!(!ix.hides(&thread("t9", "Somebody", "s@example.net", "hello")));
    }
}
