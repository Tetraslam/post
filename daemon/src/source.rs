//! A message exactly as the server holds it: headers and body, for when something about a
//! message needs checking (where it really came from, why it looks the way it does).

use crate::auth;
use crate::model::Provider;
use anyhow::{Context, Result, bail};
use base64::Engine;
use serde::Serialize;

const GMAIL_BASE: &str = "https://gmail.googleapis.com/gmail/v1/users/me";
const GRAPH_BASE: &str = "https://graph.microsoft.com/v1.0/me";
/// How much of the body is sent to the app. Attachments make raw messages enormous.
const BODY_CAP: usize = 512 * 1024;

#[derive(Debug, Serialize)]
pub struct Source {
    pub headers: String,
    pub body: String,
    pub size_bytes: usize,
    /// The body was cut at `BODY_CAP`.
    pub truncated: bool,
    /// What the receiving server concluded about the sender: "spf pass · dkim pass example.org · dmarc pass".
    pub auth: Option<String>,
}

pub async fn fetch(http: &reqwest::Client, provider: Provider, account_id: &str, msg_id: &str) -> Result<Source> {
    let raw = match provider {
        Provider::Gmail => {
            let id = msg_id.strip_prefix("gm:").unwrap_or(msg_id);
            let tok = auth::valid_access_token(http, account_id).await?;
            let val: serde_json::Value = http
                .get(format!("{GMAIL_BASE}/messages/{id}?format=raw"))
                .bearer_auth(&tok.access_token)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            let data = val["raw"].as_str().context("Gmail returned no raw message")?;
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(data.trim_end_matches('='))
                .context("decoding the raw message")?
        }
        Provider::M365Graph => {
            let id = msg_id.strip_prefix("mg:").unwrap_or(msg_id);
            let tok = auth::valid_access_token(http, account_id).await?;
            http.get(format!("{GRAPH_BASE}/messages/{id}/$value"))
                .bearer_auth(&tok.access_token)
                .send()
                .await?
                .error_for_status()?
                .bytes()
                .await?
                .to_vec()
        }
        Provider::M365Imap => {
            // `im:{account}:{in|sent}:{uid}`
            let mut tail = msg_id.rsplitn(3, ':');
            let (uid, folder) = (tail.next().unwrap_or(""), tail.next().unwrap_or("in"));
            if uid.is_empty() || !uid.chars().all(|c| c.is_ascii_digit()) {
                bail!("not an IMAP message id");
            }
            crate::attachments::fetch_imap_raw(http, account_id, folder, uid).await?
        }
        Provider::Demo => bail!("demo messages have no source"),
    };
    Ok(split(&raw))
}

/// Headers, a blank line, then the body.
pub fn split(raw: &[u8]) -> Source {
    let cut = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| (p, p + 4))
        .or_else(|| raw.windows(2).position(|w| w == b"\n\n").map(|p| (p, p + 2)))
        .unwrap_or((raw.len(), raw.len()));
    let headers = String::from_utf8_lossy(&raw[..cut.0]).replace("\r\n", "\n");
    let body_raw = &raw[cut.1..];
    let truncated = body_raw.len() > BODY_CAP;
    let body = String::from_utf8_lossy(&body_raw[..body_raw.len().min(BODY_CAP)]).replace("\r\n", "\n");
    let auth = auth_summary(&headers);
    Source { headers, body, size_bytes: raw.len(), truncated, auth }
}

/// The first `Authentication-Results` header (the one our own server added), reduced to its
/// three verdicts.
fn auth_summary(headers: &str) -> Option<String> {
    let mut value = String::new();
    let mut inside = false;
    for line in headers.lines() {
        if inside {
            if line.starts_with([' ', '\t']) {
                value.push(' ');
                value.push_str(line.trim());
                continue;
            }
            break;
        }
        if let Some(rest) = line.to_ascii_lowercase().strip_prefix("authentication-results:") {
            inside = true;
            value.push_str(rest.trim());
        }
    }
    if value.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for key in ["spf", "dkim", "dmarc"] {
        let Some(at) = value.find(&format!("{key}=")) else { continue };
        let rest = &value[at + key.len() + 1..];
        let verdict: String = rest.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
        let mut part = format!("{key} {verdict}");
        if key == "dkim" {
            let clause = rest.split(';').next().unwrap_or("");
            if let Some(d) = clause.split("header.i=@").nth(1).or_else(|| clause.split("header.d=").nth(1)) {
                let dom: String = d.chars().take_while(|c| !c.is_whitespace() && *c != ';').collect();
                if !dom.is_empty() {
                    part = format!("{part} {dom}");
                }
            }
        }
        parts.push(part);
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_headers_from_body_and_reads_the_verdicts() {
        let raw = b"From: Ada <ada@example.org>\r\nAuthentication-Results: mx.example.net;\r\n dkim=pass header.i=@example.org header.s=k1;\r\n spf=pass (ok) smtp.mailfrom=ada@example.org;\r\n dmarc=fail (p=NONE) header.from=example.org\r\nSubject: Hi\r\n\r\nHello.\r\n";
        let s = split(raw);
        assert!(s.headers.starts_with("From: Ada"));
        assert!(s.headers.ends_with("Subject: Hi"));
        assert_eq!(s.body, "Hello.\n");
        assert_eq!(s.auth.as_deref(), Some("spf pass · dkim pass example.org · dmarc fail"));
        assert!(!s.truncated);
    }
}
