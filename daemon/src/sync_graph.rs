use crate::auth;
use crate::model::{AttachmentMeta, RawMessage, SendRequest};
use anyhow::{Result, bail};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

const GRAPH: &str = "https://graph.microsoft.com/v1.0/me";
const MSG_SELECT: &str = "id,conversationId,internetMessageId,subject,bodyPreview,body,from,toRecipients,ccRecipients,receivedDateTime,isRead,flag,hasAttachments";
const MAX_DELTA_PAGES: usize = 50;

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct GraphCursor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inbox: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sent: Option<String>,
}

impl GraphCursor {
    fn parse(raw: Option<&str>) -> Self {
        let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::default();
        };
        // Backward compatibility with legacy bare inbox deltaLink strings.
        if s.starts_with("https://") || s.starts_with("http://") {
            return Self {
                inbox: Some(s.to_string()),
                sent: None,
            };
        }
        serde_json::from_str(s).unwrap_or_default()
    }

    fn encode(&self) -> Option<String> {
        if self.inbox.is_none() && self.sent.is_none() {
            return None;
        }
        serde_json::to_string(self).ok()
    }
}

enum DeltaOutcome {
    Ok {
        messages: Vec<RawMessage>,
        next_cursor: Option<String>,
    },
    /// 410 Gone or 400/404 syncStateNotFound — token expired or invalid.
    Expired,
}

fn initial_delta_url(base_url: &str, folder: &str, cutoff_utc: &str) -> String {
    format!(
        "{base_url}/mailFolders/{folder}/messages/delta?$filter=receivedDateTime%20ge%20{cutoff_utc}&$select={MSG_SELECT}",
    )
}

fn is_partial_delta_item(m: &Value) -> bool {
    m["receivedDateTime"].as_str().is_none()
        || (m["subject"].as_str().is_none() && m["from"].is_null())
}

async fn fetch_full_message(
    http: &reqwest::Client,
    base_url: &str,
    access_token: &str,
    raw_id: &str,
) -> Option<Value> {
    let url = format!("{base_url}/messages/{}?$select={MSG_SELECT}", urlencoding::encode(raw_id));
    let resp = http.get(&url).bearer_auth(access_token).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<Value>().await.ok()
}

/// Follow a Microsoft Graph delta query (`@odata.nextLink` chain) until `@odata.deltaLink`
/// arrives or `MAX_DELTA_PAGES` is reached.
#[allow(clippy::too_many_arguments)]
async fn drain_delta(
    http: &reqwest::Client,
    base_url: &str,
    access_token: &str,
    account_id: &str,
    start_url: &str,
    in_inbox: bool,
    is_sent: bool,
    collect_messages: bool,
) -> Result<DeltaOutcome> {
    let mut url = start_url.to_string();
    let mut messages = Vec::new();
    let mut next_cursor: Option<String> = None;

    for _ in 0..MAX_DELTA_PAGES {
        let resp = http.get(&url).bearer_auth(access_token).send().await?;
        let status = resp.status();
        if status.as_u16() == 410 || status.as_u16() == 400 || status.as_u16() == 404 {
            return Ok(DeltaOutcome::Expired);
        }
        if !status.is_success() {
            bail!("Microsoft Graph delta returned HTTP {status}");
        }
        let val: Value = resp.json().await?;

        if collect_messages
            && let Some(items) = val["value"].as_array()
        {
            for m in items {
                if m.get("@removed").is_some() {
                    continue;
                }
                let parsed = if is_partial_delta_item(m) {
                    match m["id"].as_str() {
                        Some(raw_id) => fetch_full_message(http, base_url, access_token, raw_id)
                            .await
                            .and_then(|full| parse_graph_message(account_id, &full, in_inbox, is_sent)),
                        None => None,
                    }
                } else {
                    parse_graph_message(account_id, m, in_inbox, is_sent)
                };
                if let Some(msg) = parsed {
                    messages.push(msg);
                }
            }
        }

        if let Some(dl) = val["@odata.deltaLink"].as_str() {
            next_cursor = Some(dl.to_string());
            break;
        }
        if let Some(nl) = val["@odata.nextLink"].as_str() {
            next_cursor = Some(nl.to_string());
            url = nl.to_string();
            continue;
        }
        next_cursor = Some(url);
        break;
    }

    Ok(DeltaOutcome::Ok {
        messages,
        next_cursor,
    })
}

/// Obtain a fresh `@odata.deltaLink` for `folder` starting from `cutoff_utc`, following any
/// intermediate `@odata.nextLink` pages Graph may emit before the final `@odata.deltaLink`.
async fn init_delta_cursor(
    http: &reqwest::Client,
    base_url: &str,
    access_token: &str,
    folder: &str,
    cutoff_utc: &str,
) -> Option<String> {
    let url = initial_delta_url(base_url, folder, cutoff_utc);
    match drain_delta(http, base_url, access_token, "", &url, false, false, false).await {
        Ok(DeltaOutcome::Ok { next_cursor, .. }) => next_cursor,
        Ok(DeltaOutcome::Expired) => {
            tracing::warn!("graph delta init rejected for folder {folder}");
            None
        }
        Err(e) => {
            tracing::warn!("graph delta init failed for folder {folder}: {e}");
            None
        }
    }
}

async fn fetch_recent_sent(
    http: &reqwest::Client,
    base_url: &str,
    access_token: &str,
    account_id: &str,
    limit: usize,
) -> Vec<RawMessage> {
    let sent_url = format!(
        "{base_url}/mailFolders/sentitems/messages?$top={limit}&$orderby=receivedDateTime%20desc&$select={MSG_SELECT}"
    );
    let mut out = Vec::new();
    if let Ok(sr) = http.get(&sent_url).bearer_auth(access_token).send().await
        && sr.status().is_success()
        && let Ok(sval) = sr.json::<Value>().await
        && let Some(items) = sval["value"].as_array()
    {
        for m in items {
            if let Some(parsed) = parse_graph_message(account_id, m, false, true) {
                out.push(parsed);
            }
        }
    }
    out
}

/// Keep the latest occurrence of each message id when a delta round replays the same item.
fn dedup_keep_last(msgs: Vec<RawMessage>) -> Vec<RawMessage> {
    if msgs.len() <= 1 {
        return msgs;
    }
    let mut last_idx: HashMap<String, usize> = HashMap::with_capacity(msgs.len());
    for (i, m) in msgs.iter().enumerate() {
        last_idx.insert(m.id.clone(), i);
    }
    msgs.into_iter()
        .enumerate()
        .filter(|(i, m)| last_idx.get(&m.id) == Some(i))
        .map(|(_, m)| m)
        .collect()
}

pub async fn sync_account(
    http: &reqwest::Client,
    account_id: &str,
    cursor: Option<&str>,
    max_messages: usize,
) -> Result<(Vec<RawMessage>, Option<String>)> {
    let tok = auth::valid_access_token(http, account_id).await?;
    sync_account_with_base(http, GRAPH, &tok.access_token, account_id, cursor, max_messages).await
}

async fn sync_account_with_base(
    http: &reqwest::Client,
    base_url: &str,
    access_token: &str,
    account_id: &str,
    cursor: Option<&str>,
    max_messages: usize,
) -> Result<(Vec<RawMessage>, Option<String>)> {
    let mut out = Vec::new();
    let parsed_cursor = GraphCursor::parse(cursor);

    // Fast path: incremental Microsoft Graph delta query when we have a saved inbox deltaLink
    if let Some(inbox_url) = parsed_cursor.inbox.as_deref() {
        match drain_delta(http, base_url, access_token, account_id, inbox_url, true, false, true).await? {
            DeltaOutcome::Ok {
                messages,
                next_cursor: next_inbox,
            } => {
                out.extend(messages);

                // Track Sent Items incrementally via its own deltaLink too so idle syncs return 0 messages.
                let next_sent = if let Some(sent_url) = parsed_cursor.sent.as_deref() {
                    match drain_delta(http, base_url, access_token, account_id, sent_url, false, true, true).await? {
                        DeltaOutcome::Ok {
                            messages: sent_msgs,
                            next_cursor,
                        } => {
                            out.extend(sent_msgs);
                            next_cursor
                        }
                        DeltaOutcome::Expired => {
                            let cutoff = (Utc::now() - Duration::seconds(60)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
                            let fresh = init_delta_cursor(http, base_url, access_token, "sentitems", &cutoff).await;
                            out.extend(fetch_recent_sent(http, base_url, access_token, account_id, 15).await);
                            fresh
                        }
                    }
                } else {
                    let cutoff = (Utc::now() - Duration::seconds(60)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
                    let fresh = init_delta_cursor(http, base_url, access_token, "sentitems", &cutoff).await;
                    out.extend(fetch_recent_sent(http, base_url, access_token, account_id, 15).await);
                    fresh
                };

                let next = GraphCursor {
                    inbox: next_inbox,
                    sent: next_sent,
                };
                return Ok((dedup_keep_last(out), next.encode()));
            }
            DeltaOutcome::Expired => {
                tracing::info!("graph inbox delta token expired for {account_id}; running window sync");
            }
        }
    }

    // Initial/backfill sync: capture deltaLink cursors from slightly before the window fetch so
    // nothing arriving mid-sync is missed, then paginate inbox, sentitems, and archive.
    let cutoff = (Utc::now() - Duration::seconds(60)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let inbox_cursor = init_delta_cursor(http, base_url, access_token, "inbox", &cutoff).await;
    let sent_cursor = init_delta_cursor(http, base_url, access_token, "sentitems", &cutoff).await;

    for (folder, in_inbox, is_sent, lim) in [
        ("inbox", true, false, max_messages),
        ("sentitems", false, true, (max_messages * 3 / 4).max(50)),
        ("archive", false, false, max_messages / 2),
    ] {
        if lim == 0 {
            continue;
        }
        let mut fetched = 0usize;
        let mut next_url = Some(format!(
            "{base_url}/mailFolders/{folder}/messages?$top={}&$orderby=receivedDateTime%20desc&$select={MSG_SELECT}",
            lim.min(50)
        ));
        while fetched < lim {
            let Some(url) = next_url.take() else { break };
            let Ok(r) = http.get(&url).bearer_auth(access_token).send().await else { break };
            if !r.status().is_success() {
                break;
            }
            let Ok(resp) = r.json::<Value>().await else { break };
            let Some(items) = resp["value"].as_array() else { break };
            if items.is_empty() {
                break;
            }
            for m in items {
                if let Some(parsed) = parse_graph_message(account_id, m, in_inbox, is_sent) {
                    out.push(parsed);
                    fetched += 1;
                }
            }
            next_url = resp["@odata.nextLink"].as_str().map(String::from);
        }
    }

    let next = GraphCursor {
        inbox: inbox_cursor,
        sent: sent_cursor,
    };
    Ok((dedup_keep_last(out), next.encode()))
}

pub fn parse_graph_message(account_id: &str, m: &Value, in_inbox: bool, is_sent: bool) -> Option<RawMessage> {
    let raw_id = m["id"].as_str()?;
    let conv_id = m["conversationId"].as_str().unwrap_or(raw_id);
    let rfc_id = m["internetMessageId"].as_str().unwrap_or("").to_string();
    let subject = m["subject"].as_str().unwrap_or("(no subject)").to_string();
    let snippet = m["bodyPreview"].as_str().unwrap_or("").to_string();
    let ts = m["receivedDateTime"]
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp())
        .unwrap_or_else(|| chrono::Utc::now().timestamp());

    let from_obj = &m["from"]["emailAddress"];
    let from_email = from_obj["address"].as_str().unwrap_or("").to_string();
    let from_name = from_obj["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(&from_email)
        .to_string();

    let extract_recips = |field: &str| -> Vec<String> {
        m[field]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|r| {
                        let e = r["emailAddress"]["address"].as_str()?;
                        let n = r["emailAddress"]["name"].as_str().unwrap_or("");
                        if n.is_empty() || n.eq_ignore_ascii_case(e) {
                            Some(e.to_string())
                        } else {
                            Some(format!("{n} <{e}>"))
                        }
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let to_addrs = extract_recips("toRecipients");
    let cc_addrs = extract_recips("ccRecipients");

    let is_unread = !m["isRead"].as_bool().unwrap_or(true);
    let is_starred = m["flag"]["flagStatus"].as_str() == Some("flagged");

    let content_type = m["body"]["contentType"].as_str().unwrap_or("text");
    let content = m["body"]["content"].as_str().unwrap_or("");
    let (body_text, body_html) = if content_type.eq_ignore_ascii_case("html") {
        (String::new(), Some(content.to_string()))
    } else {
        (content.to_string(), None)
    };

    let attachments = if m["hasAttachments"].as_bool().unwrap_or(false) {
        vec![AttachmentMeta {
            id: format!("att:{raw_id}"),
            filename: "Attachment".into(),
            mime_type: "application/octet-stream".into(),
            size_bytes: 0,
        }]
    } else {
        vec![]
    };

    Some(RawMessage {
        id: format!("mg:{raw_id}"),
        thread_id: format!("mg:{account_id}:{conv_id}"),
        account_id: account_id.to_string(),
        rfc_message_id: rfc_id,
        in_reply_to: None,
        from_name,
        from_email,
        to_addrs,
        cc_addrs,
        subject,
        snippet,
        ts,
        is_unread,
        is_starred,
        in_inbox,
        is_sent,
        body_text,
        body_html,
        list_unsubscribe: false,
        list_unsubscribe_header: None,
        list_unsubscribe_post: false,
        ics_raw: None,
        body_hydrated: true,
        attachments,
    })
}

/// Query total remote item count across Inbox + Sent + Archive on Microsoft Graph.
pub async fn fetch_remote_total(http: &reqwest::Client, account_id: &str) -> Result<i64> {
    let tok = auth::valid_access_token(http, account_id).await?;
    let val: Value = http
        .get(format!("{GRAPH}/mailFolders?$top=20&$select=displayName,totalItemCount"))
        .bearer_auth(&tok.access_token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut sum = 0i64;
    if let Some(arr) = val["value"].as_array() {
        for f in arr {
            let name = f["displayName"].as_str().unwrap_or("");
            if matches!(name, "Inbox" | "Sent Items" | "Archive") {
                sum += f["totalItemCount"].as_i64().unwrap_or(0);
            }
        }
    }
    Ok(sum)
}

/// Paginate 100% of Inbox, Sent Items, and Archive via Microsoft Graph (`$top=100`, very fast!).
pub async fn backfill_all_folders(
    http: &reqwest::Client,
    account_id: &str,
    mut on_page: impl FnMut(&[RawMessage]),
) -> Result<usize> {
    let tok = auth::valid_access_token(http, account_id).await?;
    let mut total = 0usize;
    for (folder, in_inbox, is_sent) in [
        ("inbox", true, false),
        ("sentitems", false, true),
        ("archive", false, false),
    ] {
        let mut next_url = Some(format!(
            "{GRAPH}/mailFolders/{folder}/messages?$top=100&$orderby=receivedDateTime%20desc&$select=id,conversationId,internetMessageId,subject,bodyPreview,body,from,toRecipients,ccRecipients,receivedDateTime,isRead,flag,hasAttachments"
        ));
        while let Some(url) = next_url.take() {
            let resp = http.get(&url).bearer_auth(&tok.access_token).send().await?;
            if !resp.status().is_success() {
                break;
            }
            let val: Value = resp.json().await?;
            let mut batch = Vec::new();
            if let Some(items) = val["value"].as_array() {
                for m in items {
                    if let Some(p) = parse_graph_message(account_id, m, in_inbox, is_sent) {
                        batch.push(p);
                    }
                }
            }
            total += batch.len();
            if !batch.is_empty() {
                on_page(&batch);
            }
            next_url = val["@odata.nextLink"].as_str().map(String::from);
        }
    }
    Ok(total)
}

/// Live remote Microsoft Graph search fallback.
pub async fn search_remote(
    http: &reqwest::Client,
    account_id: &str,
    query: &str,
    max_results: usize,
) -> Result<Vec<RawMessage>> {
    let tok = auth::valid_access_token(http, account_id).await?;
    let clean_q = query.replace('"', " ");
    let url = format!(
        "{GRAPH}/messages?$search=\"{}\"&$top={}&$select=id,conversationId,internetMessageId,subject,bodyPreview,body,from,toRecipients,ccRecipients,receivedDateTime,isRead,flag,hasAttachments",
        urlencoding::encode(&clean_q),
        max_results.min(25)
    );
    let val: Value = http
        .get(&url)
        .bearer_auth(&tok.access_token)
        .header("ConsistencyLevel", "eventual")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut out = Vec::new();
    if let Some(items) = val["value"].as_array() {
        for m in items {
            if let Some(p) = parse_graph_message(account_id, m, true, false) {
                out.push(p);
            }
        }
    }
    Ok(out)
}

/// On-demand metadata lookup for Microsoft Graph internetMessageHeaders (List-Unsubscribe).
pub async fn fetch_unsubscribe_headers(
    http: &reqwest::Client,
    account_id: &str,
    msg_id: &str,
) -> Result<(Option<String>, bool)> {
    let raw_mid = msg_id.strip_prefix("mg:").unwrap_or(msg_id);
    let tok = auth::valid_access_token(http, account_id).await?;
    let val: Value = http
        .get(format!("{GRAPH}/messages/{raw_mid}?$select=internetMessageHeaders"))
        .bearer_auth(&tok.access_token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut lu: Option<String> = None;
    let mut post = false;
    if let Some(hs) = val["internetMessageHeaders"].as_array() {
        for h in hs {
            let n = h["name"].as_str().unwrap_or("");
            let v = h["value"].as_str().unwrap_or("");
            if n.eq_ignore_ascii_case("List-Unsubscribe") && !v.is_empty() {
                lu = Some(v.to_string());
            } else if n.eq_ignore_ascii_case("List-Unsubscribe-Post") && !v.is_empty() {
                post = true;
            }
        }
    }
    Ok((lu, post))
}

pub async fn mark_messages_read(http: &reqwest::Client, account_id: &str, msg_ids: &[String], read: bool) -> Result<()> {
    let tok = auth::valid_access_token(http, account_id).await?;
    for mid in msg_ids {
        let Some(raw) = mid.strip_prefix("mg:") else { continue };
        let _ = http
            .patch(format!("{GRAPH}/messages/{raw}"))
            .bearer_auth(&tok.access_token)
            .json(&serde_json::json!({ "isRead": read }))
            .send()
            .await;
    }
    Ok(())
}

/// Outlook's flag is its star.
pub async fn flag_messages(http: &reqwest::Client, account_id: &str, msg_ids: &[String], on: bool) -> Result<()> {
    let tok = auth::valid_access_token(http, account_id).await?;
    for mid in msg_ids {
        let Some(raw) = mid.strip_prefix("mg:") else { continue };
        let _ = http
            .patch(format!("{GRAPH}/messages/{raw}"))
            .bearer_auth(&tok.access_token)
            .json(&serde_json::json!({ "flag": { "flagStatus": if on { "flagged" } else { "notFlagged" } } }))
            .send()
            .await;
    }
    Ok(())
}

/// Move messages to a well-known folder (`inbox`, `archive`, …).
pub async fn move_messages(http: &reqwest::Client, account_id: &str, msg_ids: &[String], dest: &str) -> Result<()> {
    let tok = auth::valid_access_token(http, account_id).await?;
    for mid in msg_ids {
        let Some(raw) = mid.strip_prefix("mg:") else { continue };
        let _ = http
            .post(format!("{GRAPH}/messages/{raw}/move"))
            .bearer_auth(&tok.access_token)
            .json(&serde_json::json!({ "destinationId": dest }))
            .send()
            .await;
    }
    Ok(())
}

pub async fn archive_messages(http: &reqwest::Client, account_id: &str, msg_ids: &[String]) -> Result<()> {
    let tok = auth::valid_access_token(http, account_id).await?;
    for mid in msg_ids {
        let Some(raw) = mid.strip_prefix("mg:") else { continue };
        let _ = http
            .post(format!("{GRAPH}/messages/{raw}/move"))
            .bearer_auth(&tok.access_token)
            .json(&serde_json::json!({ "destinationId": "archive" }))
            .send()
            .await;
    }
    Ok(())
}

pub async fn send_message(http: &reqwest::Client, account_id: &str, req: &SendRequest) -> Result<()> {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD as B64;

    let tok = auth::valid_access_token(http, account_id).await?;
    let to_recips: Vec<Value> = req
        .to
        .iter()
        .map(|a| serde_json::json!({ "emailAddress": { "address": clean_addr(a) } }))
        .collect();
    let cc_recips: Vec<Value> = req
        .cc
        .iter()
        .map(|a| serde_json::json!({ "emailAddress": { "address": clean_addr(a) } }))
        .collect();
    let bcc_recips: Vec<Value> = req
        .bcc
        .iter()
        .map(|a| serde_json::json!({ "emailAddress": { "address": clean_addr(a) } }))
        .collect();

    let (body_type, body_content) = match req.body_html.as_deref().filter(|h| !h.trim().is_empty()) {
        Some(html) => ("HTML", crate::mime_build::wrap_outgoing_html(html)),
        None => ("Text", req.body_text.clone()),
    };

    let loaded = crate::mime_build::load_attachment_bytes(&req.attachments)?;
    let mut graph_atts: Vec<Value> = loaded
        .into_iter()
        .map(|(name, mime, bytes)| {
            serde_json::json!({
                "@odata.type": "#microsoft.graph.fileAttachment",
                "name": name,
                "contentType": mime,
                "contentBytes": B64.encode(bytes),
            })
        })
        .collect();
    if let Some(ics) = req.ics_reply.as_deref().filter(|c| !c.trim().is_empty()) {
        graph_atts.push(serde_json::json!({
            "@odata.type": "#microsoft.graph.fileAttachment",
            "name": "invite.ics",
            "contentType": "text/calendar; method=REPLY",
            "contentBytes": B64.encode(ics.as_bytes()),
        }));
    }

    let mut message = serde_json::json!({
        "subject": req.subject,
        "body": { "contentType": body_type, "content": body_content },
        "toRecipients": to_recips,
        "ccRecipients": cc_recips,
        "bccRecipients": bcc_recips,
    });
    if !graph_atts.is_empty() {
        message["attachments"] = Value::Array(graph_atts);
    }

    let payload = serde_json::json!({
        "message": message,
        "saveToSentItems": true
    });

    http.post(format!("{GRAPH}/sendMail"))
        .bearer_auth(&tok.access_token)
        .json(&payload)
        .send()
        .await?
        .error_for_status()?;
    Ok(())
}

fn clean_addr(raw: &str) -> String {
    if let (Some(a), Some(b)) = (raw.find('<'), raw.find('>')) {
        if b > a {
            return raw[a + 1..b].trim().to_string();
        }
    }
    raw.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::{Path, Query, State};
    use axum::http::StatusCode;
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    fn sample_msg(id: &str, subject: &str, is_read: bool) -> Value {
        json!({
            "id": id,
            "conversationId": format!("conv-{id}"),
            "internetMessageId": format!("<{id}@example.org>"),
            "subject": subject,
            "bodyPreview": "hello",
            "body": { "contentType": "text", "content": "hello world" },
            "from": { "emailAddress": { "name": "Ada", "address": "ada@example.org" } },
            "toRecipients": [{ "emailAddress": { "name": "Bob", "address": "bob@example.org" } }],
            "ccRecipients": [],
            "receivedDateTime": "2026-12-15T02:00:00Z",
            "isRead": is_read,
            "flag": { "flagStatus": "notFlagged" },
            "hasAttachments": false
        })
    }

    #[derive(Default)]
    struct MockState {
        base_url: String,
        window_calls: usize,
        delta_calls: usize,
        full_msg_calls: usize,
        expire_inbox_token: Option<String>,
        multipage_change: bool,
    }

    async fn spawn_mock_graph(state: Arc<Mutex<MockState>>) -> String {
        let app = Router::new()
            .route(
                "/mailFolders/{folder}/messages/delta",
                get(|State(st): State<Arc<Mutex<MockState>>>, Path(folder): Path<String>, Query(q): Query<HashMap<String, String>>| async move {
                    let mut s = st.lock().unwrap();
                    s.delta_calls += 1;
                    let base = s.base_url.clone();

                    if let Some(dt) = q.get("$deltatoken") {
                        if folder == "inbox" && s.expire_inbox_token.as_deref() == Some(dt.as_str()) {
                            return (StatusCode::GONE, Json(json!({ "error": { "code": "syncStateNotFound" } })));
                        }
                        if folder == "inbox" && s.multipage_change && dt == "inbox-1" {
                            return (
                                StatusCode::OK,
                                Json(json!({
                                    "value": [
                                        sample_msg("m1", "First", false),
                                        { "id": "gone-1", "@removed": { "reason": "deleted" } }
                                    ],
                                    "@odata.nextLink": format!("{base}/mailFolders/inbox/messages/delta?$skiptoken=change-p2")
                                })),
                            );
                        }
                        return (
                            StatusCode::OK,
                            Json(json!({
                                "value": [],
                                "@odata.deltaLink": format!("{base}/mailFolders/{folder}/messages/delta?$deltatoken={folder}-2")
                            })),
                        );
                    }

                    if let Some(sk) = q.get("$skiptoken") {
                        if sk == "change-p2" {
                            return (
                                StatusCode::OK,
                                Json(json!({
                                    "value": [
                                        { "id": "m2", "isRead": true },
                                        sample_msg("m1", "First", true)
                                    ],
                                    "@odata.deltaLink": format!("{base}/mailFolders/{folder}/messages/delta?$deltatoken={folder}-3")
                                })),
                            );
                        }
                        return (
                            StatusCode::OK,
                            Json(json!({
                                "value": [],
                                "@odata.deltaLink": format!("{base}/mailFolders/{folder}/messages/delta?$deltatoken={folder}-1")
                            })),
                        );
                    }

                    // Initial delta request: verify $filter is sent and simulate an intermediate @odata.nextLink for inbox.
                    assert!(
                        q.get("$filter").is_some_and(|f| f.starts_with("receivedDateTime ge ")),
                        "initial delta must filter by receivedDateTime ge ..., got {:?}",
                        q.get("$filter")
                    );
                    if folder == "inbox" {
                        (
                            StatusCode::OK,
                            Json(json!({
                                "value": [],
                                "@odata.nextLink": format!("{base}/mailFolders/inbox/messages/delta?$skiptoken=init-p2")
                            })),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            Json(json!({
                                "value": [],
                                "@odata.deltaLink": format!("{base}/mailFolders/{folder}/messages/delta?$deltatoken={folder}-1")
                            })),
                        )
                    }
                }),
            )
            .route(
                "/mailFolders/{folder}/messages",
                get(|State(st): State<Arc<Mutex<MockState>>>, Path(folder): Path<String>| async move {
                    let mut s = st.lock().unwrap();
                    s.window_calls += 1;
                    let value = match folder.as_str() {
                        "inbox" => vec![sample_msg("in-1", "Inbox msg", true)],
                        "sentitems" => vec![sample_msg("sent-1", "Sent msg", true)],
                        _ => vec![],
                    };
                    Json(json!({ "value": value }))
                }),
            )
            .route(
                "/messages/{id}",
                get(|State(st): State<Arc<Mutex<MockState>>>, Path(id): Path<String>| async move {
                    let mut s = st.lock().unwrap();
                    s.full_msg_calls += 1;
                    Json(sample_msg(&id, "Hydrated subject", true))
                }),
            )
            .with_state(state.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        state.lock().unwrap().base_url = base.clone();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        base
    }

    #[tokio::test]
    async fn initial_sync_captures_delta_links_and_idle_resync_returns_zero() {
        let st = Arc::new(Mutex::new(MockState::default()));
        let base = spawn_mock_graph(st.clone()).await;
        let http = reqwest::Client::new();

        // 1. Initial sync (no cursor) captures both inbox (across nextLink) and sent deltaLinks.
        let (msgs1, cur1) = sync_account_with_base(&http, &base, "tok", "mit", None, 50).await.unwrap();
        assert_eq!(msgs1.len(), 2);
        let cur1 = cur1.expect("initial sync must return encoded delta cursor");
        let parsed = GraphCursor::parse(Some(&cur1));
        assert!(parsed.inbox.as_deref().unwrap().contains("$deltatoken=inbox-1"));
        assert!(parsed.sent.as_deref().unwrap().contains("$deltatoken=sentitems-1"));
        let window_after_init = st.lock().unwrap().window_calls;

        // 2. Subsequent idle sync uses only deltaLinks and returns 0 messages (no window fetches).
        let (msgs2, cur2) = sync_account_with_base(&http, &base, "tok", "mit", Some(&cur1), 50).await.unwrap();
        assert!(msgs2.is_empty(), "idle delta sync must return 0 messages");
        assert_eq!(st.lock().unwrap().window_calls, window_after_init, "idle delta sync must not hit window endpoints");
        let parsed2 = GraphCursor::parse(cur2.as_deref());
        assert!(parsed2.inbox.as_deref().unwrap().contains("$deltatoken=inbox-2"));
        assert!(parsed2.sent.as_deref().unwrap().contains("$deltatoken=sentitems-2"));
    }

    #[tokio::test]
    async fn delta_drains_multipage_hydrates_partial_items_and_dedups() {
        let st = Arc::new(Mutex::new(MockState {
            multipage_change: true,
            ..Default::default()
        }));
        let base = spawn_mock_graph(st.clone()).await;
        let http = reqwest::Client::new();

        let cursor = GraphCursor {
            inbox: Some(format!("{base}/mailFolders/inbox/messages/delta?$deltatoken=inbox-1")),
            sent: Some(format!("{base}/mailFolders/sentitems/messages/delta?$deltatoken=sentitems-1")),
        }
        .encode()
        .unwrap();

        let (msgs, next_cur) = sync_account_with_base(&http, &base, "tok", "mit", Some(&cursor), 50).await.unwrap();
        assert_eq!(msgs.len(), 2, "expected m1 (deduped) + m2 (hydrated), skipping @removed");
        assert_eq!(st.lock().unwrap().full_msg_calls, 1, "partial delta item m2 should be hydrated");
        let m1 = msgs.iter().find(|m| m.id == "mg:m1").unwrap();
        assert!(!m1.is_unread, "dedup_keep_last should retain the later read=true state");
        let m2 = msgs.iter().find(|m| m.id == "mg:m2").unwrap();
        assert_eq!(m2.subject, "Hydrated subject");
        let parsed = GraphCursor::parse(next_cur.as_deref());
        assert!(parsed.inbox.as_deref().unwrap().contains("$deltatoken=inbox-3"));
    }

    #[tokio::test]
    async fn legacy_bare_cursor_upgrades_and_expired_token_falls_back() {
        let st = Arc::new(Mutex::new(MockState::default()));
        let base = spawn_mock_graph(st.clone()).await;
        let http = reqwest::Client::new();

        // Legacy bare inbox URL upgrades cleanly to JSON cursor with both inbox + sent.
        let legacy = format!("{base}/mailFolders/inbox/messages/delta?$deltatoken=inbox-1");
        let (msgs, upgraded) = sync_account_with_base(&http, &base, "tok", "mit", Some(&legacy), 50).await.unwrap();
        assert_eq!(msgs.len(), 1, "one-time sent fetch during legacy upgrade");
        let parsed = GraphCursor::parse(upgraded.as_deref());
        assert!(parsed.inbox.as_deref().unwrap().contains("$deltatoken=inbox-2"));
        assert!(parsed.sent.as_deref().unwrap().contains("$deltatoken=sentitems-1"));

        // Expired inbox token (410 Gone) falls back to window sync and re-initializes fresh deltaLinks.
        st.lock().unwrap().expire_inbox_token = Some("inbox-expired".into());
        let expired = GraphCursor {
            inbox: Some(format!("{base}/mailFolders/inbox/messages/delta?$deltatoken=inbox-expired")),
            sent: Some(format!("{base}/mailFolders/sentitems/messages/delta?$deltatoken=sentitems-1")),
        }
        .encode()
        .unwrap();
        let (msgs_fb, fresh) = sync_account_with_base(&http, &base, "tok", "mit", Some(&expired), 50).await.unwrap();
        assert_eq!(msgs_fb.len(), 2);
        let parsed_fb = GraphCursor::parse(fresh.as_deref());
        assert!(parsed_fb.inbox.as_deref().unwrap().contains("$deltatoken=inbox-1"));
        assert!(parsed_fb.sent.as_deref().unwrap().contains("$deltatoken=sentitems-1"));
    }
}
