//! One door for everything done to threads: read, archive, snooze, star, move between tabs. One
//! thread or eight thousand, the change is made here first and then told to each account's server
//! in the background, a batch at a time.

use crate::api::AppState;
use crate::model::Provider;
use crate::{sync_gmail, sync_graph, sync_imap};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Read,
    Unread,
    Archive,
    Unarchive,
    Snooze,
    Unsnooze,
    Star,
    Unstar,
    /// Move to another tab of the inbox and keep it there.
    Split,
}

#[derive(Deserialize)]
pub struct TriageReq {
    pub ids: Vec<String>,
    pub op: Op,
    #[serde(default)]
    pub until_ts: Option<i64>,
    #[serde(default)]
    pub split: Option<String>,
}

#[derive(Serialize)]
pub struct TriageDone {
    pub ok: bool,
    pub count: usize,
}

fn err500(e: impl std::fmt::Display) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

pub async fn triage(
    State(st): State<Arc<AppState>>,
    Json(req): Json<TriageReq>,
) -> Result<Json<TriageDone>, (StatusCode, String)> {
    if req.op == Op::Split && !matches!(req.split.as_deref(), Some("important" | "receipts" | "feeds")) {
        return Err((StatusCode::BAD_REQUEST, "split must be important, receipts or feeds".into()));
    }
    let count = req.ids.len();
    let by_account = {
        let db = st.db.lock().map_err(err500)?;
        db.triage_local(&req.ids, req.op, req.until_ts, req.split.as_deref()).map_err(err500)?;
        db.threads_by_account(&req.ids).map_err(err500)?
    };
    push_remote(&st, by_account, req.op);
    let _ = st.events_tx.send("triage".into());
    Ok(Json(TriageDone { ok: true, count }))
}

#[derive(Deserialize)]
pub struct AllReadReq {
    /// One account, or every account when absent.
    #[serde(default)]
    pub account: Option<String>,
    /// One tab of the inbox, or all of it when absent.
    #[serde(default)]
    pub split: Option<String>,
}

#[derive(Serialize)]
pub struct AllReadDone {
    /// The threads that were unread, so the change can be undone.
    pub ids: Vec<String>,
}

/// Mark every unread thread in the inbox (or one account's, or one tab's) as read.
pub async fn all_read(
    State(st): State<Arc<AppState>>,
    Json(req): Json<AllReadReq>,
) -> Result<Json<AllReadDone>, (StatusCode, String)> {
    let (ids, by_account) = {
        let db = st.db.lock().map_err(err500)?;
        let ids = db.unread_inbox_thread_ids(req.account.as_deref(), req.split.as_deref()).map_err(err500)?;
        db.triage_local(&ids, Op::Read, None, None).map_err(err500)?;
        let by = db.threads_by_account(&ids).map_err(err500)?;
        (ids, by)
    };
    push_remote(&st, by_account, Op::Read);
    let _ = st.events_tx.send("triage".into());
    Ok(Json(AllReadDone { ids }))
}

/// Per account: its provider, the thread ids, and the message ids in them.
pub type ByAccount = HashMap<String, (Provider, Vec<String>, Vec<String>)>;

/// Tell each account's server. Snoozing and tabs are this app's own ideas and stay local.
fn push_remote(st: &Arc<AppState>, by_account: ByAccount, op: Op) {
    if matches!(op, Op::Snooze | Op::Unsnooze | Op::Split) {
        return;
    }
    for (aid, (prov, _tids, mids)) in by_account {
        let http = st.http.clone();
        tokio::spawn(async move {
            let res = match prov {
                Provider::Gmail => {
                    let (add, remove): (&[&str], &[&str]) = match op {
                        Op::Read => (&[], &["UNREAD"]),
                        Op::Unread => (&["UNREAD"], &[]),
                        Op::Archive => (&[], &["INBOX"]),
                        Op::Unarchive => (&["INBOX"], &[]),
                        Op::Star => (&["STARRED"], &[]),
                        Op::Unstar => (&[], &["STARRED"]),
                        _ => (&[], &[]),
                    };
                    sync_gmail::batch_modify(&http, &aid, &mids, add, remove).await
                }
                Provider::M365Graph => match op {
                    Op::Read => sync_graph::mark_messages_read(&http, &aid, &mids, true).await,
                    Op::Unread => sync_graph::mark_messages_read(&http, &aid, &mids, false).await,
                    Op::Archive => sync_graph::archive_messages(&http, &aid, &mids).await,
                    Op::Star => sync_graph::flag_messages(&http, &aid, &mids, true).await,
                    Op::Unstar => sync_graph::flag_messages(&http, &aid, &mids, false).await,
                    _ => Ok(()),
                },
                Provider::M365Imap => match op {
                    Op::Read => sync_imap::mark_uids_seen(&http, &aid, &mids, true).await,
                    Op::Unread => sync_imap::mark_uids_seen(&http, &aid, &mids, false).await,
                    Op::Archive => sync_imap::archive_uids(&http, &aid, &mids).await,
                    _ => Ok(()),
                },
                Provider::Demo => Ok(()),
            };
            if let Err(e) = res {
                tracing::warn!("triage {op:?} did not reach the server for {aid}: {e}");
            }
        });
    }
}
