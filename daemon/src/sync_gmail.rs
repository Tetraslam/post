use crate::auth;
use crate::model::{AttachmentMeta, RawMessage, SendRequest};
use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::stream::{self, StreamExt};
use serde_json::Value;

const BASE: &str = "https://gmail.googleapis.com/gmail/v1/users/me";

pub async fn sync_account(
    http: &reqwest::Client,
    account_id: &str,
    cursor: Option<&str>,
    max_threads: usize,
) -> Result<(Vec<RawMessage>, Option<String>)> {
    let tok = auth::valid_access_token(http, account_id).await?;

    // Fast path: incremental delta via users.history.list when we already have a historyId cursor
    if let Some(start_id) = cursor.filter(|s| !s.is_empty()) {
        let resp = http
            .get(format!("{BASE}/history?startHistoryId={start_id}&historyTypes=messageAdded&historyTypes=labelAdded&historyTypes=labelRemoved"))
            .bearer_auth(&tok.access_token)
            .send()
            .await?;
        if resp.status().is_success() {
            let val: Value = resp.json().await?;
            let new_cursor = val["historyId"].as_str().map(String::from).or_else(|| Some(start_id.to_string()));
            let mut tids = std::collections::HashSet::new();
            if let Some(hist) = val["history"].as_array() {
                for h in hist {
                    for key in ["messagesAdded", "labelsAdded", "labelsRemoved"] {
                        if let Some(arr) = h[key].as_array() {
                            for item in arr {
                                if let Some(tid) = item["message"]["threadId"].as_str() {
                                    tids.insert(tid.to_string());
                                }
                            }
                        }
                    }
                }
            }
            let mut out = Vec::new();
            for tid in tids {
                if let Ok(r) = http
                    .get(format!("{BASE}/threads/{tid}?format=full"))
                    .bearer_auth(&tok.access_token)
                    .send()
                    .await
                {
                    if let Ok(thr) = r.json::<Value>().await {
                        if let Some(msgs) = thr["messages"].as_array() {
                            for m in msgs {
                                if let Some(parsed) = parse_gmail_message(account_id, &tid, m) {
                                    out.push(parsed);
                                }
                            }
                        }
                    }
                }
            }
            return Ok((out, new_cursor));
        }
        // 404 means historyId expired — fall through to full sync
    }

    let profile: Value = http
        .get(format!("{BASE}/profile"))
        .bearer_auth(&tok.access_token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let new_cursor = profile["historyId"].as_str().map(String::from);

    let mut thread_ids: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (label_opt, lim) in [
        (Some("INBOX"), max_threads),
        (Some("SENT"), (max_threads * 3 / 4).max(40)),
        (None, max_threads / 2),
    ] {
        if lim == 0 {
            continue;
        }
        let mut collected = 0usize;
        let mut page_token: Option<String> = None;
        while collected < lim {
            let page_sz = (lim - collected).min(100);
            let mut url = format!("{BASE}/threads?maxResults={page_sz}");
            if let Some(lbl) = label_opt {
                url.push_str(&format!("&labelIds={lbl}"));
            }
            if let Some(pt) = &page_token {
                url.push_str(&format!("&pageToken={}", urlencoding::encode(pt)));
            }
            let resp = http.get(&url).bearer_auth(&tok.access_token).send().await?;
            let Ok(list) = resp.json::<Value>().await else { break };
            let Some(arr) = list["threads"].as_array() else { break };
            if arr.is_empty() {
                break;
            }
            for t in arr {
                if let Some(id) = t["id"].as_str() {
                    if seen.insert(id.to_string()) {
                        thread_ids.push(id.to_string());
                    }
                    collected += 1;
                }
            }
            page_token = list["nextPageToken"].as_str().map(String::from);
            if page_token.is_none() {
                break;
            }
        }
    }

    // Fetch thread details 8-way concurrently so 250+ threads finish in a few seconds
    let access_token = tok.access_token.clone();
    let acct = account_id.to_string();
    let batches: Vec<Vec<RawMessage>> = stream::iter(thread_ids)
        .map(|tid| {
            let http = http.clone();
            let token = access_token.clone();
            let acct = acct.clone();
            async move {
                let resp = match http
                    .get(format!("{BASE}/threads/{tid}?format=full"))
                    .bearer_auth(&token)
                    .send()
                    .await
                {
                    Ok(r) if r.status().is_success() => r,
                    _ => return Vec::new(),
                };
                let Ok(thr) = resp.json::<Value>().await else { return Vec::new() };
                let Some(msgs) = thr["messages"].as_array() else { return Vec::new() };
                msgs.iter()
                    .filter_map(|m| parse_gmail_message(&acct, &tid, m))
                    .collect::<Vec<_>>()
            }
        })
        .buffer_unordered(8)
        .collect()
        .await;

    let mut out = Vec::new();
    for b in batches {
        out.extend(b);
    }
    Ok((out, new_cursor))
}

/// Gmail ids carry the time the message was made: the id as a number, shifted right 20 bits, is
/// milliseconds since 1970.
pub fn ts_from_gmail_id(id: &str) -> Option<i64> {
    let ms = i64::from_str_radix(id.trim_start_matches("gm:"), 16).ok()? >> 20;
    (ms > 0).then_some(ms / 1000)
}

/// `internalDate`, unless it is missing or absurd. Google has sent at least one message whose
/// internalDate was a calendar date written as a number, which lands six centuries from now.
fn sane_ts(internal: Option<i64>, id: &str) -> i64 {
    let now = chrono::Utc::now().timestamp();
    match internal {
        Some(ts) if ts > 0 && ts <= now + 2 * 86400 => ts,
        _ => ts_from_gmail_id(id).filter(|ts| *ts <= now + 2 * 86400).unwrap_or(now),
    }
}

fn parse_gmail_message(account_id: &str, tid: &str, m: &Value) -> Option<RawMessage> {
    let id = m["id"].as_str()?.to_string();
    // Gmail escapes its preview as HTML; it is shown as text everywhere here.
    let snippet = m["snippet"]
        .as_str()
        .unwrap_or("")
        .replace("&#39;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&");
    let ts = sane_ts(m["internalDate"].as_str().and_then(|s| s.parse::<i64>().ok()).map(|ms| ms / 1000), &id);

    let labels: Vec<&str> = m["labelIds"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let is_unread = labels.contains(&"UNREAD");
    let is_starred = labels.contains(&"STARRED");
    let in_inbox = labels.contains(&"INBOX");
    let is_sent = labels.contains(&"SENT");

    let payload = &m["payload"];
    let header = |name: &str| -> String {
        payload["headers"]
            .as_array()
            .and_then(|hs| {
                hs.iter().find_map(|h| {
                    if h["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(name)) {
                        h["value"].as_str().map(String::from)
                    } else {
                        None
                    }
                })
            })
            .unwrap_or_default()
    };

    let from_raw = header("From");
    let (from_name, from_email) = split_addr(&from_raw);
    let to_addrs = split_addr_list(&header("To"));
    let cc_addrs = split_addr_list(&header("Cc"));
    let subject = header("Subject");
    let rfc_id = header("Message-ID");
    let in_reply_to = {
        let v = header("In-Reply-To");
        if v.is_empty() { None } else { Some(v) }
    };
    let lu_raw = header("List-Unsubscribe");
    let list_unsubscribe = !lu_raw.is_empty();
    let list_unsubscribe_header = if lu_raw.is_empty() { None } else { Some(lu_raw) };
    let list_unsubscribe_post = !header("List-Unsubscribe-Post").is_empty();

    let mut body_text = String::new();
    let mut body_html: Option<String> = None;
    let mut ics_raw: Option<String> = None;
    let mut attachments = Vec::new();
    collect_parts(payload, &mut body_text, &mut body_html, &mut ics_raw, &mut attachments);

    Some(RawMessage {
        id: format!("gm:{id}"),
        thread_id: format!("gm:{account_id}:{tid}"),
        account_id: account_id.to_string(),
        rfc_message_id: rfc_id,
        in_reply_to,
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
        list_unsubscribe,
        list_unsubscribe_header,
        list_unsubscribe_post,
        ics_raw,
        body_hydrated: true,
        attachments,
    })
}

/// Parse a `format=metadata` Gmail message (headers + snippet + labels; hydrated on demand when opened).
#[allow(dead_code)]
pub fn parse_gmail_metadata_message(account_id: &str, tid: &str, m: &Value) -> Option<RawMessage> {
    let mut parsed = parse_gmail_message(account_id, tid, m)?;
    parsed.body_hydrated = false;
    if parsed.body_text.is_empty() {
        parsed.body_text = parsed.snippet.clone();
    }
    Some(parsed)
}

/// Fetch one full Gmail thread on demand (used for instant hydration when opening a metadata-only thread).
pub async fn fetch_thread_full(
    http: &reqwest::Client,
    account_id: &str,
    thread_id: &str,
) -> Result<Vec<RawMessage>> {
    let raw_tid = thread_id.rsplit(':').next().unwrap_or(thread_id);
    let tok = auth::valid_access_token(http, account_id).await?;
    let thr: Value = http
        .get(format!("{BASE}/threads/{raw_tid}?format=full"))
        .bearer_auth(&tok.access_token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut out = Vec::new();
    if let Some(msgs) = thr["messages"].as_array() {
        for m in msgs {
            if let Some(p) = parse_gmail_message(account_id, raw_tid, m) {
                out.push(p);
            }
        }
    }
    Ok(out)
}

/// Fetch remote Gmail profile total message count.
#[allow(dead_code)]
pub async fn fetch_profile_total(http: &reqwest::Client, account_id: &str) -> Result<i64> {
    let tok = auth::valid_access_token(http, account_id).await?;
    let prof: Value = http
        .get(format!("{BASE}/profile"))
        .bearer_auth(&tok.access_token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(prof["messagesTotal"].as_i64().unwrap_or(0))
}

/// Fetch one resumable page (up to 100 threads) of Gmail history using fast `format=metadata`,
/// skipping any thread IDs already present in `existing_tids`.
/// Returns `(ingested_messages, next_page_token, hit_rate_limit)`.
#[allow(dead_code)]
pub async fn fetch_backfill_page(
    http: &reqwest::Client,
    account_id: &str,
    page_token: Option<&str>,
    existing_tids: &std::collections::HashSet<String>,
    full_bodies: bool,
) -> Result<(Vec<RawMessage>, Option<String>, bool)> {
    let tok = auth::valid_access_token(http, account_id).await?;
    let mut url = format!("{BASE}/threads?maxResults=100");
    if let Some(pt) = page_token.filter(|s| !s.is_empty()) {
        url.push_str(&format!("&pageToken={}", urlencoding::encode(pt)));
    }
    let resp = http.get(&url).bearer_auth(&tok.access_token).send().await?;
    if resp.status().as_u16() == 429 || resp.status().as_u16() == 403 {
        return Ok((Vec::new(), page_token.map(String::from), true));
    }
    let list: Value = resp.error_for_status()?.json().await?;
    let next_token = list["nextPageToken"].as_str().map(String::from);
    let mut to_fetch = Vec::new();
    if let Some(arr) = list["threads"].as_array() {
        for t in arr {
            if let Some(raw_tid) = t["id"].as_str() {
                let db_tid = format!("gm:{account_id}:{raw_tid}");
                if !existing_tids.contains(&db_tid) {
                    to_fetch.push(raw_tid.to_string());
                }
            }
        }
    }
    if to_fetch.is_empty() {
        return Ok((Vec::new(), next_token, false));
    }

    let fmt_qs = if full_bodies {
        "format=full"
    } else {
        "format=metadata&metadataHeaders=From&metadataHeaders=To&metadataHeaders=Cc&metadataHeaders=Subject&metadataHeaders=Date&metadataHeaders=Message-ID&metadataHeaders=In-Reply-To&metadataHeaders=List-Unsubscribe&metadataHeaders=List-Unsubscribe-Post"
    };
    let access = tok.access_token.clone();
    let acct = account_id.to_string();
    let rate_limited = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let rl = std::sync::Arc::clone(&rate_limited);

    let batches: Vec<Vec<RawMessage>> = stream::iter(to_fetch)
        .map(|tid| {
            let http = http.clone();
            let token = access.clone();
            let acct = acct.clone();
            let rl = std::sync::Arc::clone(&rl);
            async move {
                let resp = match http
                    .get(format!("{BASE}/threads/{tid}?{fmt_qs}"))
                    .bearer_auth(&token)
                    .send()
                    .await
                {
                    Ok(r) if r.status().as_u16() == 429 => {
                        rl.store(true, std::sync::atomic::Ordering::Relaxed);
                        return Vec::new();
                    }
                    Ok(r) if r.status().is_success() => r,
                    _ => return Vec::new(),
                };
                let Ok(thr) = resp.json::<Value>().await else { return Vec::new() };
                let Some(msgs) = thr["messages"].as_array() else { return Vec::new() };
                msgs.iter()
                    .filter_map(|m| {
                        if full_bodies {
                            parse_gmail_message(&acct, &tid, m)
                        } else {
                            parse_gmail_metadata_message(&acct, &tid, m)
                        }
                    })
                    .collect::<Vec<_>>()
            }
        })
        .buffer_unordered(6)
        .collect()
        .await;

    let mut out = Vec::new();
    for b in batches {
        out.extend(b);
    }
    let hit_rl = rate_limited.load(std::sync::atomic::Ordering::Relaxed);
    // If we hit a 429 mid-page, keep the same page_token so missed threads retry after backoff
    Ok((out, if hit_rl { page_token.map(String::from) } else { next_token }, hit_rl))
}

/// Live remote Gmail search (finds any email in 52k+ history immediately even before backfill finishes).
pub async fn search_remote(
    http: &reqwest::Client,
    account_id: &str,
    query: &str,
    max_results: usize,
) -> Result<Vec<RawMessage>> {
    let tok = auth::valid_access_token(http, account_id).await?;
    let url = format!(
        "{BASE}/threads?maxResults={}&q={}",
        max_results.min(25),
        urlencoding::encode(query)
    );
    let list: Value = http
        .get(&url)
        .bearer_auth(&tok.access_token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let tids: Vec<String> = list["threads"]
        .as_array()
        .map(|a| a.iter().filter_map(|t| t["id"].as_str().map(String::from)).collect())
        .unwrap_or_default();

    let access = tok.access_token.clone();
    let acct = account_id.to_string();
    let batches: Vec<Vec<RawMessage>> = stream::iter(tids)
        .map(|tid| {
            let http = http.clone();
            let token = access.clone();
            let acct = acct.clone();
            async move {
                let Ok(r) = http
                    .get(format!("{BASE}/threads/{tid}?format=full"))
                    .bearer_auth(&token)
                    .send()
                    .await
                else {
                    return Vec::new();
                };
                if !r.status().is_success() {
                    return Vec::new();
                }
                let Ok(thr) = r.json::<Value>().await else { return Vec::new() };
                let Some(msgs) = thr["messages"].as_array() else { return Vec::new() };
                msgs.iter()
                    .filter_map(|m| parse_gmail_message(&acct, &tid, m))
                    .collect::<Vec<_>>()
            }
        })
        .buffer_unordered(6)
        .collect()
        .await;
    let mut out = Vec::new();
    for b in batches {
        out.extend(b);
    }
    Ok(out)
}

fn collect_parts(
    part: &Value,
    text: &mut String,
    html: &mut Option<String>,
    ics: &mut Option<String>,
    atts: &mut Vec<AttachmentMeta>,
) {
    let mime = part["mimeType"].as_str().unwrap_or("");
    let filename = part["filename"].as_str().unwrap_or("");
    if !filename.is_empty() {
        let att_id = part["body"]["attachmentId"].as_str().unwrap_or("").to_string();
        let size = part["body"]["size"].as_i64().unwrap_or(0);
        if (mime.eq_ignore_ascii_case("text/calendar") || filename.to_ascii_lowercase().ends_with(".ics"))
            && ics.is_none()
        {
            if let Some(data) = part["body"]["data"].as_str() {
                if let Ok(bytes) = decode_gmail_b64(data) {
                    *ics = Some(String::from_utf8_lossy(&bytes).into_owned());
                }
            }
        }
        atts.push(AttachmentMeta {
            id: att_id,
            filename: filename.to_string(),
            mime_type: mime.to_string(),
            size_bytes: size,
        });
    } else if let Some(data) = part["body"]["data"].as_str() {
        if let Ok(bytes) = decode_gmail_b64(data) {
            let s = String::from_utf8_lossy(&bytes).into_owned();
            if mime.eq_ignore_ascii_case("text/plain") && text.is_empty() {
                *text = s;
            } else if mime.eq_ignore_ascii_case("text/html") && html.is_none() {
                *html = Some(s);
            } else if (mime.eq_ignore_ascii_case("text/calendar")
                || mime.eq_ignore_ascii_case("application/ics"))
                && ics.is_none()
            {
                *ics = Some(s);
            }
        }
    }
    if let Some(parts) = part["parts"].as_array() {
        for p in parts {
            collect_parts(p, text, html, ics, atts);
        }
    }
}

/// On-demand metadata lookup for `List-Unsubscribe` + `List-Unsubscribe-Post` on already-synced messages.
pub async fn fetch_unsubscribe_headers(
    http: &reqwest::Client,
    account_id: &str,
    msg_id: &str,
) -> Result<(Option<String>, bool)> {
    let raw_mid = msg_id.strip_prefix("gm:").unwrap_or(msg_id);
    let tok = auth::valid_access_token(http, account_id).await?;
    let val: Value = http
        .get(format!(
            "{BASE}/messages/{raw_mid}?format=metadata&metadataHeaders=List-Unsubscribe&metadataHeaders=List-Unsubscribe-Post"
        ))
        .bearer_auth(&tok.access_token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut lu: Option<String> = None;
    let mut post = false;
    if let Some(hs) = val["payload"]["headers"].as_array() {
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

fn decode_gmail_b64(s: &str) -> Result<Vec<u8>> {
    let clean = s.replace('-', "+").replace('_', "/");
    let padded = match clean.len() % 4 {
        2 => format!("{clean}=="),
        3 => format!("{clean}="),
        _ => clean,
    };
    base64::engine::general_purpose::STANDARD
        .decode(padded)
        .context("decoding gmail base64")
}

pub async fn modify_thread(
    http: &reqwest::Client,
    account_id: &str,
    thread_id: &str,
    add: &[&str],
    remove: &[&str],
) -> Result<()> {
    let Some(raw_tid) = thread_id.rsplit(':').next() else { return Ok(()) };
    let tok = auth::valid_access_token(http, account_id).await?;
    http.post(format!("{BASE}/threads/{raw_tid}/modify"))
        .bearer_auth(&tok.access_token)
        .json(&serde_json::json!({
            "addLabelIds": add,
            "removeLabelIds": remove,
        }))
        .send()
        .await?
        .error_for_status()?;
    Ok(())
}

/// Add and remove labels on many messages at once. Gmail takes a thousand ids a call.
pub async fn batch_modify(
    http: &reqwest::Client,
    account_id: &str,
    msg_ids: &[String],
    add: &[&str],
    remove: &[&str],
) -> Result<()> {
    let ids: Vec<&str> = msg_ids.iter().filter_map(|m| m.strip_prefix("gm:")).collect();
    if ids.is_empty() || (add.is_empty() && remove.is_empty()) {
        return Ok(());
    }
    let tok = auth::valid_access_token(http, account_id).await?;
    for chunk in ids.chunks(1000) {
        http.post(format!("{BASE}/messages/batchModify"))
            .bearer_auth(&tok.access_token)
            .json(&serde_json::json!({ "ids": chunk, "addLabelIds": add, "removeLabelIds": remove }))
            .send()
            .await?
            .error_for_status()?;
    }
    Ok(())
}

pub async fn send_message(http: &reqwest::Client, account_id: &str, req: &SendRequest) -> Result<()> {
    let tok = auth::valid_access_token(http, account_id).await?;
    let mime = crate::mime_build::build_rfc2822(&tok.email, req, true)?;
    let raw = URL_SAFE_NO_PAD.encode(&mime);
    let mut body = serde_json::json!({ "raw": raw });
    if let Some(tid) = &req.reply_to_thread_id {
        if let Some(raw_tid) = tid.rsplit(':').next() {
            if tid.starts_with("gm:") {
                body["threadId"] = Value::String(raw_tid.to_string());
            }
        }
    }

    http.post(format!("{BASE}/messages/send"))
        .bearer_auth(&tok.access_token)
        .json(&body)
        .send()
        .await?
        .error_for_status()?;
    Ok(())
}

pub fn split_addr(raw: &str) -> (String, String) {
    if let (Some(a), Some(b)) = (raw.find('<'), raw.find('>')) {
        if b > a {
            let email = raw[a + 1..b].trim().to_string();
            let name = raw[..a].trim().trim_matches('"').to_string();
            return (if name.is_empty() { email.clone() } else { name }, email);
        }
    }
    let e = raw.trim().to_string();
    (e.clone(), e)
}

pub fn split_addr_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absurd_internal_date_falls_back_to_the_id() {
        // An id made in March 2026, with an internalDate that reads as the year 2612.
        let id = "19cc0da7a75a436b";
        let from_id = ts_from_gmail_id(id).unwrap();
        assert!((1_772_000_000..1_773_500_000).contains(&from_id));
        assert_eq!(sane_ts(Some(20_260_305_120), id), from_id);
        assert_eq!(sane_ts(None, id), from_id);
        assert_eq!(sane_ts(Some(1_700_000_000), id), 1_700_000_000);
    }
}
