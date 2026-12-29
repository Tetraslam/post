//! Spam and Trash: folders post does not keep in step with, read from the server when you look.
//! Nothing here deletes; the only action is putting a thread back in the inbox.

use crate::api::AppState;
use crate::model::{Provider, RawMessage};
use crate::{auth, sync_gmail, sync_graph};
use anyhow::Result;
use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;

const GMAIL: &str = "https://gmail.googleapis.com/gmail/v1/users/me";
const GRAPH: &str = "https://graph.microsoft.com/v1.0/me";

fn err500(e: impl std::fmt::Display) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

/// The newest threads in an account's Spam or Trash.
async fn fetch(http: &reqwest::Client, provider: Provider, account_id: &str, which: &str) -> Result<Vec<RawMessage>> {
    match provider {
        Provider::Gmail => {
            let label = if which == "spam" { "SPAM" } else { "TRASH" };
            let tok = auth::valid_access_token(http, account_id).await?;
            let list: Value = http
                .get(format!("{GMAIL}/threads?labelIds={label}&maxResults=30&includeSpamTrash=true"))
                .bearer_auth(&tok.access_token)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            // several threads at a time; one after another took minutes
            use futures_util::StreamExt;
            let tids: Vec<String> = list["threads"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default()
                .iter()
                .filter_map(|t| t["id"].as_str().map(String::from))
                .collect();
            // Headers only: the list needs who, what and when. A body is fetched when its
            // thread is opened, like any other message stored without one.
            const HEADERS: &str = "format=metadata&metadataHeaders=From&metadataHeaders=To&metadataHeaders=Cc&metadataHeaders=Subject&metadataHeaders=Date&metadataHeaders=Message-ID&metadataHeaders=In-Reply-To&metadataHeaders=List-Unsubscribe";
            let token = tok.access_token.as_str();
            let batches: Vec<Vec<RawMessage>> = futures_util::stream::iter(tids)
                .map(|tid| async move {
                    let Ok(resp) = http.get(format!("{GMAIL}/threads/{tid}?{HEADERS}")).bearer_auth(token).send().await else {
                        return Vec::new();
                    };
                    let Ok(thr) = resp.json::<Value>().await else { return Vec::new() };
                    thr["messages"]
                        .as_array()
                        .map(Vec::as_slice)
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|m| sync_gmail::parse_gmail_metadata_message(account_id, &tid, m))
                        .collect()
                })
                .buffer_unordered(8)
                .collect()
                .await;
            Ok(batches.into_iter().flatten().collect())
        }
        Provider::M365Graph => {
            let folder = if which == "spam" { "junkemail" } else { "deleteditems" };
            let tok = auth::valid_access_token(http, account_id).await?;
            // Three small pages at once: one page of forty bodies can outlast a slow line.
            let token = tok.access_token.as_str();
            let pages = (0..3).map(|page| async move {
                let url = format!(
                    "{GRAPH}/mailFolders/{folder}/messages?$top=10&$skip={}&$orderby=receivedDateTime desc&$select=id,conversationId,internetMessageId,subject,bodyPreview,body,from,toRecipients,ccRecipients,receivedDateTime,isRead,flag,hasAttachments",
                    page * 10
                );
                let val: Value = http.get(&url).bearer_auth(token).send().await?.error_for_status()?.json().await?;
                anyhow::Ok(val)
            });
            let mut out = Vec::new();
            for (i, page) in futures_util::future::join_all(pages).await.into_iter().enumerate() {
                match page {
                    Ok(val) => out.extend(
                        val["value"]
                            .as_array()
                            .map(Vec::as_slice)
                            .unwrap_or_default()
                            .iter()
                            .filter_map(|m| sync_graph::parse_graph_message(account_id, m, false, false)),
                    ),
                    // without the newest page the list would be wrong; a later page only shortens it
                    Err(e) if i == 0 => return Err(e),
                    Err(_) => {}
                }
            }
            Ok(out)
        }
        Provider::M365Imap => {
            let tag = if which == "spam" { "junk" } else { "del" };
            let ids = crate::sync_imap::newest_folder_ids(http, account_id, tag, 30).await?;
            if ids.is_empty() {
                return Ok(Vec::new());
            }
            crate::sync_imap::hydrate_messages(http, account_id, &ids).await
        }
        Provider::Demo => Ok(Vec::new()),
    }
}

#[derive(Deserialize)]
pub struct WhichQuery {
    /// `spam` or `trash`.
    which: String,
}

/// Read Spam or Trash from every account and file what is there under that folder.
pub async fn refresh(
    State(st): State<Arc<AppState>>,
    Query(q): Query<WhichQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    if !matches!(q.which.as_str(), "spam" | "trash") {
        return Err((StatusCode::BAD_REQUEST, "which must be spam or trash".into()));
    }
    let accounts = st.db.lock().map_err(err500)?.list_accounts().map_err(err500)?;
    let (mut total, mut unread_accounts) = (0usize, Vec::new());
    // every account at once
    let fetches = accounts.iter().map(|a| {
        let (http, which) = (st.http.clone(), q.which.clone());
        async move { tokio::time::timeout(std::time::Duration::from_secs(90), fetch(&http, a.provider, &a.id, &which)).await }
    });
    let results = futures_util::future::join_all(fetches).await;
    for (a, fetched) in accounts.iter().zip(results) {
        let msgs = match fetched {
            Ok(Ok(m)) => m,
            other => {
                if let Ok(Err(e)) = other {
                    tracing::warn!("could not read {} for {}: {e}", q.which, a.email);
                }
                unread_accounts.push(a.label.clone());
                continue;
            }
        };
        let mut db = st.db.lock().map_err(err500)?;
        db.upsert_messages(&a.email, &msgs).map_err(err500)?;
        let threads: std::collections::HashSet<String> = msgs.iter().map(|m| m.thread_id.clone()).collect();
        total += threads.len();
        db.set_folder_threads(&a.id, &a.email, &q.which, &threads).map_err(err500)?;
    }
    Ok(Json(serde_json::json!({ "threads": total, "not_read": unread_accounts })))
}

#[derive(Deserialize)]
pub struct RestoreReq {
    ids: Vec<String>,
}

/// Put threads from Spam or Trash back in the inbox, here and on the server.
pub async fn restore(State(st): State<Arc<AppState>>, Json(req): Json<RestoreReq>) -> Result<Json<Value>, (StatusCode, String)> {
    let by_account = {
        let mut db = st.db.lock().map_err(err500)?;
        db.restore_folder_threads(&req.ids).map_err(err500)?;
        db.threads_by_account(&req.ids).map_err(err500)?
    };
    for (aid, (prov, tids, mids)) in by_account {
        let (http, st2) = (st.http.clone(), st.clone());
        tokio::spawn(async move {
            let res = match prov {
                Provider::Gmail => sync_gmail::batch_modify(&http, &aid, &mids, &["INBOX"], &["SPAM", "TRASH"]).await,
                Provider::M365Graph => sync_graph::move_messages(&http, &aid, &mids, "inbox").await,
                Provider::M365Imap => crate::sync_imap::move_to_inbox(&http, &aid, &mids).await,
                Provider::Demo => Ok(()),
            };
            match res {
                Err(e) => tracing::warn!("restoring to the inbox did not reach the server for {aid}: {e}"),
                // Over IMAP a moved message gets a new number, so the copy read from the folder
                // is dropped and the inbox is read again to bring it back under its new one.
                Ok(()) if prov == Provider::M365Imap => {
                    let acct = st2.db.lock().ok().and_then(|mut db| {
                        // only ever the folder's own copies, never a thread the inbox knows
                        let copies: Vec<String> = tids.iter().filter(|t| t.contains(":junk:") || t.contains(":del:")).cloned().collect();
                        let _ = db.delete_threads(&copies);
                        db.get_account(&aid).ok().flatten()
                    });
                    if let Some(acct) = acct {
                        crate::api::sync_one_account(st2.clone(), acct).await;
                        let _ = st2.events_tx.send("triage".into());
                    }
                }
                Ok(()) => {}
            }
        });
    }
    let _ = st.events_tx.send("triage".into());
    Ok(Json(serde_json::json!({ "ok": true, "count": req.ids.len() })))
}
