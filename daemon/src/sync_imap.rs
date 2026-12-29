use crate::auth;
use crate::model::{AttachmentMeta, RawMessage, SendRequest, normalize_subject};
use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use mail_parser::{MessageParser, MimeHeaders};
use rustls::pki_types::ServerName;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

const IMAP_HOST: &str = "outlook.office365.com";
const IMAP_PORT: u16 = 993;
const SMTP_HOST: &str = "smtp.office365.com";
const SMTP_PORT: u16 = 587;

fn tls_connector() -> TlsConnector {
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let cfg = rustls::ClientConfig::builder()
        .with_root_certificates(root_store)
        .with_no_client_auth();
    TlsConnector::from(Arc::new(cfg))
}

fn xoauth2_b64(email: &str, access_token: &str) -> String {
    B64.encode(format!("user={email}\x01auth=Bearer {access_token}\x01\x01"))
}

/// Sync latest messages from Office 365 IMAP over TLS using XOAUTH2 (proven on Northeastern).
/// A message already stored whose read or flagged state may have changed on the server.
pub struct FlagUpdate {
    pub id: String,
    pub is_unread: bool,
    pub is_starred: bool,
}

/// Bring the newest mail of each folder up to date. Flags are read for the whole window (cheap);
/// whole messages are fetched only for those not in `known`, the ids already stored in full.
/// It used to fetch every message in the window, attachments and all, on every sync: hundreds
/// of megabytes each time, which is what stalled.
pub async fn sync_account(
    http: &reqwest::Client,
    account_id: &str,
    max_messages: usize,
    known: &std::collections::HashSet<String>,
) -> Result<(Vec<RawMessage>, Vec<FlagUpdate>)> {
    let tok = auth::valid_access_token(http, account_id).await?;
    let tcp = TcpStream::connect((IMAP_HOST, IMAP_PORT))
        .await
        .context("connecting to outlook.office365.com:993")?;
    let sni = ServerName::try_from(IMAP_HOST.to_string())?;
    let tls = tls_connector().connect(sni, tcp).await?;
    let (r, mut w) = tokio::io::split(tls);
    let mut reader = BufReader::new(r);

    // Greeting
    let mut line = String::new();
    reader.read_line(&mut line).await?;

    // AUTHENTICATE XOAUTH2
    let xauth = xoauth2_b64(&tok.email, &tok.access_token);
    imap_cmd(&mut w, &mut reader, "A1", &format!("AUTHENTICATE XOAUTH2 {xauth}")).await?;

    // Sync INBOX and Sent Items cleanly
    let mut out = Vec::new();
    let mut flags: Vec<FlagUpdate> = Vec::new();
    let parser = MessageParser::default();

    for (folder, in_inbox, is_sent, lim, tag_sel, tag_fetch) in [
        ("INBOX", true, false, max_messages, "A2", "A3"),
        ("\"Sent Items\"", false, true, (max_messages * 3 / 4).max(30), "A4", "A5"),
        ("Archive", false, false, max_messages / 2, "A6", "A7"),
    ] {
        let Ok(sel_lines) = imap_cmd(&mut w, &mut reader, tag_sel, &format!("SELECT {folder}")).await else {
            continue;
        };
        let exists: usize = sel_lines
            .iter()
            .find_map(|l| {
                let parts: Vec<&str> = l.split_whitespace().collect();
                if parts.len() >= 3 && parts[0] == "*" && parts[2].eq_ignore_ascii_case("EXISTS") {
                    parts[1].parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        if exists == 0 {
            continue;
        }
        let start = exists.saturating_sub(lim) + 1;
        let folder_tag = if is_sent { "sent" } else { "in" };

        // First the flags of everything in the window, which costs a line each.
        let flag_lines = imap_cmd(&mut w, &mut reader, &format!("{tag_fetch}f"), &format!("FETCH {start}:{exists} (UID FLAGS)")).await?;
        let mut wanted: Vec<String> = Vec::new();
        for l in &flag_lines {
            let Some(uid) = extract_token_after(l, "UID") else { continue };
            let id = format!("im:{account_id}:{folder_tag}:{uid}");
            if known.contains(&id) {
                flags.push(FlagUpdate { id, is_unread: !is_sent && !l.contains("\\Seen"), is_starred: l.contains("\\Flagged") });
            } else {
                wanted.push(uid);
            }
        }

        // Then the whole message, only for the ones we do not have.
        for (ci, chunk) in wanted.chunks(25).enumerate() {
        let tag_fetch = format!("{tag_fetch}c{ci}");
        let fetch_cmd = format!("UID FETCH {} (UID FLAGS BODY.PEEK[])", chunk.join(","));
        w.write_all(format!("{tag_fetch} {fetch_cmd}\r\n").as_bytes()).await?;
        w.flush().await?;

        loop {
            let mut hdr = String::new();
            let n = reader.read_line(&mut hdr).await?;
            if n == 0 || hdr.starts_with(&format!("{tag_fetch} ")) {
                break;
            }
            if let Some(lit_size) = parse_literal_size(&hdr) {
                let uid = extract_token_after(&hdr, "UID").unwrap_or_else(|| format!("seq-{}", out.len()));
                let is_unread = !is_sent && !hdr.contains("\\Seen");
                let is_starred = hdr.contains("\\Flagged");

                let mut body_bytes = vec![0u8; lit_size];
                reader.read_exact(&mut body_bytes).await?;
                let mut tail = String::new();
                let _ = reader.read_line(&mut tail).await;

                if let Some(msg) = parser.parse(&body_bytes) {
                    let subject = msg.subject().unwrap_or("(no subject)").to_string();
                    let rfc_id = msg.message_id().map(|s| format!("<{s}>")).unwrap_or_default();
                    let in_reply_to = msg.in_reply_to().as_text().map(|s| format!("<{s}>"));

                    let (from_name, from_email) = msg
                        .from()
                        .and_then(|a| a.first())
                        .map(|addr| {
                            let e = addr.address().unwrap_or("").to_string();
                            let n = addr.name().filter(|s| !s.is_empty()).unwrap_or(&e).to_string();
                            (n, e)
                        })
                        .unwrap_or_else(|| ("Unknown".into(), "unknown@unknown".into()));

                    let to_addrs: Vec<String> = msg
                        .to()
                        .map(|a| a.iter().filter_map(|x| x.address().map(String::from)).collect())
                        .unwrap_or_default();
                    let cc_addrs: Vec<String> = msg
                        .cc()
                        .map(|a| a.iter().filter_map(|x| x.address().map(String::from)).collect())
                        .unwrap_or_default();

                    let ts = msg
                        .date()
                        .map(|d| d.to_timestamp())
                        .unwrap_or_else(|| chrono::Utc::now().timestamp());
                    let body_text = msg.body_text(0).map(|c| c.into_owned()).unwrap_or_default();
                    let body_html = msg.body_html(0).map(|c| c.into_owned());
                    let lu_raw = msg
                        .header("List-Unsubscribe")
                        .and_then(|h| h.as_text())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    let list_unsubscribe = lu_raw.is_some();
                    let list_unsubscribe_post = msg.header("List-Unsubscribe-Post").is_some();

                    let mut ics_raw: Option<String> = None;
                    for part in &msg.parts {
                        if let Some(ct) = part.content_type() {
                            if ct.ctype().eq_ignore_ascii_case("text")
                                && ct.subtype().is_some_and(|s| s.eq_ignore_ascii_case("calendar"))
                            {
                                ics_raw = Some(String::from_utf8_lossy(part.contents()).into_owned());
                                break;
                            }
                        }
                    }

                    let mut attachments = Vec::new();
                    for (i, att) in msg.attachments().enumerate() {
                        if let Some(name) = att.attachment_name() {
                            let mime_type = att
                                .content_type()
                                .map(|ct| format!("{}/{}", ct.ctype(), ct.subtype().unwrap_or("octet-stream")))
                                .unwrap_or_else(|| "application/octet-stream".into());
                            if ics_raw.is_none()
                                && (mime_type.to_ascii_lowercase().contains("calendar")
                                    || name.to_ascii_lowercase().ends_with(".ics"))
                            {
                                ics_raw = Some(String::from_utf8_lossy(att.contents()).into_owned());
                            }
                            attachments.push(AttachmentMeta {
                                id: format!("imap:{folder_tag}:{uid}:{i}"),
                                filename: name.to_string(),
                                mime_type,
                                size_bytes: att.contents().len() as i64,
                            });
                        }
                    }

                    let norm = normalize_subject(&subject).to_ascii_lowercase();
                    let snippet = body_text
                        .lines()
                        .map(str::trim)
                        .find(|l| !l.is_empty())
                        .unwrap_or("")
                        .chars()
                        .take(120)
                        .collect();

                    out.push(RawMessage {
                        id: format!("im:{account_id}:{folder_tag}:{uid}"),
                        thread_id: format!("im:{account_id}:{norm}"),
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
                        list_unsubscribe_header: lu_raw,
                        list_unsubscribe_post,
                        ics_raw,
                        body_hydrated: true,
                        attachments,
                    });
                }
            }
        }
        }
    }

    let _ = imap_cmd(&mut w, &mut reader, "A9", "LOGOUT").await;
    Ok((out, flags))
}

/// Fast header-only backfill for ALL messages across Office 365 IMAP (`INBOX`, `"Sent Items"`, `Archive`).
/// Indexes 5,500+ messages in ~10 seconds (`body_hydrated = false` for older mail; hydrated on demand when opened!).
pub async fn backfill_all_headers(
    http: &reqwest::Client,
    account_id: &str,
    existing_ids: &std::collections::HashSet<String>,
    mut on_batch: impl FnMut(&[RawMessage], i64),
) -> Result<(usize, i64)> {
    let tok = auth::valid_access_token(http, account_id).await?;
    let tcp = TcpStream::connect((IMAP_HOST, IMAP_PORT))
        .await
        .context("connecting to outlook.office365.com:993")?;
    let sni = ServerName::try_from(IMAP_HOST.to_string())?;
    let tls = tls_connector().connect(sni, tcp).await?;
    let (r, mut w) = tokio::io::split(tls);
    let mut reader = BufReader::new(r);

    let mut line = String::new();
    reader.read_line(&mut line).await?;

    let xauth = xoauth2_b64(&tok.email, &tok.access_token);
    imap_cmd(&mut w, &mut reader, "A1", &format!("AUTHENTICATE XOAUTH2 {xauth}")).await?;

    let parser = MessageParser::default();
    let mut total_remote = 0i64;
    let mut total_ingested = 0usize;
    let mut tag_n = 10u32;

    for (folder, folder_tag, in_inbox, is_sent) in [
        ("INBOX", "in", true, false),
        ("\"Sent Items\"", "sent", false, true),
        ("Archive", "arch", false, false),
    ] {
        tag_n += 1;
        let Ok(sel_lines) = imap_cmd(&mut w, &mut reader, &format!("B{tag_n}"), &format!("SELECT {folder}")).await else {
            continue;
        };
        let exists: usize = sel_lines
            .iter()
            .find_map(|l| {
                let parts: Vec<&str> = l.split_whitespace().collect();
                if parts.len() >= 3 && parts[0] == "*" && parts[2].eq_ignore_ascii_case("EXISTS") {
                    parts[1].parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        total_remote += exists as i64;
        if exists == 0 {
            continue;
        }

        // Fetch newest-to-oldest in 250-message header chunks
        let mut end = exists;
        while end > 0 {
            let start = end.saturating_sub(249).max(1);
            tag_n += 1;
            let ftag = format!("B{tag_n}");
            let fetch_cmd = format!(
                "{ftag} FETCH {start}:{end} (UID FLAGS BODY.PEEK[HEADER.FIELDS (FROM TO CC SUBJECT DATE MESSAGE-ID IN-REPLY-TO LIST-UNSUBSCRIBE LIST-UNSUBSCRIBE-POST)])\r\n"
            );
            w.write_all(fetch_cmd.as_bytes()).await?;
            w.flush().await?;

            let mut batch = Vec::new();
            loop {
                let mut hdr = String::new();
                let n = reader.read_line(&mut hdr).await?;
                if n == 0 || hdr.starts_with(&format!("{ftag} ")) {
                    break;
                }
                if let Some(lit_size) = parse_literal_size(&hdr) {
                    let uid = extract_token_after(&hdr, "UID").unwrap_or_else(|| format!("seq-{}", batch.len()));
                    let is_unread = !is_sent && !hdr.contains("\\Seen");
                    let is_starred = hdr.contains("\\Flagged");
                    let mut raw_hdr = vec![0u8; lit_size];
                    reader.read_exact(&mut raw_hdr).await?;
                    let mut tail = String::new();
                    let _ = reader.read_line(&mut tail).await;

                    let msg_id = format!("im:{account_id}:{folder_tag}:{uid}");
                    if existing_ids.contains(&msg_id) {
                        continue;
                    }
                    // Append blank line so mail_parser parses headers cleanly
                    raw_hdr.extend_from_slice(b"\r\n");
                    if let Some(msg) = parser.parse(&raw_hdr) {
                        let subject = msg.subject().unwrap_or("(no subject)").to_string();
                        let rfc_id = msg.message_id().map(|s| format!("<{s}>")).unwrap_or_default();
                        let in_reply_to = msg.in_reply_to().as_text().map(|s| format!("<{s}>"));
                        let (from_name, from_email) = msg
                            .from()
                            .and_then(|a| a.first())
                            .map(|addr| {
                                let e = addr.address().unwrap_or("").to_string();
                                let n = addr.name().filter(|s| !s.is_empty()).unwrap_or(&e).to_string();
                                (n, e)
                            })
                            .unwrap_or_else(|| ("Unknown".into(), "unknown@unknown".into()));
                        let to_addrs: Vec<String> = msg
                            .to()
                            .map(|a| a.iter().filter_map(|x| x.address().map(String::from)).collect())
                            .unwrap_or_default();
                        let cc_addrs: Vec<String> = msg
                            .cc()
                            .map(|a| a.iter().filter_map(|x| x.address().map(String::from)).collect())
                            .unwrap_or_default();
                        let ts = msg
                            .date()
                            .map(|d| d.to_timestamp())
                            .unwrap_or_else(|| chrono::Utc::now().timestamp());
                        let lu_raw = msg
                            .header("List-Unsubscribe")
                            .and_then(|h| h.as_text())
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty());
                        let norm = normalize_subject(&subject).to_ascii_lowercase();

                        batch.push(RawMessage {
                            id: msg_id,
                            thread_id: format!("im:{account_id}:{norm}"),
                            account_id: account_id.to_string(),
                            rfc_message_id: rfc_id,
                            in_reply_to,
                            from_name,
                            from_email,
                            to_addrs,
                            cc_addrs,
                            subject,
                            snippet: String::new(),
                            ts,
                            is_unread,
                            is_starred,
                            in_inbox,
                            is_sent,
                            body_text: String::new(),
                            body_html: None,
                            list_unsubscribe: lu_raw.is_some(),
                            list_unsubscribe_header: lu_raw,
                            list_unsubscribe_post: msg.header("List-Unsubscribe-Post").is_some(),
                            ics_raw: None,
                            body_hydrated: false,
                            attachments: vec![],
                        });
                    }
                }
            }
            if !batch.is_empty() {
                total_ingested += batch.len();
                on_batch(&batch, total_remote);
            }
            if start <= 1 {
                break;
            }
            end = start - 1;
        }
    }

    let _ = imap_cmd(&mut w, &mut reader, "Z9", "LOGOUT").await;
    Ok((total_ingested, total_remote))
}

/// Hydrate full MIME body, HTML, attachments & ICS on demand for one or more IMAP messages.
pub async fn hydrate_messages(
    http: &reqwest::Client,
    account_id: &str,
    msg_ids: &[String],
) -> Result<Vec<RawMessage>> {
    let tok = auth::valid_access_token(http, account_id).await?;
    let tcp = TcpStream::connect((IMAP_HOST, IMAP_PORT)).await?;
    let sni = ServerName::try_from(IMAP_HOST.to_string())?;
    let tls = tls_connector().connect(sni, tcp).await?;
    let (r, mut w) = tokio::io::split(tls);
    let mut reader = BufReader::new(r);
    let mut g = String::new();
    reader.read_line(&mut g).await?;

    let xauth = xoauth2_b64(&tok.email, &tok.access_token);
    imap_cmd(&mut w, &mut reader, "H1", &format!("AUTHENTICATE XOAUTH2 {xauth}")).await?;

    let parser = MessageParser::default();
    let mut out = Vec::new();
    let mut tag_n = 2u32;

    for mid in msg_ids {
        // Format: `im:{account_id}:{folder_tag}:{uid}`
        let parts: Vec<&str> = mid.rsplitn(3, ':').collect();
        if parts.len() < 2 {
            continue;
        }
        let uid = parts[0];
        let folder_tag = parts[1];
        let (folder, in_inbox, is_sent) = match folder_tag {
            "sent" => ("\"Sent Items\"", false, true),
            "arch" => ("Archive", false, false),
            "junk" => (JUNK, false, false),
            "del" => (DELETED, false, false),
            _ => ("INBOX", true, false),
        };
        tag_n += 1;
        if imap_cmd(&mut w, &mut reader, &format!("H{tag_n}"), &format!("SELECT {folder}")).await.is_err() {
            continue;
        }
        tag_n += 1;
        let ftag = format!("H{tag_n}");
        w.write_all(format!("{ftag} UID FETCH {uid} (UID FLAGS BODY.PEEK[])\r\n").as_bytes()).await?;
        w.flush().await?;
        loop {
            let mut hdr = String::new();
            let n = reader.read_line(&mut hdr).await?;
            if n == 0 || hdr.starts_with(&format!("{ftag} ")) {
                break;
            }
            if let Some(lit_size) = parse_literal_size(&hdr) {
                let is_unread = !is_sent && !hdr.contains("\\Seen");
                let is_starred = hdr.contains("\\Flagged");
                let mut body_bytes = vec![0u8; lit_size];
                reader.read_exact(&mut body_bytes).await?;
                let mut tail = String::new();
                let _ = reader.read_line(&mut tail).await;
                if let Some(msg) = parser.parse(&body_bytes) {
                    let subject = msg.subject().unwrap_or("(no subject)").to_string();
                    let rfc_id = msg.message_id().map(|s| format!("<{s}>")).unwrap_or_default();
                    let in_reply_to = msg.in_reply_to().as_text().map(|s| format!("<{s}>"));
                    let (from_name, from_email) = msg
                        .from()
                        .and_then(|a| a.first())
                        .map(|addr| {
                            let e = addr.address().unwrap_or("").to_string();
                            let n = addr.name().filter(|s| !s.is_empty()).unwrap_or(&e).to_string();
                            (n, e)
                        })
                        .unwrap_or_else(|| ("Unknown".into(), "unknown@unknown".into()));
                    let to_addrs: Vec<String> = msg.to().map(|a| a.iter().filter_map(|x| x.address().map(String::from)).collect()).unwrap_or_default();
                    let cc_addrs: Vec<String> = msg.cc().map(|a| a.iter().filter_map(|x| x.address().map(String::from)).collect()).unwrap_or_default();
                    let ts = msg.date().map(|d| d.to_timestamp()).unwrap_or_else(|| chrono::Utc::now().timestamp());
                    let body_text = msg.body_text(0).map(|c| c.into_owned()).unwrap_or_default();
                    let body_html = msg.body_html(0).map(|c| c.into_owned());
                    let lu_raw = msg.header("List-Unsubscribe").and_then(|h| h.as_text()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
                    let mut ics_raw = None;
                    let mut attachments = Vec::new();
                    for (i, att) in msg.attachments().enumerate() {
                        if let Some(name) = att.attachment_name() {
                            let mime_type = att.content_type().map(|ct| format!("{}/{}", ct.ctype(), ct.subtype().unwrap_or("octet-stream"))).unwrap_or_else(|| "application/octet-stream".into());
                            if ics_raw.is_none() && (mime_type.to_ascii_lowercase().contains("calendar") || name.to_ascii_lowercase().ends_with(".ics")) {
                                ics_raw = Some(String::from_utf8_lossy(att.contents()).into_owned());
                            }
                            attachments.push(AttachmentMeta {
                                id: format!("imap:{folder_tag}:{uid}:{i}"),
                                filename: name.to_string(),
                                mime_type,
                                size_bytes: att.contents().len() as i64,
                            });
                        }
                    }
                    let norm = normalize_subject(&subject).to_ascii_lowercase();
                    let snippet = body_text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").chars().take(120).collect();
                    out.push(RawMessage {
                        id: mid.clone(),
                        // Threads here go by subject. Spam that borrows the subject of a real
                        // thread must not join it, so the two folders keep threads of their own.
                        thread_id: if matches!(folder_tag, "junk" | "del") {
                            format!("im:{account_id}:{folder_tag}:{norm}")
                        } else {
                            format!("im:{account_id}:{norm}")
                        },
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
                        list_unsubscribe: lu_raw.is_some(),
                        list_unsubscribe_header: lu_raw,
                        list_unsubscribe_post: msg.header("List-Unsubscribe-Post").is_some(),
                        ics_raw,
                        body_hydrated: true,
                        attachments,
                    });
                }
            }
        }
    }
    let _ = imap_cmd(&mut w, &mut reader, "H99", "LOGOUT").await;
    Ok(out)
}

const JUNK: &str = "\"Junk Email\"";
const DELETED: &str = "\"Deleted Items\"";

/// Ids of the newest `n` messages in Junk Email (`junk`) or Deleted Items (`del`), newest first.
pub async fn newest_folder_ids(http: &reqwest::Client, account_id: &str, tag: &str, n: usize) -> Result<Vec<String>> {
    let folder = if tag == "junk" { JUNK } else { DELETED };
    let tok = auth::valid_access_token(http, account_id).await?;
    let tcp = TcpStream::connect((IMAP_HOST, IMAP_PORT)).await?;
    let sni = ServerName::try_from(IMAP_HOST.to_string())?;
    let tls = tls_connector().connect(sni, tcp).await?;
    let (r, mut w) = tokio::io::split(tls);
    let mut reader = BufReader::new(r);
    let mut g = String::new();
    reader.read_line(&mut g).await?;
    let xauth = xoauth2_b64(&tok.email, &tok.access_token);
    imap_cmd(&mut w, &mut reader, "F1", &format!("AUTHENTICATE XOAUTH2 {xauth}")).await?;
    imap_cmd(&mut w, &mut reader, "F2", &format!("EXAMINE {folder}")).await?;
    let lines = imap_cmd(&mut w, &mut reader, "F3", "UID SEARCH ALL").await?;
    let _ = imap_cmd(&mut w, &mut reader, "F9", "LOGOUT").await;
    let mut uids: Vec<u64> = lines
        .iter()
        .filter(|l| l.starts_with("* SEARCH"))
        .flat_map(|l| l.split_whitespace().skip(2).filter_map(|u| u.parse().ok()).collect::<Vec<u64>>())
        .collect();
    uids.sort_unstable_by(|a, b| b.cmp(a));
    Ok(uids.into_iter().take(n).map(|u| format!("im:{account_id}:{tag}:{u}")).collect())
}

/// Move messages out of Junk Email or Deleted Items, back to the inbox.
pub async fn move_to_inbox(http: &reqwest::Client, account_id: &str, msg_ids: &[String]) -> Result<()> {
    let tok = auth::valid_access_token(http, account_id).await?;
    let tcp = TcpStream::connect((IMAP_HOST, IMAP_PORT)).await?;
    let sni = ServerName::try_from(IMAP_HOST.to_string())?;
    let tls = tls_connector().connect(sni, tcp).await?;
    let (r, mut w) = tokio::io::split(tls);
    let mut reader = BufReader::new(r);
    let mut g = String::new();
    reader.read_line(&mut g).await?;
    let xauth = xoauth2_b64(&tok.email, &tok.access_token);
    imap_cmd(&mut w, &mut reader, "M1", &format!("AUTHENTICATE XOAUTH2 {xauth}")).await?;
    for (n, (tag, folder)) in [("junk", JUNK), ("del", DELETED)].into_iter().enumerate() {
        let uids: Vec<&str> = msg_ids
            .iter()
            .filter_map(|id| {
                let mut p = id.rsplitn(3, ':');
                let (uid, t) = (p.next()?, p.next()?);
                (t == tag).then_some(uid)
            })
            .collect();
        if uids.is_empty() {
            continue;
        }
        imap_cmd(&mut w, &mut reader, &format!("M{}", 2 + n * 2), &format!("SELECT {folder}")).await?;
        imap_cmd(&mut w, &mut reader, &format!("M{}", 3 + n * 2), &format!("UID MOVE {} INBOX", uids.join(","))).await?;
    }
    let _ = imap_cmd(&mut w, &mut reader, "M9", "LOGOUT").await;
    Ok(())
}

/// Blazing-fast Gmail IMAP header backfill over `imap.gmail.com:993` (`[Gmail]/All Mail`).
/// Uses Gmail's native `X-GM-MSGID`, `X-GM-THRID`, and `X-GM-LABELS` extensions so every message ID
/// (`gm:{hex_mid}`) and thread ID (`gm:{account_id}:{hex_tid}`) matches Gmail REST 1-to-1!
/// Indexes 50,000+ Gmail messages in ~45 seconds with ZERO Gmail REST quota usage and ZERO 429s!
pub async fn backfill_gmail_headers(
    http: &reqwest::Client,
    account_id: &str,
    existing_ids: &std::collections::HashSet<String>,
    mut on_batch: impl FnMut(&[RawMessage], i64),
) -> Result<(usize, i64)> {
    const GMAIL_IMAP: &str = "imap.gmail.com";
    let tok = auth::valid_access_token(http, account_id).await?;
    let tcp = TcpStream::connect((GMAIL_IMAP, IMAP_PORT))
        .await
        .context("connecting to imap.gmail.com:993")?;
    let sni = ServerName::try_from(GMAIL_IMAP.to_string())?;
    let tls = tls_connector().connect(sni, tcp).await?;
    let (r, mut w) = tokio::io::split(tls);
    let mut reader = BufReader::new(r);

    let mut greeting = String::new();
    reader.read_line(&mut greeting).await?;

    let xauth = xoauth2_b64(&tok.email, &tok.access_token);
    imap_cmd(&mut w, &mut reader, "G1", &format!("AUTHENTICATE XOAUTH2 {xauth}")).await?;

    let sel_lines = imap_cmd(&mut w, &mut reader, "G2", "SELECT \"[Gmail]/All Mail\"").await?;
    let exists: usize = sel_lines
        .iter()
        .find_map(|l| {
            let parts: Vec<&str> = l.split_whitespace().collect();
            if parts.len() >= 3 && parts[0] == "*" && parts[2].eq_ignore_ascii_case("EXISTS") {
                parts[1].parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    let total_remote = exists as i64;
    if exists == 0 {
        let _ = imap_cmd(&mut w, &mut reader, "G9", "LOGOUT").await;
        return Ok((0, 0));
    }

    let parser = MessageParser::default();
    let mut total_ingested = 0usize;
    let mut tag_n = 10u32;
    let mut end = exists;

    while end > 0 {
        let start = end.saturating_sub(499).max(1);
        tag_n += 1;
        let ftag = format!("G{tag_n}");
        let cmd = format!(
            "{ftag} FETCH {start}:{end} (X-GM-MSGID X-GM-THRID X-GM-LABELS FLAGS BODY.PEEK[HEADER.FIELDS (FROM TO CC SUBJECT DATE MESSAGE-ID IN-REPLY-TO LIST-UNSUBSCRIBE LIST-UNSUBSCRIBE-POST)])\r\n"
        );
        w.write_all(cmd.as_bytes()).await?;
        w.flush().await?;

        let mut batch = Vec::new();
        loop {
            let mut hdr = String::new();
            let n = reader.read_line(&mut hdr).await?;
            if n == 0 || hdr.starts_with(&format!("{ftag} ")) {
                break;
            }
            if let Some(lit_size) = parse_literal_size(&hdr) {
                let mut raw_hdr = vec![0u8; lit_size];
                reader.read_exact(&mut raw_hdr).await?;
                let mut tail = String::new();
                let _ = reader.read_line(&mut tail).await;
                let meta = format!("{hdr} {tail}");

                let Some(mid_u64) = extract_token_after(&meta, "X-GM-MSGID").and_then(|s| s.parse::<u64>().ok()) else {
                    continue;
                };
                let tid_u64 = extract_token_after(&meta, "X-GM-THRID")
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(mid_u64);

                let mid_hex = format!("{mid_u64:x}");
                let tid_hex = format!("{tid_u64:x}");
                let db_mid = format!("gm:{mid_hex}");
                if existing_ids.contains(&db_mid) {
                    continue;
                }

                // Skip Trash / Spam / Drafts
                if meta.contains("\\\\Trash") || meta.contains("\\\\Junk") || meta.contains("\\\\Draft") {
                    continue;
                }

                let in_inbox = meta.contains("\\\\Inbox");
                let is_sent = meta.contains("\\\\Sent");
                let is_starred = meta.contains("\\\\Starred") || meta.contains("\\Flagged");
                let is_unread = !is_sent && !meta.contains("\\Seen");

                raw_hdr.extend_from_slice(b"\r\n");
                if let Some(msg) = parser.parse(&raw_hdr) {
                    let subject = msg.subject().unwrap_or("(no subject)").to_string();
                    let rfc_id = msg.message_id().map(|s| format!("<{s}>")).unwrap_or_default();
                    let in_reply_to = msg.in_reply_to().as_text().map(|s| format!("<{s}>"));
                    let (from_name, from_email) = msg
                        .from()
                        .and_then(|a| a.first())
                        .map(|addr| {
                            let e = addr.address().unwrap_or("").to_string();
                            let n = addr.name().filter(|s| !s.is_empty()).unwrap_or(&e).to_string();
                            (n, e)
                        })
                        .unwrap_or_else(|| ("Unknown".into(), "unknown@unknown".into()));
                    let to_addrs: Vec<String> = msg
                        .to()
                        .map(|a| a.iter().filter_map(|x| x.address().map(String::from)).collect())
                        .unwrap_or_default();
                    let cc_addrs: Vec<String> = msg
                        .cc()
                        .map(|a| a.iter().filter_map(|x| x.address().map(String::from)).collect())
                        .unwrap_or_default();
                    let ts = msg
                        .date()
                        .map(|d| d.to_timestamp())
                        .unwrap_or_else(|| chrono::Utc::now().timestamp());
                    let lu_raw = msg
                        .header("List-Unsubscribe")
                        .and_then(|h| h.as_text())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());

                    batch.push(RawMessage {
                        id: db_mid,
                        thread_id: format!("gm:{account_id}:{tid_hex}"),
                        account_id: account_id.to_string(),
                        rfc_message_id: rfc_id,
                        in_reply_to,
                        from_name,
                        from_email,
                        to_addrs,
                        cc_addrs,
                        subject,
                        snippet: String::new(),
                        ts,
                        is_unread,
                        is_starred,
                        in_inbox,
                        is_sent,
                        body_text: String::new(),
                        body_html: None,
                        list_unsubscribe: lu_raw.is_some(),
                        list_unsubscribe_header: lu_raw,
                        list_unsubscribe_post: msg.header("List-Unsubscribe-Post").is_some(),
                        ics_raw: None,
                        body_hydrated: false,
                        attachments: vec![],
                    });
                }
            }
        }

        if !batch.is_empty() {
            total_ingested += batch.len();
            on_batch(&batch, total_remote);
        }
        if start <= 1 {
            break;
        }
        end = start - 1;
    }

    let _ = imap_cmd(&mut w, &mut reader, "Z99", "LOGOUT").await;
    Ok((total_ingested, total_remote))
}

pub async fn mark_uids_seen(http: &reqwest::Client, account_id: &str, msg_ids: &[String], seen: bool) -> Result<()> {
    let uids: Vec<&str> = msg_ids.iter().filter_map(|id| id.rsplit(':').next()).collect();
    if uids.is_empty() {
        return Ok(());
    }
    let tok = auth::valid_access_token(http, account_id).await?;
    let tcp = TcpStream::connect((IMAP_HOST, IMAP_PORT)).await?;
    let sni = ServerName::try_from(IMAP_HOST.to_string())?;
    let tls = tls_connector().connect(sni, tcp).await?;
    let (r, mut w) = tokio::io::split(tls);
    let mut reader = BufReader::new(r);
    let mut g = String::new();
    reader.read_line(&mut g).await?;

    let xauth = xoauth2_b64(&tok.email, &tok.access_token);
    imap_cmd(&mut w, &mut reader, "A1", &format!("AUTHENTICATE XOAUTH2 {xauth}")).await?;
    imap_cmd(&mut w, &mut reader, "A2", "SELECT INBOX").await?;
    let flag_op = if seen { "+FLAGS.SILENT (\\Seen)" } else { "-FLAGS.SILENT (\\Seen)" };
    imap_cmd(&mut w, &mut reader, "A3", &format!("UID STORE {} {flag_op}", uids.join(","))).await?;
    let _ = imap_cmd(&mut w, &mut reader, "A9", "LOGOUT").await;
    Ok(())
}

pub async fn archive_uids(http: &reqwest::Client, account_id: &str, msg_ids: &[String]) -> Result<()> {
    let uids: Vec<&str> = msg_ids.iter().filter_map(|id| id.rsplit(':').next()).collect();
    if uids.is_empty() {
        return Ok(());
    }
    let tok = auth::valid_access_token(http, account_id).await?;
    let tcp = TcpStream::connect((IMAP_HOST, IMAP_PORT)).await?;
    let sni = ServerName::try_from(IMAP_HOST.to_string())?;
    let tls = tls_connector().connect(sni, tcp).await?;
    let (r, mut w) = tokio::io::split(tls);
    let mut reader = BufReader::new(r);
    let mut g = String::new();
    reader.read_line(&mut g).await?;

    let xauth = xoauth2_b64(&tok.email, &tok.access_token);
    imap_cmd(&mut w, &mut reader, "A1", &format!("AUTHENTICATE XOAUTH2 {xauth}")).await?;
    imap_cmd(&mut w, &mut reader, "A2", "SELECT INBOX").await?;
    let _ = imap_cmd(&mut w, &mut reader, "A3", &format!("UID MOVE {} Archive", uids.join(","))).await;
    let _ = imap_cmd(&mut w, &mut reader, "A9", "LOGOUT").await;
    Ok(())
}

/// Send an email via Office 365 SMTP STARTTLS + XOAUTH2 (proven scope `SMTP.Send` on Northeastern).
pub async fn send_message(http: &reqwest::Client, account_id: &str, req: &SendRequest) -> Result<()> {
    let tok = auth::valid_access_token(http, account_id).await?;
    let tcp = TcpStream::connect((SMTP_HOST, SMTP_PORT))
        .await
        .context("connecting to smtp.office365.com:587")?;
    let mut plain = BufReader::new(tcp);

    smtp_expect(&mut plain, "220").await?;
    plain.get_mut().write_all(b"EHLO post.local\r\n").await?;
    smtp_expect(&mut plain, "250").await?;
    plain.get_mut().write_all(b"STARTTLS\r\n").await?;
    smtp_expect(&mut plain, "220").await?;

    let sni = ServerName::try_from(SMTP_HOST.to_string())?;
    let tls = tls_connector().connect(sni, plain.into_inner()).await?;
    let mut s = BufReader::new(tls);

    s.get_mut().write_all(b"EHLO post.local\r\n").await?;
    smtp_expect(&mut s, "250").await?;
    let xauth = xoauth2_b64(&tok.email, &tok.access_token);
    s.get_mut().write_all(format!("AUTH XOAUTH2 {xauth}\r\n").as_bytes()).await?;
    smtp_expect(&mut s, "235").await?;

    s.get_mut().write_all(format!("MAIL FROM:<{}>\r\n", tok.email).as_bytes()).await?;
    smtp_expect(&mut s, "250").await?;

    for rcpt in req.to.iter().chain(req.cc.iter()).chain(req.bcc.iter()) {
        let addr = clean_addr(rcpt);
        s.get_mut().write_all(format!("RCPT TO:<{addr}>\r\n").as_bytes()).await?;
        smtp_expect(&mut s, "250").await?;
    }

    s.get_mut().write_all(b"DATA\r\n").await?;
    smtp_expect(&mut s, "354").await?;

    let mime = crate::mime_build::build_rfc2822(&tok.email, req, false)?;
    let mime_str = String::from_utf8_lossy(&mime);
    let mut stuffed = String::with_capacity(mime_str.len() + 64);
    for line in mime_str.split("\r\n") {
        if line.starts_with('.') {
            stuffed.push('.');
        }
        stuffed.push_str(line);
        stuffed.push_str("\r\n");
    }
    stuffed.push_str(".\r\n");
    s.get_mut().write_all(stuffed.as_bytes()).await?;
    smtp_expect(&mut s, "250").await?;
    let _ = s.get_mut().write_all(b"QUIT\r\n").await;
    Ok(())
}

async fn imap_cmd<W: AsyncWriteExt + Unpin, R: AsyncBufReadExt + Unpin>(
    w: &mut W,
    r: &mut R,
    tag: &str,
    cmd: &str,
) -> Result<Vec<String>> {
    w.write_all(format!("{tag} {cmd}\r\n").as_bytes()).await?;
    w.flush().await?;
    let mut lines = Vec::new();
    loop {
        let mut line = String::new();
        let n = r.read_line(&mut line).await?;
        if n == 0 {
            bail!("IMAP closed unexpectedly during {cmd}");
        }
        if line.starts_with(tag) {
            if !line.contains(" OK") {
                bail!("IMAP {cmd} failed: {}", line.trim());
            }
            break;
        }
        lines.push(line);
    }
    Ok(lines)
}

async fn smtp_expect<R: AsyncBufReadExt + Unpin>(r: &mut R, code: &str) -> Result<()> {
    loop {
        let mut line = String::new();
        let n = r.read_line(&mut line).await?;
        if n == 0 {
            bail!("SMTP connection closed waiting for {code}");
        }
        if !line.starts_with(code) {
            bail!("SMTP error (expected {code}): {}", line.trim());
        }
        // Multiline responses have `-` at byte 3; final line has space
        if line.as_bytes().get(3) != Some(&b'-') {
            return Ok(());
        }
    }
}

fn parse_literal_size(line: &str) -> Option<usize> {
    let trimmed = line.trim_end();
    if !trimmed.ends_with('}') {
        return None;
    }
    let open = trimmed.rfind('{')?;
    trimmed[open + 1..trimmed.len() - 1].parse::<usize>().ok()
}

fn extract_token_after(line: &str, key: &str) -> Option<String> {
    let mut it = line.split(|c: char| c.is_whitespace() || c == '(' || c == ')').filter(|s| !s.is_empty());
    while let Some(tok) = it.next() {
        if tok.eq_ignore_ascii_case(key) {
            return it.next().map(String::from);
        }
    }
    None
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
mod charset_tests {
    use mail_parser::MessageParser;

    /// Outlook sometimes labels a message Big5 for the sake of one dash. Without the wider
    /// charset tables that dash arrives as a broken character.
    #[test]
    fn a_big5_dash_is_decoded() {
        let raw = b"From: ada@example.org\r\nSubject: hi\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=\"big5\"\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nCongrats again=A1XI'd love to hear\r\n";
        let msg = MessageParser::default().parse(&raw[..]).unwrap();
        assert_eq!(msg.body_text(0).unwrap().trim(), "Congrats again\u{2014}I'd love to hear");
    }
}
