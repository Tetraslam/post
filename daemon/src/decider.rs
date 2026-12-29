//! "Needs you": a hosted decisions model reads the newest message of each inbox thread and says
//! how likely you are to answer it, and whether a person, a pitch or a machine wrote it.
//!
//! The model only scores. Nothing here archives, deletes, moves or sends, and a thread it has
//! not scored (or could not) is simply absent from the view. Measured on 1,000 of the owner's
//! messages (2026-12-05): it found 89% of the mail he answered, against 73% for the rule
//! "written to them before, or your thread".
//!
//! Off unless `~/.config/post/decider.json` holds a key: `{"key": "sk-or-…"}`. Optional there:
//! `"model"`, and `"enabled": false` to switch it off without removing the key.

use crate::api::AppState;
use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const ENDPOINT: &str = "https://openrouter.ai/api/alpha/decisions";
const DEFAULT_MODEL: &str = "~perplexity/pplx-decider-flash-latest";
/// At or above this a thread is shown under "Needs you". Chosen from the trial: of mail scored
/// 0.5 to 0.7 he answered about half, below 0.3 under a tenth.
pub const CUTOFF: f64 = 0.5;
/// Only mail this recent is read; older unread mail is a separate job.
const WINDOW_DAYS: i64 = 45;
const BODY_CHARS: usize = 2500;

#[derive(Deserialize)]
struct Config {
    key: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default = "yes")]
    enabled: bool,
}

fn yes() -> bool {
    true
}

fn load_config() -> Option<Config> {
    let raw = std::fs::read_to_string(crate::auth::config_dir().join("decider.json")).ok()?;
    serde_json::from_str::<Config>(&raw).ok().filter(|c| c.enabled && !c.key.trim().is_empty())
}

pub fn is_on() -> bool {
    load_config().is_some()
}

/// A message waiting to be scored, with what the model is told about it.
pub struct Pending {
    pub msg_id: String,
    pub from: String,
    pub subject: String,
    pub addressed: &'static str,
    pub others: usize,
    pub body: String,
    pub written_before: bool,
    pub in_thread: bool,
    pub unsubscribe: bool,
}

pub struct Score {
    pub needs_reply: f64,
    pub kind: String,
}

/// The same two questions the trial asked, word for word: its numbers only hold for these.
fn questions() -> Value {
    json!({
        "needs_reply": {
            "type": "noul",
            "instructions": "Will the recipient personally write a reply to this email?",
            "criteria": {
                "true": "A person is asking the recipient something, waiting on them, or continuing a conversation the recipient is part of.",
                "false": "Automated mail, a newsletter, a receipt, a notification, a cold pitch, or a message that needs no answer."
            }
        },
        "kind": {
            "type": "choice",
            "instructions": "What kind of sender is this?",
            "criteria": {
                "person": "A real person writing to the recipient individually.",
                "pitch": "A stranger selling, recruiting or asking for something, in a message that could have gone to many people.",
                "automated": "A system: a receipt, a notification, a calendar message or a newsletter."
            }
        }
    })
}

fn state_of(p: &Pending) -> Value {
    json!({
        "from": p.from,
        "subject": p.subject,
        "recipient_is": p.addressed,
        "other_recipients": p.others,
        "body": p.body.chars().take(BODY_CHARS).collect::<String>(),
        "recipient_has_written_to_this_sender_before": p.written_before,
        "recipient_already_wrote_in_this_thread": p.in_thread,
        "has_unsubscribe_header": p.unsubscribe,
    })
}

/// A second look, only at mail from someone you have never written to that the first look
/// says you would answer. You do answer strangers: of the cold mail in the trial that offered
/// you something (a job, an investor, a collaboration) you replied to most. What you never
/// answered was a stranger selling to you, so that alone is what this removes: both answers
/// must agree, and on the trial that dropped 8 of 114 such messages and none you had answered.
///
/// The same look catches a message to many people written in one person's voice (a creator's
/// post, a changelog, a programme announcement): 11 more of the 114, again none answered.
/// With both, mail from strangers went from 54% answered to 65% without losing an answer.
fn sales_questions() -> Value {
    json!({
        "expected": {
            "type": "choice",
            "instructions": "Why is this sender writing to the recipient?",
            "criteria": {
                "recipient_started_it": "The recipient applied, signed up, booked, bought, asked, or was introduced, and this message follows from that.",
                "shared_context": "They belong to the same school, company, team, event, class or community and this is about that.",
                "sender_wants_something": "The sender initiated contact to sell, recruit, fund, lend, buy, or get the recipient's time or help.",
                "broadcast": "A message to many people at once: an announcement, newsletter or notification."
            }
        },
        "cold": {
            "type": "noul",
            "instructions": "Is this unsolicited outreach from a stranger who wants something from the recipient?",
            "criteria": {
                "true": "The sender has no existing relationship with the recipient and is selling a product or service, offering a loan or funding, recruiting, asking to buy something, asking for a call or meeting to pitch, or requesting a favour. It may be written personally and use the recipient's name.",
                "false": "The sender is answering something the recipient started (an application, a booking, a request, a purchase, an introduction made by someone the recipient knows), is a colleague, classmate, teacher, friend or organiser of something the recipient takes part in, or is otherwise expected."
            }
        },
        "selling": {
            "type": "noul",
            "instructions": "Is the sender trying to get the recipient to buy or sign up for something?",
            "criteria": {
                "true": "The sender is a vendor or salesperson offering the recipient a product, a paid service, a loan or line of credit, lead generation, marketing, development or staffing services, a domain or listing for sale, or a sales call about any of these.",
                "false": "Anything else: the sender offers the recipient a job, an internship, an investment, a grant, a collaboration or an introduction; asks about the recipient's own work; or writes about something they share (a school, a team, an event, an application, a booking)."
            }
        }
    })
}

const COLD_AT: f64 = 0.9;
const SELLING_AT: f64 = 0.5;

const BROADCAST_AT: f64 = 0.6;
/// Someone you have written to can also send a newsletter (an accelerator, a club). The bar is
/// higher for them: in the trial nothing they sent cleared it, answered or not, so this rests
/// on the live inbox, where it caught exactly that.
const BROADCAST_KNOWN_AT: f64 = 0.85;

/// What the second look makes of mail outside your own threads: `sales` (strangers only),
/// `broadcast`, or nothing to say.
fn second_look(v: &Value, stranger: bool) -> Option<&'static str> {
    let a = &v["answers"];
    if stranger && a["cold"]["noul"].as_f64()? >= COLD_AT && a["selling"]["noul"].as_f64()? >= SELLING_AT {
        return Some("sales");
    }
    if a["expected"]["choice"].as_str() == Some("broadcast")
        && a["expected"]["probabilities"]["broadcast"].as_f64()? >= if stranger { BROADCAST_AT } else { BROADCAST_KNOWN_AT }
    {
        return Some("broadcast");
    }
    None
}

fn read_answer(v: &Value) -> Option<Score> {
    let a = &v["answers"];
    Some(Score { needs_reply: a["needs_reply"]["noul"].as_f64()?, kind: a["kind"]["choice"].as_str()?.to_string() })
}

/// The most questions put to the model in one day, whatever asks them. A full first run over a
/// large mailbox is about 25,000; ordinary days are a few hundred. Past this the daemon stops
/// asking until tomorrow, so a bug that asks in a loop costs cents, not whatever it can spend.
const DAILY_QUESTIONS: u32 = 40_000;

static SPENT: std::sync::Mutex<(i64, u32)> = std::sync::Mutex::new((0, 0));

/// Count one request against today's allowance. An error once it is used up.
fn allow(now: i64) -> Result<()> {
    let day = now.div_euclid(86_400);
    let mut spent = SPENT.lock().map_err(|_| anyhow::anyhow!("allowance lock"))?;
    if spent.0 != day {
        *spent = (day, 0);
    }
    if spent.1 >= DAILY_QUESTIONS {
        if spent.1 == DAILY_QUESTIONS {
            tracing::warn!("the decisions model has been asked {DAILY_QUESTIONS} things today; not asking again until tomorrow");
            spent.1 += 1;
        }
        anyhow::bail!("today's allowance of questions is used up");
    }
    spent.1 += 1;
    Ok(())
}

async fn ask(http: &reqwest::Client, cfg: &Config, p: &Pending) -> Result<Score> {
    allow(chrono::Utc::now().timestamp())?;
    let body = json!({
        "model": cfg.model.as_deref().unwrap_or(DEFAULT_MODEL),
        "questions": questions(),
        "state": state_of(p),
    });
    let v: Value = http
        .post(ENDPOINT)
        .bearer_auth(cfg.key.trim())
        .timeout(std::time::Duration::from_secs(20))
        .json(&body)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut score = read_answer(&v).context("the decisions model answered in a shape this does not read")?;
    if score.needs_reply >= CUTOFF && !p.in_thread {
        // If the second look fails the thread stays in the view: missing a real person is worse
        // than showing a pitch.
        let body = json!({
            "model": cfg.model.as_deref().unwrap_or(DEFAULT_MODEL),
            "questions": sales_questions(),
            "state": {
                "from": p.from,
                "subject": p.subject,
                "recipient_is": if p.addressed == "in To" { "in To" } else { "in Cc or a list" },
                "other_recipients": p.others,
                "body": p.body.chars().take(BODY_CHARS).collect::<String>(),
                "recipient_has_written_to_this_sender_before": false,
                "recipient_already_wrote_in_this_thread": false,
            },
        });
        allow(chrono::Utc::now().timestamp())?;
        let second = http.post(ENDPOINT).bearer_auth(cfg.key.trim()).timeout(std::time::Duration::from_secs(20)).json(&body).send().await;
        if let Ok(resp) = second {
            if let Ok(v) = resp.json::<Value>().await {
                if let Some(kind) = second_look(&v, !p.written_before) {
                    score.kind = kind.into();
                }
            }
        }
    }
    Ok(score)
}

/// Ask the decisions model anything: typed questions about a state. For the other things that
/// lean on it (see `nsfw`).
pub async fn decide(http: &reqwest::Client, questions: Value, state: Value) -> Result<Value> {
    let cfg = load_config().context("the decisions model is not set up")?;
    allow(chrono::Utc::now().timestamp())?;
    let body = json!({ "model": cfg.model.as_deref().unwrap_or(DEFAULT_MODEL), "questions": questions, "state": state });
    Ok(http
        .post(ENDPOINT)
        .bearer_auth(cfg.key.trim())
        .timeout(std::time::Duration::from_secs(20))
        .json(&body)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

static RUNNING: AtomicBool = AtomicBool::new(false);

/// Score what is waiting. Called after each sync; one pass at a time, and a failure leaves the
/// message unscored for the next pass. Returns how many were scored.
pub async fn score_pending(st: Arc<AppState>) -> usize {
    let Some(cfg) = load_config() else { return 0 };
    if RUNNING.swap(true, Ordering::SeqCst) {
        return 0;
    }
    let since = chrono::Utc::now().timestamp() - WINDOW_DAYS * 86_400;
    let model = cfg.model.clone().unwrap_or_else(|| DEFAULT_MODEL.to_string());
    let cfg = Arc::new(cfg);
    let (mut done, mut failed) = (0usize, 0usize);
    // a few hundred at a time until nothing is waiting; a pass that fails throughout stops
    for _ in 0..20 {
        let pending = st.db.lock().ok().and_then(|db| db.decider_pending(since, 300).ok()).unwrap_or_default();
        if pending.is_empty() {
            break;
        }
        let before = done;
        {
            use futures_util::StreamExt;
            let http = st.http.clone();
            let mut answers = futures_util::stream::iter(pending)
                .map(|p| {
                    let (http, cfg) = (http.clone(), Arc::clone(&cfg));
                    async move {
                        let res = ask(&http, &cfg, &p).await;
                        (p, res)
                    }
                })
                .buffer_unordered(8);
            while let Some((p, res)) = answers.next().await {
                match res {
                    Ok(s) => {
                        if let Ok(db) = st.db.lock() {
                            if db.save_score(&p.msg_id, s.needs_reply, &s.kind, &model).is_ok() {
                                done += 1;
                            }
                        }
                    }
                    Err(e) => {
                        failed += 1;
                        if failed == 1 {
                            tracing::warn!("needs-you scoring failed (will try again next sync): {e}");
                        }
                    }
                }
            }
        }
        // a dead key or a missing model fails every time: stop asking until the next sync
        if done == before {
            break;
        }
    }
    RUNNING.store(false, Ordering::SeqCst);
    if done > 0 {
        tracing::info!("needs you: scored {done} messages ({failed} failed)");
        let _ = st.events_tx.send("triage".into());
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_is_read_from_the_shape_the_service_returns() {
        let v = json!({"answers": {"needs_reply": {"type": "noul", "noul": 0.97}, "kind": {"type": "choice", "choice": "person", "probabilities": {"person": 0.98}}}});
        let s = read_answer(&v).unwrap();
        assert!((s.needs_reply - 0.97).abs() < 1e-9);
        assert_eq!(s.kind, "person");
        assert!(read_answer(&json!({"error": {"message": "no"}})).is_none());
    }

    #[test]
    fn the_second_look_only_removes_sales_and_broadcasts() {
        let v = |c: f64, s: f64, why: &str, p: f64| json!({"answers": {"cold": {"noul": c}, "selling": {"noul": s}, "expected": {"choice": why, "probabilities": {"broadcast": p}}}});
        assert_eq!(second_look(&v(0.97, 0.93, "sender_wants_something", 0.0), true), Some("sales"));
        // someone you write to is never "sales", however it reads
        assert_eq!(second_look(&v(0.97, 0.93, "sender_wants_something", 0.0), false), None);
        // a recruiter or an investor: cold, but not selling
        assert_eq!(second_look(&v(0.99, 0.05, "sender_wants_something", 0.0), true), None);
        // a vendor you went to: selling, but you started it
        assert_eq!(second_look(&v(0.24, 0.71, "recipient_started_it", 0.1), true), None);
        // a creator's post to everyone
        assert_eq!(second_look(&v(0.3, 0.2, "broadcast", 0.7), true), Some("broadcast"));
        assert_eq!(second_look(&v(0.3, 0.2, "broadcast", 0.45), true), None);
        // from someone you know it has to be unmistakable
        assert_eq!(second_look(&v(0.3, 0.2, "broadcast", 0.7), false), None);
        assert_eq!(second_look(&v(0.3, 0.2, "broadcast", 0.92), false), Some("broadcast"));
        assert_eq!(second_look(&json!({}), true), None);
    }

    #[test]
    fn a_day_has_an_allowance_and_tomorrow_a_new_one() {
        let day = 20_000i64 * 86_400;
        *SPENT.lock().unwrap() = (20_000, DAILY_QUESTIONS - 1);
        assert!(allow(day + 5).is_ok());
        assert!(allow(day + 6).is_err());
        assert!(allow(day + 7).is_err());
        assert!(allow(day + 86_400).is_ok(), "a new day starts again");
        *SPENT.lock().unwrap() = (0, 0);
    }

    #[test]
    fn a_long_body_is_cut_and_the_facts_go_along() {
        let p = Pending {
            msg_id: "m".into(),
            from: "Ada <ada@example.org>".into(),
            subject: "lunch".into(),
            addressed: "in To",
            others: 0,
            body: "x".repeat(9000),
            written_before: true,
            in_thread: false,
            unsubscribe: false,
        };
        let s = state_of(&p);
        assert_eq!(s["body"].as_str().unwrap().len(), BODY_CHARS);
        assert_eq!(s["recipient_has_written_to_this_sender_before"], true);
    }
}
